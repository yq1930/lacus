use super::*;
use crate::tree_protocol as wire;
use lacus_agent_capabilities::input_queue::{
    CheckInterrupted, SubmitCheckReply, SubmitCheckRequest, SubmitChecks, SubmitEntry,
    append_blocks,
};
use lacus_agent_capabilities::timeline_tree::TreeCommands;
use lacus_agent_runtime::{BranchOptions, TimelineQuery};
use lacus_agent_types::{BranchSource, EventKind, InputBlock, InputMode};

/// What a retry puts before the model: it asks again from where the line
/// stopped, without the operator repeating their message.
const RETRY_NOTE: &str = "<lacus-retry>\nThe previous turn stopped before it finished: a model request failed, or Lacus quit or restarted while it ran. Continue from where the conversation stopped: carry on with the request before this note, check whether the last action finished, and do not redo work whose results are already above.\n</lacus-retry>";

impl Connection {
    /// Runs the Session's submit checks before writing operator input (Hooks
    /// A.6.2); `Err` is the error the call answers with.
    async fn submit_check(
        &self,
        rpc: &RpcService,
        session: &Session,
        request: SubmitCheckRequest,
    ) -> Result<SubmitCheckReply, RpcError> {
        let checks = session
            .session_service::<SubmitChecks>()
            .map_err(RpcError::from)?;
        checks
            .check(&request, &rpc.unloading.child_token())
            .await
            .map_err(|CheckInterrupted| RpcError::reloading())
    }

    pub(super) async fn submit(&self, rpc: &RpcService, params: Submit) -> Result<Reply, RpcError> {
        if params.text.is_some() && params.user.is_some() {
            return Err(RpcError::invalid("text and user are mutually exclusive"));
        }
        if params.retry && (params.text.is_some() || params.user.is_some()) {
            return Err(RpcError::invalid("retry carries no text or user"));
        }
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().unwrap_or("main");
        let publication = session.publication(branch).map_err(RpcError::from)?;
        let data = if params.retry {
            // No operator words, so no submit check: the note drives a turn
            // on the context the failed one left.
            InputMessageData {
                submission_id: params.submission_id,
                blocks: vec![InputBlock::Raw {
                    text: RETRY_NOTE.into(),
                    key: None,
                    retire: false,
                }],
                mode: Some(InputMode::Queue),
                ..InputMessageData::default()
            }
        } else {
            let user = params.user.or_else(|| {
                params.text.map(|text| UserInput {
                    content: vec![ContentBlock::Text { text }],
                })
            });
            let mut data = InputMessageData {
                submission_id: params.submission_id,
                user,
                mode: params.mode,
                ..InputMessageData::default()
            };
            match self
                .submit_check(
                    rpc,
                    &session,
                    SubmitCheckRequest {
                        entry: SubmitEntry::Submit,
                        branch_id: branch.to_owned(),
                        user: data.user.clone(),
                        mode: data.effective_mode(),
                    },
                )
                .await?
            {
                SubmitCheckReply::Block { message } => {
                    return Err(RpcError::app(-32000, "input_blocked", message));
                }
                SubmitCheckReply::Proceed { blocks } => append_blocks(&mut data.user, blocks),
            }
            data
        };
        let event = session.input(data, branch).await.map_err(RpcError::from)?;
        if self.protocol_version() == 3 {
            let mut published = publication.watch();
            tokio::select! {
                biased;
                _ = self.closed.cancelled() => {},
                _ = rpc.unloading.cancelled() => {},
                result = published.wait_for(|&(sequence, closed)| sequence >= event.sequence || closed) => {
                    let _ = result;
                }
            }
            let failure = publication.failure();
            if publication.sequence() < event.sequence {
                if let Some(error) = failure {
                    return Err(RpcError::from(error));
                }
                return Err(RpcError::app(
                    -32000,
                    "submission_unknown",
                    "Input was queued but publication could not be confirmed",
                ));
            }
        }
        Ok(Reply::Submit(SubmitResult { event }))
    }

    pub(super) async fn input_lookup(
        &self,
        rpc: &RpcService,
        params: InputLookup,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().expect("validated branchId");
        Ok(Reply::InputLookup(
            match session
                .lookup(branch, &params.submission_id)
                .await
                .map_err(RpcError::from)?
            {
                Some(event) => InputLookupResult::Accepted { event },
                None => InputLookupResult::Unknown,
            },
        ))
    }

