use super::{SessionStore, sqlite::error};
use crate::protocol::{SessionSearchHit, SessionSummary};
use lacus_agent_runtime::{
    AgentError, Result, TimelineKey, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope, TimelineStore,
};
use lacus_agent_types::{AgentEvent, ContentBlock, EventKind, ModelOutputOutcome};
use rusqlite::{Connection, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const PAGE: u64 = 256;
/// A transcript read's page: larger than the index's, as one read scans a
/// whole Session at once.
const READ_PAGE: u64 = 1024;
/// The event kinds a transcript scan reads.
const KINDS: [&str; 7] = [
    "input/message",
    "input/applied",
    "input/deleted",
    "step/text",
    "step/tool-use",
    "step/model-output-end",
    "turn/end",
];

pub(super) struct SessionSearchIndex {
    db: Connection,
    scanned: HashMap<String, Scan>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Scan {
    through: u64,
    inputs: HashMap<String, Document>,
    replies: HashMap<String, ReplyDraft>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct ReplyDraft {
    complete: Vec<Document>,
    current: Option<Document>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Document {
    sequence: u64,
    time: u64,
    /// Whether the operator wrote it; otherwise it is a reply's text.
    from_user: bool,
    text: String,
}

/// A transcript search match: the message's number on its Session's main
/// branch, who wrote it, and its text around the query.
pub(crate) struct TranscriptHit {
    pub(crate) session_id: String,
    pub(crate) sequence: u64,
    pub(crate) from_user: bool,
    pub(crate) snippet: String,
}

/// One message of a Session's conversation: an operator message the model
/// received, or the text of a reply that completed, up to a tool call.
pub(crate) struct TranscriptMessage {
    pub(crate) sequence: u64,
    pub(crate) time: u64,
    pub(crate) from_user: bool,
    pub(crate) text: String,
}

/// A main-branch read of the kinds a transcript scan reads, `limit` at a time.
fn selection(limit: u64) -> TimelineQuery {
    TimelineQuery {
        omit_request_bodies: false,
        scope: TimelineQueryScope::Branch,
        include_publishing: false,
        from_event: None,
        from_sequence: None,
        order_by: TimelineQueryOrderBy::Sequence,
        direction: TimelineQueryDirection::Ascending,
        kinds: KINDS.into_iter().map(str::to_owned).collect(),
        flags: Vec::new(),
        event_id: None,
        predicate: None,
        limit: NonZeroU64::new(limit).expect("positive page size"),
        offset: 0,
    }
}

fn main_branch(session_id: &str) -> TimelineKey {
    TimelineKey {
        session_id: session_id.to_owned(),
        branch_id: "main".into(),
    }
}

impl Scan {
    fn apply(&mut self, event: &AgentEvent, complete: &mut Vec<Document>) {
        match &event.kind {
            EventKind::InputMessage(data) => {
                if let Some(user) = &data.user {
                    // A text block after the first that starts with `<lacus-`
                    // is runtime content, such as a loaded Skill's block, not
                    // the operator's words.
                    let text = user
                        .content
                        .iter()
                        .enumerate()
                        .filter_map(|(index, block)| match block {
                            ContentBlock::Text { text }
                                if index == 0 || !text.starts_with("<lacus-") =>
                            {
                                Some(text.as_str())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !text.trim().is_empty() {
                        self.inputs.insert(
                            event.id.clone(),
                            Document {
                                sequence: event.sequence,
                                time: event.create_at,
                                from_user: true,
                                text,
                            },
                        );
                    }
                }
            }
            EventKind::InputApplied(data) => {
                if let Some(input) = self.inputs.remove(&data.input_id) {
                    complete.push(input);
                }
            }
            EventKind::InputDeleted(data) => {
                self.inputs.remove(&data.input_id);
            }
            EventKind::Text(data) => {
                let reply = self.replies.entry(data.request_id.clone()).or_default();
                if let Some(current) = reply.current.as_mut() {
                    current.text.push_str(&data.delta);
                } else {
                    reply.current = Some(Document {
                        sequence: event.sequence,
                        time: event.create_at,
                        from_user: false,
                        text: data.delta.clone(),
                    });
                }
            }
            EventKind::ToolUse(data) => {
                if let Some(reply) = self.replies.get_mut(&data.request_id)
                    && let Some(current) = reply.current.take()
                {
                    reply.complete.push(current);
                }
            }
            EventKind::ModelOutputEnd(data) => {
                if let Some(reply) = self.replies.remove(&data.request_id)
                    && matches!(data.outcome, ModelOutputOutcome::Completed { .. })
                {
                    complete.extend(
                        reply
                            .complete
                            .into_iter()
                            .chain(reply.current)
                            .filter(|part| !part.text.trim().is_empty()),
                    );
                }
            }
            EventKind::TurnEnd(_) => self.replies.clear(),
            _ => {}
        }
    }
}

fn remove_sidecar_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let _ = std::fs::remove_file(sidecar);
    }
}

fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE VIRTUAL TABLE transcript USING fts5(
            body, session_id UNINDEXED, sequence UNINDEXED, time UNINDEXED,
            from_user UNINDEXED, tokenize = 'trigram'
        );
        CREATE TABLE watermarks (
            session_id TEXT PRIMARY KEY,
            through INTEGER NOT NULL,
            scan_state TEXT NOT NULL
        );
        PRAGMA user_version = 1;",
    )
    .map_err(error)
}

fn configure_sidecar(db: &Connection) -> Result<()> {
    db.busy_timeout(Duration::from_secs(5)).map_err(error)?;
    db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
        .map_err(error)
}

fn memory_database() -> Result<Connection> {
    let db = Connection::open_in_memory().map_err(error)?;
    create_schema(&db)?;
    Ok(db)
}

fn load_watermarks(db: &Connection) -> Result<HashMap<String, Scan>> {
    let rows = {
        let mut statement = db
            .prepare("SELECT session_id, through, scan_state FROM watermarks")
            .map_err(error)?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(error)?
    };
    let mut scanned = HashMap::new();
    for (id, through, state) in rows {
        let restored = u64::try_from(through).map_err(error).and_then(|through| {
            let mut scan: Scan = serde_json::from_str(&state).map_err(error)?;
            scan.through = through;
            Ok(scan)
        });
        match restored {
            Ok(scan) => {
                scanned.insert(id, scan);
            }
            Err(_) => {
                db.execute("DELETE FROM transcript WHERE session_id = ?1", [&id])
                    .map_err(error)?;
                db.execute("DELETE FROM watermarks WHERE session_id = ?1", [&id])
                    .map_err(error)?;
            }
        }
    }
    Ok(scanned)
}

fn open_sidecar_once(path: &Path) -> Result<(Connection, HashMap<String, Scan>)> {
    let db = Connection::open(path).map_err(error)?;
    configure_sidecar(&db)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(error)?;
    if version == 0 {
        let objects: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .map_err(error)?;
        if objects != 0 {
            return Err(error("search index schema version mismatch"));
        }
        create_schema(&db)?;
        return Ok((db, HashMap::new()));
    }
    if version != 1 {
        return Err(error("search index schema version mismatch"));
    }
    db.prepare("SELECT session_id, through, scan_state FROM watermarks LIMIT 0")
        .map_err(error)?;
    db.prepare("SELECT body, session_id, sequence, time, from_user FROM transcript LIMIT 0")
        .map_err(error)?;
    let scanned = load_watermarks(&db)?;
    Ok((db, scanned))
}

fn open_sidecar(path: &Path) -> Result<(Connection, HashMap<String, Scan>)> {
    for attempt in 0..2 {
        match open_sidecar_once(path) {
            Ok(opened) => return Ok(opened),
            Err(_) if attempt == 0 => remove_sidecar_files(path),
            Err(_) => break,
        }
    }
    remove_sidecar_files(path);
    Ok((memory_database()?, HashMap::new()))
}

impl SessionSearchIndex {
    fn new(path: Option<&Path>) -> Result<Self> {
        let (db, scanned) = match path {
            Some(path) => open_sidecar(path)?,
            None => (memory_database()?, HashMap::new()),
        };
        Ok(Self { db, scanned })
    }

    fn forget_session(&mut self, id: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        delete_session_rows(&tx, id)?;
        tx.commit().map_err(error)?;
        self.scanned.remove(id);
        Ok(())
    }

    fn document_matches(
        &self,
        query: &str,
        limit: usize,
        allowed_sessions: Option<&HashSet<String>>,
    ) -> Result<Vec<TranscriptHit>> {
        if limit == 0 || allowed_sessions.is_some_and(HashSet::is_empty) {
            return Ok(Vec::new());
        }
        let tokens = parse_query(query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let fts_tokens: Vec<&str> = tokens
            .iter()
            .filter(|token| token.chars().count() >= 3)
            .map(String::as_str)
            .collect();
        let short_tokens: Vec<&str> = tokens
            .iter()
            .filter(|token| token.chars().count() < 3)
            .map(String::as_str)
            .collect();
        let mut sql = String::from("SELECT session_id, sequence, body, from_user FROM transcript");
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        if !fts_tokens.is_empty() {
            let expression = fts_tokens
                .iter()
                .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ");
            conditions.push("transcript MATCH ?");
            values.push(rusqlite::types::Value::Text(expression));
        }
        for token in &short_tokens {
            conditions.push("instr(lower(body), lower(?)) > 0");
            values.push(rusqlite::types::Value::Text((*token).to_owned()));
        }
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
        sql.push_str(if fts_tokens.is_empty() {
            " ORDER BY time DESC, session_id, sequence DESC"
        } else {
            " ORDER BY rank, time DESC, session_id, sequence DESC"
        });
        if allowed_sessions.is_none() {
            sql.push_str(" LIMIT ?");
            values.push(rusqlite::types::Value::Integer(
                i64::try_from(limit).unwrap_or(i64::MAX),
            ));
        }
        let mut statement = self.db.prepare_cached(&sql).map_err(error)?;
        let mut rows = statement.query(params_from_iter(values)).map_err(error)?;
        let mut hits = Vec::with_capacity(limit.min(64));
        while let Some(row) = rows.next().map_err(error)? {
            let session_id: String = row.get(0).map_err(error)?;
            if let Some(allowed) = allowed_sessions
                && !allowed.contains(&session_id)
            {
                continue;
            }
            let body: String = row.get(2).map_err(error)?;
            hits.push(TranscriptHit {
                session_id,
                sequence: row.get::<_, i64>(1).map_err(error)? as u64,
                from_user: row.get(3).map_err(error)?,
                snippet: snippet(&body, query, &tokens),
            });
            if hits.len() >= limit {
                break;
            }
        }
        Ok(hits)
    }
}

fn parse_query(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in query.chars() {
        if character == '"' {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            quoted = !quoted;
        } else if character.is_whitespace() && !quoted {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn find_ascii_case_insensitive(text: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let needle_bytes = needle.as_bytes();
    if needle.is_ascii() {
        let haystack = text.as_bytes();
        let last_start = haystack.len().checked_sub(needle_bytes.len())?;
        return (0..=last_start).find(|&start| {
            haystack[start..start + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes)
        });
    }
    for (start, ch) in text.char_indices() {
        let mut hay = text[start..].chars();
        let mut ndl = needle.chars();
        let mut matched = true;
        for expected in &mut ndl {
            match hay.next() {
                Some(actual) if actual.eq_ignore_ascii_case(&expected) => {}
                _ => {
                    matched = false;
                    break;
                }
            }
        }
        let _ = ch;
        if matched {
            return Some(start);
        }
    }
    None
}

fn snippet(text: &str, query: &str, tokens: &[String]) -> String {
    let at = find_ascii_case_insensitive(text, query)
        .or_else(|| {
            tokens
                .iter()
                .find_map(|token| find_ascii_case_insensitive(text, token))
        })
        .unwrap_or(0);
    let mut start = 0;
    for (count, (index, _)) in text[..at].char_indices().rev().enumerate() {
        if count == 34 {
            start = index;
            break;
        }
    }
    let end = text[start..]
        .char_indices()
        .nth(170)
        .map_or(text.len(), |(index, _)| start + index);
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        &text[start..end],
        if end < text.len() { "…" } else { "" }
    )
}

fn check(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled("Session search cancelled".into()));
    }
    Ok(())
}

fn commit_search_batch(
    db: &mut Connection,
    id: &str,
    documents: &mut Vec<Document>,
    next: &Scan,
    cancel: &CancellationToken,
) -> Result<()> {
    check(cancel)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(error)?;
    {
        let mut insert = tx
            .prepare_cached("INSERT INTO transcript VALUES (?1, ?2, ?3, ?4, ?5)")
            .map_err(error)?;
        for (index, document) in documents.iter().enumerate() {
            if index % 256 == 0 {
                check(cancel)?;
            }
            let text = document
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            insert
                .execute(params![
                    text,
                    id,
                    i64::try_from(document.sequence).map_err(error)?,
                    i64::try_from(document.time).map_err(error)?,
                    document.from_user
                ])
                .map_err(error)?;
        }
    }
    let scan_state = serde_json::to_string(next).map_err(error)?;
    tx.prepare_cached(
        "INSERT OR REPLACE INTO watermarks (session_id, through, scan_state) VALUES (?1, ?2, ?3)",
    )
    .map_err(error)?
    .execute(params![
        id,
        i64::try_from(next.through).map_err(error)?,
        scan_state
    ])
    .map_err(error)?;
    tx.commit().map_err(error)?;
    documents.clear();
    Ok(())
}

type SearchSlot = std::sync::Arc<std::sync::Mutex<Option<SessionSearchIndex>>>;

async fn with_index<T: Send + 'static>(
    slot: SearchSlot,
    path: Option<PathBuf>,
    cancel: CancellationToken,
    operation: impl FnOnce(&mut SessionSearchIndex) -> Result<T> + Send + 'static,
) -> Result<T> {
    check(&cancel)?;
    tokio::task::spawn_blocking(move || {
        check(&cancel)?;
        let mut slot = slot.lock().unwrap();
        if slot.is_none() {
            *slot = Some(SessionSearchIndex::new(path.as_deref())?);
        }
        let index = slot.as_mut().expect("search index initialized");
        let interrupt = cancel.clone();
        let _ = index
            .db
            .progress_handler(1000, Some(move || interrupt.is_cancelled()));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| operation(index)));
        let _ = index.db.progress_handler(0, None::<fn() -> bool>);
        let result = match outcome {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        };
        match result {
            Ok(value) => Ok(value),
            Err(_) if cancel.is_cancelled() => {
                Err(AgentError::Cancelled("Session search cancelled".into()))
            }
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(error)?
}

fn delete_session_rows(tx: &rusqlite::Transaction<'_>, id: &str) -> Result<()> {
    tx.execute("DELETE FROM transcript WHERE session_id = ?1", [id])
        .map_err(error)?;
    tx.execute("DELETE FROM watermarks WHERE session_id = ?1", [id])
        .map_err(error)?;
    Ok(())
}

async fn sync_sessions(
    timeline: &super::timeline::SqliteTimelineStore,
    slot: &SearchSlot,
    path: Option<&Path>,
    sessions: &[(String, u64)],
    prune: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    let visible: HashSet<String> = if prune {
        sessions.iter().map(|(id, _)| id.clone()).collect()
    } else {
        HashSet::new()
    };
    let entries: Vec<(String, u64)> = sessions.to_vec();
    let stale = with_index(
        slot.clone(),
        path.map(Path::to_path_buf),
        cancel.clone(),
        move |index| {
            let tx = index
                .db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(error)?;
            let mut removed = Vec::new();
            if prune {
                let obsolete: Vec<String> = index
                    .scanned
                    .keys()
                    .filter(|id| !visible.contains(*id))
                    .cloned()
                    .collect();
                for id in obsolete {
                    delete_session_rows(&tx, &id)?;
                    removed.push(id);
                }
            }
            let mut stale = Vec::new();
            for (id, through) in &entries {
                let scan = index.scanned.get(id);
                if scan.is_some_and(|item| item.through > *through) {
                    delete_session_rows(&tx, id)?;
                    removed.push(id.clone());
                    if *through > 0 {
                        stale.push((id.clone(), *through, Scan::default()));
                    }
                    continue;
                }
                let scan_through = scan.map_or(0, |item| item.through);
                if scan_through < *through {
                    stale.push((id.clone(), *through, scan.cloned().unwrap_or_default()));
                }
            }
            tx.commit().map_err(error)?;
            for id in removed {
                index.scanned.remove(&id);
            }
            Ok(stale)
        },
    )
    .await?;
    let selection = selection(PAGE);
    for (id, through, scan) in stale {
        check(cancel)?;
        let key = main_branch(&id);
        let mut next = scan;
        if next.through >= through {
            continue;
        }
        let mut documents = Vec::new();
        let mut pages = 0usize;
        while next.through < through {
            let batch = tokio::select! {
                result = timeline.query(&key, &selection, next.through + 1, through) => result?,
                _ = cancel.cancelled() => return Err(AgentError::Cancelled("Session search cancelled".into())),
            };
            for event in &batch.events {
                check(cancel)?;
                next.apply(event, &mut documents);
            }
            next.through = if batch.events.len() < PAGE as usize {
                through
            } else {
                batch.events.last().expect("full history page").sequence
            };
            pages += 1;
            if pages >= 8 || documents.len() >= 2_048 {
                let documents = std::mem::take(&mut documents);
                let id = id.clone();
                let next_commit = next.clone();
                let commit_cancel = cancel.clone();
                with_index(
                    slot.clone(),
                    path.map(Path::to_path_buf),
                    cancel.clone(),
                    move |index| {
                        let mut documents = documents;
                        commit_search_batch(
                            &mut index.db,
                            &id,
                            &mut documents,
                            &next_commit,
                            &commit_cancel,
                        )?;
                        index.scanned.insert(id, next_commit);
                        Ok(())
                    },
                )
                .await?;
                pages = 0;
            }
        }
        let need_commit = pages > 0 || !documents.is_empty();
        let id = id.clone();
        let next = next.clone();
        let commit_cancel = cancel.clone();
        with_index(
            slot.clone(),
            path.map(Path::to_path_buf),
            cancel.clone(),
            move |index| {
                let mut documents = documents;
                if need_commit {
                    commit_search_batch(&mut index.db, &id, &mut documents, &next, &commit_cancel)?;
                }
                index.scanned.insert(id, next);
                Ok(())
            },
        )
        .await?;
    }
    Ok(())
}

impl SessionStore {
    async fn lock_search(
        &self,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        tokio::select! {
            gate = self.search_gate.lock() => Ok(gate),
            _ = cancel.cancelled() => Err(AgentError::Cancelled("Session search cancelled".into())),
        }
    }

    pub(crate) async fn forget_search_session(&self, session_id: &str) -> Result<()> {
        let _gate = self.search_gate.lock().await;
        let slot = self.search.clone();
        let path = self.search_path.clone();
        let session_id = session_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut slot = slot.lock().unwrap();
            if slot.is_none() {
                if path.as_deref().is_some_and(Path::exists) {
                    *slot = Some(SessionSearchIndex::new(path.as_deref())?);
                } else {
                    return Ok(());
                }
            }
            if let Some(index) = slot.as_mut() {
                index.forget_session(&session_id)?;
            }
            Ok(())
        })
        .await
        .map_err(error)?
    }

    pub(crate) async fn close_search(&self) {
        let _gate = self.search_gate.lock().await;
        let slot = self.search.clone();
        let _ = tokio::task::spawn_blocking(move || {
            slot.lock().unwrap().take();
        })
        .await;
    }

    pub(crate) async fn warm_search_index(&self, cancel: CancellationToken) -> Result<()> {
        const WARMUP_BATCH: usize = 8;
        check(&cancel)?;
        let sessions = self.warmup_sessions(cancel.clone()).await?;
        for chunk in sessions.chunks(WARMUP_BATCH) {
            check(&cancel)?;
            {
                let _gate = self.lock_search(&cancel).await?;
                sync_sessions(
                    &self.timeline,
                    &self.search,
                    self.search_path.as_deref(),
                    chunk,
                    false,
                    &cancel,
                )
                .await?;
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    async fn warmup_sessions(&self, cancel: CancellationToken) -> Result<Vec<(String, u64)>> {
        self.timeline
            .db
            .run_read_cancellable(cancel, |connection| {
                let mut query = connection
                    .prepare(
                        "SELECT s.session_id, b.sequence \
                         FROM session_catalog c \
                         JOIN agent_sessions s ON s.session_id = c.session_id \
                         JOIN timeline_branches b ON b.session_id = s.session_id AND b.branch_id = 'main' \
                         LEFT JOIN session_archives a ON a.session_id = s.session_id \
                         WHERE a.session_id IS NULL AND s.leader_session_id IS NULL AND s.origin != 'internal' \
                         ORDER BY c.updated_at_ms DESC, s.session_id",
                    )
                    .map_err(error)?;
                let rows = query
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })
                    .map_err(error)?;
                let mut sessions = Vec::new();
                for row in rows {
                    let (id, sequence) = row.map_err(error)?;
                    sessions.push((id, u64::try_from(sequence).map_err(error)?));
                }
                Ok(sessions)
            })
            .await
    }

    pub(crate) async fn search_transcripts(
        &self,
        sessions: Vec<SessionSummary>,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<SessionSearchHit>> {
        Ok(self
            .search_transcript_hits(&sessions, query, limit, None, cancel)
            .await?
            .into_iter()
            .map(|hit| SessionSearchHit {
                session_id: hit.session_id,
                sequence: hit.sequence,
                snippet: hit.snippet,
            })
            .collect())
    }

    /// Up to `limit` messages of `sessions` matching `query`, best first.
    /// `sessions` is the whole set a search covers: the index drops the
    /// Sessions it scanned that are no longer among them. When
    /// `allowed_sessions` is provided, only hits belonging to those session IDs
    /// count toward `limit` without pruning other visible sessions from the index.
    pub(crate) async fn search_transcript_hits(
        &self,
        sessions: &[SessionSummary],
        query: &str,
        limit: usize,
        allowed_sessions: Option<HashSet<String>>,
        cancel: CancellationToken,
    ) -> Result<Vec<TranscriptHit>> {
        let entries: Vec<(String, u64)> = sessions
            .iter()
            .map(|item| (item.session.session_id.clone(), item.session.sequence))
            .collect();
        let _gate = self.lock_search(&cancel).await?;
        sync_sessions(
            &self.timeline,
            &self.search,
            self.search_path.as_deref(),
            &entries,
            true,
            &cancel,
        )
        .await?;
        check(&cancel)?;
        let query = query.to_owned();
        with_index(
            self.search.clone(),
            self.search_path.clone(),
            cancel,
            move |index| index.document_matches(&query, limit, allowed_sessions.as_ref()),
        )
        .await
    }

    /// `session_id`'s conversation on its main branch through `through`, in
    /// the order the model saw it: the operator's messages as they were
    /// applied and the text of each reply that completed, the words a search
    /// finds. Tool calls and their results are left out.
    pub(crate) async fn transcript(
        &self,
        session_id: &str,
        through: u64,
        cancel: CancellationToken,
    ) -> Result<Vec<TranscriptMessage>> {
        let key = main_branch(session_id);
        let selection = selection(READ_PAGE);
        let mut scan = Scan::default();
        let mut documents = Vec::new();
        while scan.through < through {
            let batch = tokio::select! {
                result = self.timeline.query(&key, &selection, scan.through + 1, through) => result?,
                _ = cancel.cancelled() => return Err(AgentError::Cancelled("Session read cancelled".into())),
            };
            for event in &batch.events {
                scan.apply(event, &mut documents);
            }
            scan.through = if batch.events.len() < READ_PAGE as usize {
                through
            } else {
                batch.events.last().expect("full history page").sequence
            };
        }
        Ok(documents
            .into_iter()
            .map(|document| TranscriptMessage {
                sequence: document.sequence,
                time: document.time,
                from_user: document.from_user,
                text: document.text.trim().to_owned(),
            })
            .collect())
    }
}
