//! `sessionMethods["session.context"]`: manual compaction and the usage
//! query, exposed from their owners (ContextCompaction §4.1), and
//! `sessionMethods["session.usage"]`: the model calls every line recorded.
use crate::{
    agent_loop::AgentLoop,
    context_preparation::{ContextOpError, ContextPreparation},
    host::add_usage,
    methods::{Interruption, MethodDecl, RpcError, SessionMethods, params, reply},
    timeline_tree::TreeCommands,
};
use lacus_agent_runtime::{
    AgentError, Branch, Names, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryPredicate, TimelineQueryScope,
};
use lacus_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    num::NonZeroU64,
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

pub const NAMESPACE: &str = "session.context";
/// The namespace of the model-usage report, served beside the context queries
/// because both read the Session's Timeline.
pub const USAGE_NAMESPACE: &str = "session.usage";
const MAIN_BRANCH: &str = "main";

pub struct ContextMethodsPlugin {
    tree: Key<TreeCommands>,
    methods: Key<SessionMethods>,
}
impl ContextMethodsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tree: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for ContextMethodsPlugin {
    fn name(&self) -> &str {
        "ContextMethods"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.tree.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let methods = ctx.require_at(&self.methods)?;
            let report_tree = tree.clone();
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new("session.context.compact", true, Interruption::Report),
                    MethodDecl::new("session.context.usage", false, Interruption::Report),
                ],
                Arc::new(move |method, value, cancel, _| {
                    let tree = tree.clone();
                    Box::pin(async move {
                        #[derive(serde::Deserialize)]
                        #[serde(rename_all = "camelCase")]
                        struct Params {
                            branch_id: String,
                            #[serde(default)]
                            instructions: Option<String>,
                        }
                        let Params {
                            branch_id,
                            instructions,
                        } = params(value)?;
                        let branch = tree.get(&branch_id)?;
                        match method.as_str() {
                            "session.context.compact" => {
                                compact(&branch, normalize_focus(instructions), &cancel).await
                            }
                            _ => usage(&branch, cancel).await,
                        }
                    })
                }),
            )?;
            methods.register(
                ctx,
                USAGE_NAMESPACE,
                vec![MethodDecl::new(
                    "session.usage.report",
                    false,
                    Interruption::Report,
                )],
                Arc::new(move |_, _, cancel, _| {
                    let tree = report_tree.clone();
                    Box::pin(async move { usage_report(&tree, &cancel).await })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
fn normalize_focus(instructions: Option<String>) -> Option<String> {
    const MAX_FOCUS_CHARS: usize = 2_000;
    let trimmed = instructions?.trim().to_owned();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_FOCUS_CHARS {
        Some(trimmed)
    } else {
        Some(trimmed.chars().take(MAX_FOCUS_CHARS).collect())
    }
}

/// Writes `context/compact`, or joins the outstanding command, and waits for
/// the result that carries that command.
async fn compact(
    branch: &Branch,
    instructions: Option<String>,
    cancel: &CancellationToken,
) -> Result<Value, RpcError> {
    let command = branch
        .service::<AgentLoop>()?
        .compact_with_instructions(instructions)?;
    let publication = branch.publication();
    let mut watch = publication.watch();
    let mut dispatch = branch.dispatch_watch();
    let mut after = command;
    loop {
        let (head, closed) = *watch.borrow_and_update();
        if head > after {
            let result = branch
                .query(TimelineQuery {
                    omit_request_bodies: false,
                    scope: TimelineQueryScope::Branch,
                    include_publishing: false,
                    from_event: None,
                    from_sequence: Some(after + 1),
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Ascending,
                    kinds: vec!["context/compaction".into()],
                    flags: Vec::new(),
                    event_id: None,
                    predicate: Some(TimelineQueryPredicate {
                        path: "command".into(),
                        value: json!(command),
                    }),
                    limit: NonZeroU64::MIN,
                    offset: 0,
                })
                .await?
                .events
                .into_iter()
                .next();
            if let Some(event) = result {
                let EventKind::ContextCompaction(data) = &event.kind else {
                    unreachable!("matched a compaction")
                };
                return match &data.outcome {
                    ContextCompactionResult::Completed { .. } => {
                        reply(json!({"status": "completed", "sequence": event.sequence}))
                    }
                    ContextCompactionResult::Skipped { reason, .. } => {
                        reply(json!({"status": "skipped", "reason": reason}))
                    }
                    ContextCompactionResult::Failed { error, .. } => {
                        Err(RpcError::app(-32000, "compaction_failed", error.clone()))
                    }
                    ContextCompactionResult::Cancelled { reason } => Err(RpcError::app(
                        -32000,
                        "compaction_cancelled",
                        reason.clone(),
                    )),
                };
            }
            after = head;
        }
        if let Some(error) = publication
            .failure()
            .or_else(|| dispatch.borrow_and_update().failure.clone())
        {
            return Err(error.into());
        }
        if closed || branch.is_closing() {
            return Err(RpcError::closed());
        }
        tokio::select! {
            changed = watch.changed() => {
                if changed.is_err() {
                    return Err(RpcError::closed());
                }
            }
            changed = dispatch.changed() => {
                if changed.is_err() {
                    return Err(RpcError::closed());
                }
            }
            _ = cancel.cancelled() => return Err(RpcError::interrupted()),
        }
    }
}

async fn usage(branch: &Branch, cancel: CancellationToken) -> Result<Value, RpcError> {
    match branch.service::<ContextPreparation>()?.usage(cancel).await {
        Ok(usage) => reply(usage),
        Err(ContextOpError::NotConfigured) => Err(RpcError::app(
            -32000,
            "context_not_configured",
            ContextOpError::NotConfigured.to_string(),
        )),
        Err(ContextOpError::Model(error)) => Err(RpcError::app(
            -32000,
            "context_model_failed",
            error.to_string(),
        )),
        Err(ContextOpError::Read(error)) => Err(error.into()),
    }
}

/// Sums the `model/usage` facts of every line into the Session's totals, and
/// the main line's by turn. It writes nothing and reads each line to its
/// published head.
async fn usage_report(tree: &TreeCommands, cancel: &CancellationToken) -> Result<Value, RpcError> {
    const PAGE: u64 = 1000;
    let mut session = Totals::default();
    let mut branches = Vec::new();
    let mut turns = Turns::default();
    let mut models: HashMap<String, (String, String)> = HashMap::new();
    let mut by_model: BTreeMap<(String, String), Totals> = BTreeMap::new();
    for info in tree.list_all() {
        let main = info.id == MAIN_BRANCH;
        let mut line = Totals::default();
        let mut after = 0;
        loop {
            if cancel.is_cancelled() {
                return Err(RpcError::interrupted());
            }
            let read = match tree
                .query(
                    info.id.clone(),
                    TimelineQuery {
                        omit_request_bodies: true,
                        scope: TimelineQueryScope::Branch,
                        include_publishing: false,
                        from_event: None,
                        from_sequence: Some(after + 1),
                        order_by: TimelineQueryOrderBy::Sequence,
                        direction: TimelineQueryDirection::Ascending,
                        kinds: vec!["model/call".into(), "model/usage".into()],
                        flags: Vec::new(),
                        event_id: None,
                        predicate: None,
                        limit: NonZeroU64::new(PAGE).expect("a nonzero page"),
                        offset: 0,
                    },
                )
                .await
            {
                Ok(read) => read,
                Err(AgentError::UnknownBranch(_)) => break,
                Err(error) => return Err(error.into()),
            };
            let page = read.events.len() as u64;
            for event in &read.events {
                match &event.kind {
                    EventKind::ModelCall(data) => {
                        models.insert(
                            data.request_id.clone(),
                            (
                                data.request.provider_id.clone(),
                                data.request.model_id.clone(),
                            ),
                        );
                    }
                    EventKind::ModelUsage(data) => {
                        line.add(&data.usage);
                        if main {
                            turns.add(&data.turn_id, event.create_at, &data.usage);
                        }
                        if let Some((provider_id, model_id)) = models.get(&data.request_id) {
                            by_model
                                .entry((provider_id.clone(), model_id.clone()))
                                .or_default()
                                .add(&data.usage);
                        }
                    }
                    _ => {}
                }
                after = event.sequence;
            }
            if page < PAGE {
                break;
            }
        }
        if line.calls == 0 {
            continue;
        }
        session.merge(&line);
        branches.push(BranchUsage {
            branch_id: info.id,
            report: line.report(),
        });
    }
    let by_model = by_model
        .into_iter()
        .map(|((provider_id, model_id), totals)| ModelUsage {
            provider_id,
            model_id,
            report: totals.report(),
        })
        .collect();
    reply(SessionUsage {
        report: session.report(),
        branches,
        turns: turns.report(),
        by_model,
    })
}

/// The main line's tally by turn, in the order the turns first reported.
#[derive(Default)]
struct Turns {
    order: Vec<(String, u64, Totals)>,
    index: HashMap<String, usize>,
}
impl Turns {
    fn add(&mut self, turn_id: &str, at: u64, usage: &Usage) {
        let index = *self.index.entry(turn_id.to_owned()).or_insert_with(|| {
            self.order.push((turn_id.to_owned(), at, Totals::default()));
            self.order.len() - 1
        });
        self.order[index].2.add(usage);
    }
    fn report(&self) -> Vec<TurnUsage> {
        self.order
            .iter()
            .map(|(turn_id, at, totals)| TurnUsage {
                turn_id: turn_id.clone(),
                at: *at,
                report: totals.report(),
            })
            .collect()
    }
}

/// One line's tally of the model calls it recorded. `cache_prompt_tokens`
/// counts the prompts of the calls that reported cache reads, the base of a
/// hit rate.
#[derive(Default)]
struct Totals {
    calls: u64,
    usage: Option<Usage>,
    cache_prompt_tokens: Option<f64>,
}
impl Totals {
    fn add(&mut self, usage: &Usage) {
        self.calls += 1;
        add_usage(&mut self.usage, usage.clone());
        if usage.cache_read_tokens.is_some() {
            *self.cache_prompt_tokens.get_or_insert(0.) += usage.prompt_tokens;
        }
    }
    fn merge(&mut self, other: &Totals) {
        self.calls += other.calls;
        if let Some(usage) = &other.usage {
            add_usage(&mut self.usage, usage.clone());
        }
        if let Some(tokens) = other.cache_prompt_tokens {
            *self.cache_prompt_tokens.get_or_insert(0.) += tokens;
        }
    }
    fn report(&self) -> UsageReport {
        let usage = self.usage.as_ref();
        UsageReport {
            calls: self.calls,
            prompt_tokens: usage.map_or(0., |usage| usage.prompt_tokens),
            completion_tokens: usage.map_or(0., |usage| usage.completion_tokens),
            total_tokens: usage.map_or(0., |usage| usage.total_tokens),
            cache_read_tokens: usage.and_then(|usage| usage.cache_read_tokens),
            cache_write_tokens: usage.and_then(|usage| usage.cache_write_tokens),
            cache_write_1h_tokens: usage.and_then(|usage| usage.cache_write_1h_tokens),
            cache_prompt_tokens: self.cache_prompt_tokens,
            reasoning_tokens: usage.and_then(|usage| usage.reasoning_tokens),
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageReport {
    calls: u64,
    prompt_tokens: f64,
    completion_tokens: f64,
    total_tokens: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_read_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_write_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_write_1h_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_prompt_tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_tokens: Option<f64>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BranchUsage {
    branch_id: String,
    #[serde(flatten)]
    report: UsageReport,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionUsage {
    #[serde(flatten)]
    report: UsageReport,
    branches: Vec<BranchUsage>,
    turns: Vec<TurnUsage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    by_model: Vec<ModelUsage>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelUsage {
    provider_id: String,
    model_id: String,
    #[serde(flatten)]
    report: UsageReport,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnUsage {
    turn_id: String,
    at: u64,
    #[serde(flatten)]
    report: UsageReport,
}