    pub(super) async fn history(
        &self,
        rpc: &RpcService,
        params: History,
    ) -> Result<Reply, RpcError> {
        if params.latest_turn && params.after.is_some() {
            return Err(RpcError::invalid(
                "latestTurn and after are mutually exclusive",
            ));
        }
        if params.before.is_some() && params.after.is_some() {
            return Err(RpcError::invalid("before and after are mutually exclusive"));
        }
        if params.before == Some(0) {
            return Err(RpcError::invalid("before must be at least 1"));
        }
        if params.latest_turn
            && params
                .limit
                .is_some_and(|limit| limit == 0 || limit > HISTORY_TURN_LIMIT)
        {
            return Err(RpcError::invalid(format!(
                "latestTurn limit must be between 1 and {HISTORY_TURN_LIMIT}"
            )));
        }
        let limit = if params.latest_turn {
            params.limit.unwrap_or(HISTORY_TURN_LIMIT)
        } else {
            params.limit.unwrap_or(HISTORY_PAGE_LIMIT)
        };
        let window = params.latest_turn || params.before.is_some();
        if window && limit == 0 {
            return Err(RpcError::invalid("history window limit must be at least 1"));
        }
        if let Some(before) = params.state_before
            && (window || before == 0 || limit == 0 || limit > HISTORY_PAGE_LIMIT)
        {
            return Err(RpcError::invalid("Invalid state history range or limit"));
        }
        if (window || params.state_before.is_some()) && !rpc.index.has_session_store() {
            return Err(RpcError::invalid(
                "history windows require the native Session store",
            ));
        }
        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().expect("validated branchId");
        let mut dispatched = match session.dispatch_watch(branch) {
            Ok(dispatched) => Some(dispatched),
            Err(AgentError::BranchEnded(_)) => None,
            Err(error) => return Err(RpcError::from(error)),
        };
        let head = session.sequence(branch).map_err(RpcError::from)?;
        let position = dispatched
            .as_ref()
            .map_or(head, |dispatched| dispatched.borrow().sequence);
        let through = match params.through {
            Some(through) => {
                if through > position {
                    return Err(RpcError::invalid("Future dispatched history position"));
                }
                through
            }
            None => head,
        };
        let after = params.after.unwrap_or(0);
        if after > through {
            return Err(RpcError::invalid("History cursor exceeds fixed position"));
        }
        if params.before.is_some_and(|before| before > through) {
            return Err(RpcError::invalid("History cursor exceeds fixed position"));
        }
        if let Some(dispatched) = &mut dispatched {
            loop {
                let state = dispatched.borrow().clone();
                if let Some(error) = state.failure {
                    return Err(RpcError::from(error));
                }
                if state.sequence >= through {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = self.closed.cancelled() => return Err(RpcError::wire(-32000, "Connection closed")),
                    _ = rpc.unloading.cancelled() => return Err(RpcError::reloading()),
                    changed = dispatched.changed() => {
                        if changed.is_err() {
                            // The line ended while the call waited: its stored
                            // head is complete and a read of it serves that.
                            if session.ended_head(branch).is_none() {
                                return Err(RpcError::closed());
                            }
                            break;
                        }
                    }
                }
            }
        }
        if let Some(before) = params.state_before {
            if before > through.saturating_add(1) || after >= before {
                return Err(RpcError::invalid(
                    "State history cursor exceeds fixed position",
                ));
            }
            let tree = session
                .session_service::<TreeCommands>()
                .map_err(history_error)?;
            return state_history(
                &tree,
                branch,
                after,
                before,
                through,
                limit,
                self.protocol_version(),
            )
            .await
            .map(Reply::History);
        }
        if window {
            let tree = session
                .session_service::<TreeCommands>()
                .map_err(history_error)?;
            let turn = if params.latest_turn {
                turn_window(&tree, branch, through).await?
            } else {
                crate::storage::TurnWindow {
                    turn_start: None,
                    window_start: 1,
                }
            };
            let before = params.before.unwrap_or_else(|| through.saturating_add(1));
            let read = if session.ended_head(branch).is_some() {
                WindowRead::Ended(&tree)
            } else {
                WindowRead::Open(&session)
            };
            let reply = window_at(
                &read,
                branch,
                before,
                limit,
                through,
                turn,
                self.protocol_version(),
            )
            .await;
            // The owner is chosen before the read: a line that ends in between
            // answers `BranchEnded`, and the tree serves the same request at its
            // fixed head.
            let reply = match reply {
                Err(error)
                    if error
                        .data
                        .as_ref()
                        .is_some_and(|data| data.app_error == "branch_ended") =>
                {
                    window_at(
                        &WindowRead::Ended(&tree),
                        branch,
                        before,
                        limit,
                        through,
                        turn,
                        self.protocol_version(),
                    )
                    .await
                }
                other => other,
            };
            return reply.map(Reply::History);
        }
        let events = rpc
            .index
            .history_page(&params.session_id, branch, after, limit, through)
            .await
            .map_err(history_error)?;
        let version = self.protocol_version();
        let mut visible_events: Vec<(u64, wire::ProductEvent)> = Vec::with_capacity(events.len());
        let mut bytes = 0usize;
        let mut next_after = after;
        let mut stopped_early = false;
        for event in events {
            let seq = event.sequence;
            if let Some(visible) = wire::ProductEvent::new(event, version) {
                let size = serde_json::to_vec(&visible)
                    .map_err(|error| RpcError::wire(-32603, error.to_string()))?
                    .len();
                if size > HISTORY_FRAME_BYTES {
                    if visible_events.is_empty() {
                        return Err(RpcError::app(
                            -32000,
                            "history_too_large",
                            "A history event exceeds the frame limit",
                        ));
                    }
                    stopped_early = true;
                    break;
                }
                if !visible_events.is_empty() && bytes + size > HISTORY_FRAME_BYTES {
                    stopped_early = true;
                    break;
                }
                bytes += size;
                visible_events.push((seq, visible));
            }
            next_after = seq;
        }
        if stopped_early && next_after > after {
            let tree = session
                .session_service::<TreeCommands>()
                .map_err(history_error)?;
            let read = if session.ended_head(branch).is_some() {
                WindowRead::Ended(&tree)
            } else {
                WindowRead::Open(&session)
            };
            let snapped = match batch_end_at_or_below(&read, branch, next_after, after + 1).await {
                Err(error)
                    if error
                        .data
                        .as_ref()
                        .is_some_and(|data| data.app_error == "branch_ended") =>
                {
                    batch_end_at_or_below(&WindowRead::Ended(&tree), branch, next_after, after + 1)
                        .await?
                }
                other => other?,
            };
            let Some(snapped) = snapped else {
                return Err(RpcError::app(
                    -32000,
                    "history_too_large",
                    "A history batch exceeds the frame limit",
                ));
            };
            next_after = snapped;
            visible_events.retain(|(seq, _)| *seq <= snapped);
        }
        Ok(Reply::History(wire::HistoryResult {
            events: visible_events.into_iter().map(|(_, ev)| ev).collect(),
            through,
            next_after,
            done: next_after == through,
            next_before: None,
            turn_start: None,
        }))
    }

