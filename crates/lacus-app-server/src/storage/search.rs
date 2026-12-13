use super::{SessionStore, sqlite::error};
use crate::protocol::{SessionSearchHit, SessionSummary};
use lacus_agent_runtime::{
    AgentError, Result, TimelineKey, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope, TimelineStore,
};
use lacus_agent_types::{AgentEvent, ContentBlock, EventKind, ModelOutputOutcome};
use rusqlite::{Connection, params};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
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

#[derive(Clone, Default)]
struct Scan {
    through: u64,
    inputs: HashMap<String, Document>,
    replies: HashMap<String, ReplyDraft>,
}

#[derive(Clone, Default)]
struct ReplyDraft {
    complete: Vec<Document>,
    current: Option<Document>,
}

#[derive(Clone)]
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

impl SessionSearchIndex {
    fn new() -> Result<Self> {
        let db = Connection::open_in_memory().map_err(error)?;
        db.execute_batch(
            "CREATE VIRTUAL TABLE transcript USING fts5(
                body, session_id UNINDEXED, sequence UNINDEXED, time UNINDEXED,
                from_user UNINDEXED, tokenize = 'trigram'
            )",
        )
        .map_err(error)?;
        Ok(Self {
            db,
            scanned: HashMap::new(),
        })
    }

    fn document_matches(&self, query: &str, limit: usize) -> Result<Vec<TranscriptHit>> {
        let short = query.chars().count() < 3;
        let (sql, needle) = if short {
            ("SELECT session_id, sequence, body, from_user FROM transcript
              WHERE instr(lower(body), lower(?1)) > 0 ORDER BY time DESC, session_id, sequence DESC LIMIT ?2", query.to_owned())
        } else {
            ("SELECT session_id, sequence, body, from_user FROM transcript
              WHERE transcript MATCH ?1 ORDER BY rank, time DESC, session_id, sequence DESC LIMIT ?2",
             format!("\"{}\"", query.replace('"', "\"\"")))
        };
        let mut statement = self.db.prepare_cached(sql).map_err(error)?;
        let hits = statement
            .query_map(params![needle, limit as i64], |row| {
                let body: String = row.get(2)?;
                Ok(TranscriptHit {
                    session_id: row.get(0)?,
                    sequence: row.get::<_, i64>(1)? as u64,
                    from_user: row.get(3)?,
                    snippet: snippet(&body, query),
                })
            })
            .map_err(error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(error)?;
        Ok(hits)
    }
}

fn snippet(text: &str, query: &str) -> String {
    let at = text
        .to_ascii_lowercase()
        .find(&query.to_ascii_lowercase())
        .unwrap_or(0);
    let start = text[..at]
        .char_indices()
        .rev()
        .nth(34)
        .map_or(0, |(index, _)| index);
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

impl SessionStore {
    pub(crate) async fn search_transcripts(
        &self,
        sessions: Vec<SessionSummary>,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<SessionSearchHit>> {
        Ok(self
            .search_transcript_hits(&sessions, query, limit, cancel)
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
    /// Sessions it scanned that are no longer among them.
    pub(crate) async fn search_transcript_hits(
        &self,
        sessions: &[SessionSummary],
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<TranscriptHit>> {
        let mut slot = tokio::select! {
            slot = self.search.lock() => slot,
            _ = cancel.cancelled() => return Err(AgentError::Cancelled("Session search cancelled".into())),
        };
        if slot.is_none() {
            *slot = Some(SessionSearchIndex::new()?);
        }
        let index = slot.as_mut().expect("search index initialized");
        let visible: HashSet<_> = sessions
            .iter()
            .map(|item| item.session.session_id.as_str())
            .collect();
        let obsolete: Vec<_> = index
            .scanned
            .keys()
            .filter(|id| !visible.contains(id.as_str()))
            .cloned()
            .collect();
        for id in obsolete {
            index
                .db
                .execute("DELETE FROM transcript WHERE session_id = ?1", [&id])
                .map_err(error)?;
            index.scanned.remove(&id);
        }
        let selection = selection(PAGE);
        for item in sessions {
            check(&cancel)?;
            let id = item.session.session_id.clone();
            let through = item.session.sequence;
            let key = main_branch(&id);
            if index
                .scanned
                .get(&id)
                .is_some_and(|item| item.through > through)
            {
                index
                    .db
                    .execute("DELETE FROM transcript WHERE session_id = ?1", [&id])
                    .map_err(error)?;
                index.scanned.remove(&id);
            }
            let scan = index.scanned.entry(id.clone()).or_default();
            while scan.through < through {
                let batch = tokio::select! {
                    result = self.timeline.query(&key, &selection, scan.through + 1, through) => result?,
                    _ = cancel.cancelled() => return Err(AgentError::Cancelled("Session search cancelled".into())),
                };
                let mut next = scan.clone();
                let mut documents = Vec::new();
                for event in &batch.events {
                    check(&cancel)?;
                    next.apply(event, &mut documents);
                }
                next.through = if batch.events.len() < PAGE as usize {
                    through
                } else {
                    batch.events.last().expect("full history page").sequence
                };
                let tx = index.db.transaction().map_err(error)?;
                for document in documents {
                    let text = document
                        .text
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    tx.execute(
                        "INSERT INTO transcript VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            text,
                            id,
                            i64::try_from(document.sequence).map_err(error)?,
                            i64::try_from(document.time).map_err(error)?,
                            document.from_user
                        ],
                    )
                    .map_err(error)?;
                }
                tx.commit().map_err(error)?;
                *scan = next;
            }
        }
        check(&cancel)?;
        index.document_matches(query, limit)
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