    /// `session.prompts`: the operator messages the branch adopted at or below
    /// its head when the call began, oldest first, each with the start of its
    /// text. A message still queued or withdrawn is not one. With them come
    /// the chapters the branch's `mark_chapter` calls marked, oldest first.
    pub(super) async fn prompts(
        &self,
        rpc: &RpcService,
        params: Prompts,
    ) -> Result<Reply, RpcError> {
        use lacus_agent_runtime::{
            TimelineQueryDirection, TimelineQueryOrderBy, TimelineQueryScope,
        };

        let session = self.session(rpc, &params.session_id)?;
        let branch = params.branch_id.as_deref().expect("validated branchId");
        let through = session.sequence(branch).map_err(RpcError::from)?;
        let tree = session
            .session_service::<TreeCommands>()
            .map_err(history_error)?;
        let mut held = HashMap::new();
        let mut prompts = Vec::new();
        let mut from = 1;
        while from <= through {
            let reply = tree
                .query(
                    branch.to_owned(),
                    TimelineQuery {
                        omit_request_bodies: false,
                        scope: TimelineQueryScope::Branch,
                        include_publishing: false,
                        from_event: None,
                        from_sequence: Some(from),
                        order_by: TimelineQueryOrderBy::Sequence,
                        direction: TimelineQueryDirection::Ascending,
                        kinds: ["input/message", "input/applied", "input/deleted"]
                            .map(str::to_owned)
                            .to_vec(),
                        flags: Vec::new(),
                        event_id: None,
                        predicate: None,
                        limit: std::num::NonZeroU64::new(PROMPTS_PAGE)
                            .expect("a page keeps one event"),
                        offset: 0,
                    },
                )
                .await
                .map_err(history_error)?;
            for event in reply
                .events
                .iter()
                .filter(|event| event.sequence <= through)
            {
                match &event.kind {
                    EventKind::InputMessage(data) => {
                        if let Some(user) = &data.user {
                            held.insert(
                                event.id.clone(),
                                wire::Prompt {
                                    sequence: event.sequence,
                                    create_at: event.create_at,
                                    preview: prompt_preview(&user.content),
                                },
                            );
                        }
                    }
                    EventKind::InputApplied(data) => {
                        if let Some(prompt) = held.remove(&data.input_id) {
                            prompts.push(prompt);
                        }
                    }
                    EventKind::InputDeleted(data) => {
                        held.remove(&data.input_id);
                    }
                    _ => unreachable!("the read selects input facts"),
                }
            }
            match reply.events.last() {
                Some(last) if reply.events.len() as u64 == PROMPTS_PAGE => {
                    from = last.sequence + 1;
                }
                _ => break,
            }
        }
        let chapters = chapters(&tree, branch, through).await?;
        Ok(Reply::Prompts(wire::PromptsResult {
            through,
            prompts,
            chapters,
        }))
    }

    pub(super) async fn end_branch(
        &self,
        rpc: &RpcService,
        params: BranchEnd,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        session
            .end_branch(
                &params.branch_id,
                BranchSource::Host {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                },
            )
            .await
            .map_err(RpcError::from)?;
        Ok(Reply::empty())
    }

    pub(super) async fn create_branch(
        &self,
        rpc: &RpcService,
        params: BranchCreate,
    ) -> Result<Reply, RpcError> {
        let session = self.session(rpc, &params.session_id)?;
        session
            .state(&params.parent_branch_id)
            .map_err(RpcError::from)?;
        if params.prompt.trim().is_empty() {
            return Err(RpcError::invalid("Branch prompt must not be empty"));
        }
        if !session
            .config()
            .tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|name| name == "branch"))
        {
            return Err(RpcError::invalid("Branch tool is not enabled"));
        }
        let boundary = lacus_agent_capabilities::history::validate_context_boundary_in(
            &session,
            &params.parent_branch_id,
            params.at,
        )
        .await
        .map_err(RpcError::from)?;
        boundary.map_err(RpcError::invalid)?;
        // A blocked prompt creates no branch (Hooks A.6.2). A branch's first
        // input is built from the prompt alone, so the checks' contexts are
        // dropped.
        match self
            .submit_check(
                rpc,
                &session,
                SubmitCheckRequest {
                    entry: SubmitEntry::Branch,
                    branch_id: params.parent_branch_id.clone(),
                    user: Some(UserInput {
                        content: vec![ContentBlock::Text {
                            text: params.prompt.clone(),
                        }],
                    }),
                    mode: InputMode::Queue,
                },
            )
            .await?
        {
            SubmitCheckReply::Block { message } => {
                return Err(RpcError::app(-32000, "input_blocked", message));
            }
            SubmitCheckReply::Proceed { blocks } if !blocks.is_empty() => {
                tracing::warn!(
                    contexts = blocks.len(),
                    "submit check contexts dropped: a branch's first input is its prompt"
                );
            }
            SubmitCheckReply::Proceed { .. } => {}
        }
        let id = session
            .branch(
                params.parent_branch_id,
                params.at,
                BranchOptions {
                    prompt: params.prompt,
                    source: BranchSource::Host {
                        operation_id: uuid::Uuid::new_v4().to_string(),
                    },
                },
            )
            .await
            .map_err(RpcError::from)?;
        let branch = session
            .branches()
            .into_iter()
            .find(|branch| branch.id == id)
            .or_else(|| {
                session
                    .session_service::<TreeCommands>()
                    .ok()
                    .and_then(|tree| tree.info(id.clone()).ok())
            })
            .ok_or_else(|| RpcError::from(lacus_agent_runtime::AgentError::BranchEnded(id)))?;
        Ok(Reply::BranchCreate(wire::CreateResult {
            branch: branch.into(),
        }))
    }
}

async fn state_history(
    tree: &TreeCommands,
    branch: &str,
    after: u64,
    before: u64,
    through: u64,
    limit: usize,
    version: u32,
) -> Result<wire::HistoryResult, RpcError> {
    use lacus_agent_runtime::{TimelineQueryDirection, TimelineQueryOrderBy, TimelineQueryScope};

    let mut events = Vec::new();
    let mut next_after = before - 1;
    let mut bytes = 0;
    if next_after > after {
        let facts = tree
            .query(
                branch.to_owned(),
                TimelineQuery {
                    omit_request_bodies: false,
                    scope: TimelineQueryScope::Branch,
                    include_publishing: false,
                    from_event: None,
                    from_sequence: Some(after + 1),
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Ascending,
                    kinds: [
                        "input/message",
                        "input/applied",
                        "input/deleted",
                        "session/forked",
                        "branch/start",
                        "branch/create",
                        "branch/create-failed",
                        "branch/ended",
                        "context/configured",
                        "model/usage",
                        "turn/start",
                        "turn/end",
                        "exec/started",
                        "exec/ended",
                        "collaboration/request",
                        "collaboration/delivered",
                        "collaboration/result",
                    ]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                    flags: Vec::new(),
                    event_id: None,
                    predicate: None,
                    offset: 0,
                    limit: std::num::NonZeroU64::new(limit as u64).expect("positive history limit"),
                },
            )
            .await
            .map_err(history_error)?;
        let full = facts.events.len() == limit;
        let mut last = after;
        for event in facts.events {
            if event.sequence >= before {
                next_after = before - 1;
                break;
            }
            let sequence = event.sequence;
            if let Some(visible) = wire::ProductEvent::new(event, version) {
                let size = serde_json::to_vec(&visible)
                    .map_err(|error| RpcError::wire(-32603, error.to_string()))?
                    .len();
                if size > HISTORY_FRAME_BYTES {
                    return Err(RpcError::app(
                        -32000,
                        "history_too_large",
                        "A workspace state event exceeds the frame limit",
                    ));
                }
                if !events.is_empty() && bytes + size > HISTORY_TURN_BYTES {
                    next_after = last;
                    break;
                }
                events.push(visible);
                bytes += size;
            }
            last = sequence;
            if full {
                next_after = last;
            }
        }
    }
    Ok(wire::HistoryResult {
        events,
        through,
        next_after,
        done: next_after == before - 1,
        next_before: None,
        turn_start: None,
    })
}

/// The default page of a `session.history` read without `latestTurn`.
const HISTORY_PAGE_LIMIT: usize = 256;
/// The default and largest page of a `latestTurn` read.
const HISTORY_TURN_LIMIT: usize = 4096;
/// Encoded `ProductEvent` bytes a `latestTurn` reply aims for. A Timeline
/// batch is the smallest unit the window can trim, so a batch above this is
/// returned whole rather than split.
const HISTORY_TURN_BYTES: usize = 4 * 1024 * 1024;
/// The largest reply a `latestTurn` page may produce: below the transport's
/// 16 MiB frame, with room for the envelope. A batch above it cannot be sent
/// and the read fails `history_too_large`.
const HISTORY_FRAME_BYTES: usize = crate::outbound::MAX_FRAME_BYTES - 64 * 1024;
/// Facts one page of the window's anchor read keeps.
const TURN_WINDOW_PAGE: u64 = 256;
/// Input facts one page of a `session.prompts` read keeps.
const PROMPTS_PAGE: u64 = 256;
/// Characters of a message's text a `session.prompts` item keeps.
const PROMPT_PREVIEW_CHARS: usize = 200;

/// The chapters the `mark_chapter` calls of `branch` at or below `through`
/// marked, oldest first; a call whose input marks none is left out, as the
/// tool refused it.
async fn chapters(
    tree: &TreeCommands,
    branch: &str,
    through: u64,
) -> Result<Vec<wire::ChapterMark>, RpcError> {
    use lacus_agent_runtime::{
        TimelineQueryDirection, TimelineQueryOrderBy, TimelineQueryPredicate, TimelineQueryScope,
    };

    let mut chapters = Vec::new();
    let mut from = 1;
    while from <= through {
        let reply = tree
            .query(
                branch.to_owned(),
                TimelineQuery {
                    omit_request_bodies: false,
                    scope: TimelineQueryScope::Branch,
                    include_publishing: false,
                    from_event: None,
                    from_sequence: Some(from),
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Ascending,
                    kinds: vec!["step/tool-use".to_owned()],
                    flags: Vec::new(),
                    event_id: None,
                    predicate: Some(TimelineQueryPredicate {
                        path: "call.name".to_owned(),
                        value: crate::widgets::CHAPTER_TOOL.into(),
                    }),
                    limit: std::num::NonZeroU64::new(PROMPTS_PAGE).expect("a page keeps one event"),
                    offset: 0,
                },
            )
            .await
            .map_err(history_error)?;
        for event in reply
            .events
            .iter()
            .filter(|event| event.sequence <= through)
        {
            if let EventKind::ToolUse(data) = &event.kind
                && let Ok(chapter) = crate::widgets::chapter(&data.call.input)
            {
                chapters.push(wire::ChapterMark {
                    sequence: event.sequence,
                    create_at: event.create_at,
                    title: chapter.title,
                    summary: chapter.summary,
                });
            }
        }
        match reply.events.last() {
            Some(last) if reply.events.len() as u64 == PROMPTS_PAGE => {
                from = last.sequence + 1;
            }
            _ => break,
        }
    }
    Ok(chapters)
}

fn history_error(error: AgentError) -> RpcError {
    match error {
        AgentError::InvalidInput(message) => RpcError::invalid(message),
        error => RpcError::from(error),
    }
}

/// An operator message in the operator's own words (without a loaded Skill's
/// block and the `$skill:` references), its whitespace runs joined into
/// single spaces, cut to `PROMPT_PREVIEW_CHARS`.
fn prompt_preview(content: &[lacus_agent_types::ContentBlock]) -> String {
    lacus_agent_capabilities::skills::operator_words(content)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(PROMPT_PREVIEW_CHARS)
        .collect()
}

/// The newest turn at `through` and the first sequence a window over it
/// includes (session-history-window §4.2): the turn's start, and the messages
/// its first request consumed or, when it has yet to take one, the newest
/// message at or below the start, moved down to the start of its atomic batch.
async fn turn_window(
    tree: &TreeCommands,
    branch: &str,
    through: u64,
) -> Result<crate::storage::TurnWindow, RpcError> {
    if through == 0 {
        return Ok(crate::storage::TurnWindow {
            turn_start: None,
            window_start: 1,
        });
    }
    let page = |kinds: Vec<String>,
                direction: TimelineQueryDirection,
                from: Option<u64>,
                event_id: Option<String>| TimelineQuery {
        omit_request_bodies: false,
        scope: TimelineQueryScope::Branch,
        include_publishing: false,
        from_event: None,
        from_sequence: from,
        order_by: TimelineQueryOrderBy::Sequence,
        direction,
        kinds,
        flags: Vec::new(),
        event_id,
        predicate: None,
        limit: std::num::NonZeroU64::new(TURN_WINDOW_PAGE).expect("a page keeps one event"),
        offset: 0,
    };
    let turned = tree
        .query(
            branch.to_owned(),
            page(
                vec!["turn/start".into()],
                TimelineQueryDirection::Descending,
                Some(through),
                None,
            ),
        )
        .await
        .map_err(history_error)?;
    let Some(turn_start) = turned.events.first().map(|event| event.sequence) else {
        return Ok(crate::storage::TurnWindow {
            turn_start: None,
            window_start: 1,
        });
    };
    let first_step = tree
        .query(
            branch.to_owned(),
            page(
                vec!["step/model-start".into()],
                TimelineQueryDirection::Ascending,
                Some(turn_start.saturating_add(1)),
                None,
            ),
        )
        .await
        .map_err(history_error)?
        .events
        .first()
        .map(|event| event.sequence)
        .filter(|sequence| *sequence <= through);
    let mut window_start = turn_start;
    let mut consumed = false;
    if let Some(first_step) = first_step {
        let mut from = turn_start.saturating_add(1);
        loop {
            let reply = tree
                .query(
                    branch.to_owned(),
                    page(
                        vec!["input/consumed".into()],
                        TimelineQueryDirection::Ascending,
                        Some(from),
                        None,
                    ),
                )
                .await
                .map_err(history_error)?;
            let short = (reply.events.len() as u64) < TURN_WINDOW_PAGE;
            let mut next = None;
            for event in &reply.events {
                if event.sequence >= first_step {
                    break;
                }
                next = Some(event.sequence.saturating_add(1));
                let EventKind::InputConsumed(data) = &event.kind else {
                    unreachable!("the read selects consumed inputs")
                };
                let input = tree
                    .query(
                        branch.to_owned(),
                        page(
                            Vec::new(),
                            TimelineQueryDirection::Ascending,
                            None,
                            Some(data.input_id.clone()),
                        ),
                    )
                    .await
                    .map_err(history_error)?;
                if let Some(sequence) = input.events.first().map(|event| event.sequence) {
                    window_start = window_start.min(sequence);
                    consumed = true;
                }
            }
            match next {
                Some(next) if !short => from = next,
                _ => break,
            }
        }
    }
    if !consumed {
        let newest = tree
            .query(
                branch.to_owned(),
                page(
                    vec!["input/message".into()],
                    TimelineQueryDirection::Descending,
                    Some(turn_start),
                    None,
                ),
            )
            .await
            .map_err(history_error)?;
        if let Some(sequence) = newest.events.first().map(|event| event.sequence) {
            window_start = window_start.min(sequence);
        }
    }
    while window_start > 1 {
        match tree.batch_end(branch.to_owned(), window_start - 1).await {
            Ok(()) => break,
            Err(AgentError::InvalidInput(_)) => window_start -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(crate::storage::TurnWindow {
        turn_start: Some(turn_start),
        window_start,
    })
}

/// Where a window read's facts come from: a live line's own Timeline, through
/// its Session, or an ended line's stored history, through the tree that owns
/// its fixed head (ADR 021 D2).
enum WindowRead<'a> {
    Open(&'a Session),
    Ended(&'a TreeCommands),
}

impl WindowRead<'_> {
    async fn query(
        &self,
        branch: &str,
        query: TimelineQuery,
    ) -> Result<lacus_agent_runtime::TimelineQueryReply, AgentError> {
        match self {
            Self::Open(session) => session.query(branch, query).await,
            Self::Ended(tree) => tree.query(branch.to_owned(), query).await,
        }
    }

    async fn batch_end(&self, branch: &str, sequence: u64) -> Result<(), AgentError> {
        match self {
            Self::Open(session) => session.batch_end(branch, sequence).await,
            Self::Ended(tree) => tree.batch_end(branch.to_owned(), sequence).await,
        }
    }
}

async fn window_at(
    read: &WindowRead<'_>,
    branch: &str,
    before: u64,
    limit: usize,
    through: u64,
    turn: crate::storage::TurnWindow,
    version: u32,
) -> Result<wire::HistoryResult, RpcError> {
    let events = window_page(read, branch, before, limit, through, turn.window_start).await?;
    history_window(read, branch, events, through, turn, version).await
}

/// The newest events below `before` inside `window_start..=through`
/// (session-history-window §4.2), read through the loaded line's query or the
/// tree's stored read. The page ends at the newest batch end at or below
/// `before - 1` and starts at a batch start; `batch_end` settles both ends
/// because a query page may begin and end inside an atomic batch (ADR 020 D4).
async fn window_page(
    read: &WindowRead<'_>,
    branch: &str,
    before: u64,
    limit: usize,
    through: u64,
    window_start: u64,
) -> Result<Vec<Arc<lacus_agent_types::AgentEvent>>, RpcError> {
    if through > 0 {
        read.batch_end(branch, through)
            .await
            .map_err(history_error)?;
    }
    let top = before.saturating_sub(1).min(through);
    if top == 0 || top < window_start || limit == 0 {
        return Ok(Vec::new());
    }
    let Some(end) = batch_end_at_or_below(read, branch, top, window_start).await? else {
        return Ok(Vec::new());
    };
    let mut low = end
        .saturating_sub(limit.saturating_sub(1) as u64)
        .max(1)
        .max(window_start);
    loop {
        let events = window_events(read, branch, low, end).await?;
        let Some(first) = events.first().map(|event| event.sequence) else {
            return Ok(Vec::new());
        };
        if low <= window_start || low == 1 {
            return Ok(events);
        }
        let start = batch_start(read, branch, first, window_start).await?;
        if start >= low {
            return Ok(events);
        }
        low = start;
    }
}

/// The greatest atomic-batch end at or below `top`, searching no lower than
/// `floor`; `None` when the window holds none.
async fn batch_end_at_or_below(
    read: &WindowRead<'_>,
    branch: &str,
    top: u64,
    floor: u64,
) -> Result<Option<u64>, RpcError> {
    let mut probe = top;
    while probe >= floor && probe > 0 {
        match read.batch_end(branch, probe).await {
            Ok(()) => return Ok(Some(probe)),
            Err(AgentError::InvalidInput(_)) => probe -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(None)
}

/// The first sequence of the batch holding `sequence`, searching no lower
/// than `floor`, which is where a window that begins inside the batch starts.
async fn batch_start(
    read: &WindowRead<'_>,
    branch: &str,
    sequence: u64,
    floor: u64,
) -> Result<u64, RpcError> {
    let mut probe = sequence.saturating_sub(1);
    while probe >= floor && probe > 0 {
        match read.batch_end(branch, probe).await {
            Ok(()) => return Ok(probe + 1),
            Err(AgentError::InvalidInput(_)) => probe -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(floor)
}

/// `low..=end` through the source query.
async fn window_events(
    read: &WindowRead<'_>,
    branch: &str,
    low: u64,
    end: u64,
) -> Result<Vec<Arc<lacus_agent_types::AgentEvent>>, RpcError> {
    let limit = end.saturating_sub(low).saturating_add(1).max(1);
    Ok(read
        .query(
            branch,
            TimelineQuery {
                omit_request_bodies: true,
                scope: TimelineQueryScope::Branch,
                include_publishing: false,
                from_event: None,
                from_sequence: Some(low),
                order_by: TimelineQueryOrderBy::Sequence,
                direction: TimelineQueryDirection::Ascending,
                kinds: Vec::new(),
                flags: Vec::new(),
                event_id: None,
                predicate: None,
                limit: std::num::NonZeroU64::new(limit).expect("a page keeps one event"),
                offset: 0,
            },
        )
        .await
        .map_err(history_error)?
        .events)
}

/// One event of a window page with its encoded visible form and size.
struct WindowItem {
    sequence: u64,
    bytes: usize,
    visible: Option<wire::ProductEvent>,
}

/// Builds a newest-first window reply: the newest whole batches within the
/// event and byte limits. The newest batch is always kept; one above the byte
/// limit fails `history_too_large` rather than produce a frame the transport
/// could drop. A page within the byte target needs no batch edges beyond its
/// own ends; a larger one walks batches down from the newest, so the store's
/// `batch_end` is asked only for the events the trim inspects.
async fn history_window(
    read: &WindowRead<'_>,
    branch: &str,
    events: Vec<Arc<lacus_agent_types::AgentEvent>>,
    through: u64,
    turn: crate::storage::TurnWindow,
    version: u32,
) -> Result<wire::HistoryResult, RpcError> {
    let mut items = Vec::with_capacity(events.len());
    let mut total = 0;
    for event in events {
        let sequence = event.sequence;
        let visible = wire::ProductEvent::new(event, version);
        let bytes = match &visible {
            Some(product) => serde_json::to_vec(product)
                .map_err(|error| RpcError::wire(-32603, error.to_string()))?
                .len(),
            None => 0,
        };
        total += bytes;
        items.push(WindowItem {
            sequence,
            bytes,
            visible,
        });
    }
    let keep_from = if total <= HISTORY_TURN_BYTES {
        0
    } else {
        let mut end = items.len();
        let mut total = 0;
        let mut keep_from = items.len();
        let mut newest = true;
        while end > 0 {
            let begin = batch_begin(read, branch, &items, end).await?;
            let bytes: usize = items[begin..end].iter().map(|item| item.bytes).sum();
            if newest {
                if bytes > HISTORY_FRAME_BYTES {
                    return Err(RpcError::app(
                        -32000,
                        "history_too_large",
                        format!(
                            "The newest history batch is {bytes} bytes; a reply frame allows {HISTORY_FRAME_BYTES}"
                        ),
                    ));
                }
                total = bytes;
                keep_from = begin;
                newest = false;
            } else if total + bytes <= HISTORY_TURN_BYTES {
                total += bytes;
                keep_from = begin;
            } else {
                break;
            }
            end = begin;
        }
        keep_from
    };
    let kept = items.split_off(keep_from);
    let next_before = kept.first().map(|item| item.sequence);
    let next_after = kept.last().map_or(through, |item| item.sequence);
    let done = next_before.is_none_or(|sequence| sequence <= turn.window_start);
    Ok(wire::HistoryResult {
        events: kept.into_iter().filter_map(|item| item.visible).collect(),
        through,
        next_after,
        done,
        next_before,
        turn_start: turn.turn_start,
    })
}

/// Where the batch ending at `items[end - 1]` begins. `end - 1` ends a batch;
/// walking down one event at a time, the batch-end check says whether the
/// event below starts a batch of its own, and every event above it shares this
/// one.
async fn batch_begin(
    read: &WindowRead<'_>,
    branch: &str,
    items: &[WindowItem],
    end: usize,
) -> Result<usize, RpcError> {
    let mut begin = end - 1;
    while begin > 0 {
        match read.batch_end(branch, items[begin - 1].sequence).await {
            Ok(()) => break,
            Err(AgentError::InvalidInput(_)) => begin -= 1,
            Err(error) => return Err(history_error(error)),
        }
    }
    Ok(begin)
}
