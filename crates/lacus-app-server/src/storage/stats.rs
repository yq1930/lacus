use super::{SessionStore, sqlite::error};
use crate::protocol::{RequestUsage, SessionStats, UsageDay};
use lacus_agent_runtime::{AgentError, Result};
use lacus_agent_types::Usage;
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_util::sync::CancellationToken;

/// The facts of every model request and turn with what their outcome needs:
/// the call names the provider and model, each `model/usage` fact counts
/// tokens and the output end carries the outcome. The inner query reads each
/// JSON field once; the outer computes local dates from its `at` column.
const EVENT_FACTS: &str = "SELECT kind, event_id, at,
        CASE WHEN kind IN ('turn/start', 'turn/end') THEN NULL
             ELSE date(at / 1000, 'unixepoch', 'localtime') END,
        CASE WHEN kind IN ('turn/start', 'turn/end') THEN NULL
             ELSE CAST(strftime('%H', at / 1000, 'unixepoch', 'localtime') AS INTEGER) END,
        id, val, model_id
    FROM (SELECT kind, event_id,
            CASE WHEN json_valid(body) THEN json_extract(body, '$.record.event.create_at') END AS at,
            CASE WHEN json_valid(body) THEN CASE kind WHEN 'turn/start' THEN json_extract(body, '$.record.event.data.turn_id')
                      WHEN 'turn/end' THEN json_extract(body, '$.record.event.data.turn_id')
                      ELSE json_extract(body, '$.record.event.data.request_id') END END AS id,
            CASE WHEN json_valid(body) THEN CASE kind WHEN 'model/call' THEN json_extract(body, '$.record.event.data.request.providerId')
                      WHEN 'model/usage' THEN json_extract(body, '$.record.event.data.usage')
                      WHEN 'step/model-output-end' THEN json_extract(body, '$.record.event.data.status')
                      WHEN 'turn/end' THEN json_extract(body, '$.record.event.data.status') END END AS val,
            CASE WHEN json_valid(body) THEN CASE kind WHEN 'model/call' THEN json_extract(body, '$.record.event.data.request.modelId') END END AS model_id
        FROM timeline_events
        WHERE kind IN ('model/call', 'model/usage', 'step/model-output-end', 'turn/start', 'turn/end')
        LIMIT -1)
    WHERE at IS NOT NULL";

/// Same stats query with an `agent_sessions` anti-orphan filter, used only
/// when the fast index-only orphan probe detects leftover rows from a crashed
/// `drop_session` so normal databases keep the covering `timeline_stats_facts`
/// index scan with zero table lookups.
const EVENT_FACTS_FILTERED: &str = "SELECT kind, event_id, at,
        CASE WHEN kind IN ('turn/start', 'turn/end') THEN NULL
             ELSE date(at / 1000, 'unixepoch', 'localtime') END,
        CASE WHEN kind IN ('turn/start', 'turn/end') THEN NULL
             ELSE CAST(strftime('%H', at / 1000, 'unixepoch', 'localtime') AS INTEGER) END,
        id, val, model_id
    FROM (SELECT kind, event_id,
            CASE WHEN json_valid(body) THEN json_extract(body, '$.record.event.create_at') END AS at,
            CASE WHEN json_valid(body) THEN CASE kind WHEN 'turn/start' THEN json_extract(body, '$.record.event.data.turn_id')
                      WHEN 'turn/end' THEN json_extract(body, '$.record.event.data.turn_id')
                      ELSE json_extract(body, '$.record.event.data.request_id') END END AS id,
            CASE WHEN json_valid(body) THEN CASE kind WHEN 'model/call' THEN json_extract(body, '$.record.event.data.request.providerId')
                      WHEN 'model/usage' THEN json_extract(body, '$.record.event.data.usage')
                      WHEN 'step/model-output-end' THEN json_extract(body, '$.record.event.data.status')
                      WHEN 'turn/end' THEN json_extract(body, '$.record.event.data.status') END END AS val,
            CASE WHEN json_valid(body) THEN CASE kind WHEN 'model/call' THEN json_extract(body, '$.record.event.data.request.modelId') END END AS model_id
        FROM timeline_events
        WHERE kind IN ('model/call', 'model/usage', 'step/model-output-end', 'turn/start', 'turn/end')
          AND EXISTS (SELECT 1 FROM agent_sessions s WHERE s.session_id = timeline_events.session_id)
        LIMIT -1)
    WHERE at IS NOT NULL";

const ORPHAN_EVENTS_PROBE: &str = "SELECT 1 FROM (SELECT DISTINCT session_id FROM timeline_events) t
    WHERE NOT EXISTS (SELECT 1 FROM agent_sessions s WHERE s.session_id = t.session_id)
    LIMIT 1";

struct Fact {
    kind: String,
    event_id: Option<String>,
    at: Option<i64>,
    date: Option<String>,
    hour: Option<u8>,
    id: Option<String>,
    val: Option<String>,
    model_id: Option<String>,
}

/// When a fact was written: Unix milliseconds, local date and local hour.
#[derive(Clone)]
struct Written {
    at: i64,
    date: String,
    hour: u8,
}

struct Call {
    written: Written,
    provider_id: String,
    model_id: String,
}

#[derive(Default)]
struct Request {
    call: Option<Call>,
    first_usage: Option<Written>,
    tokens: u64,
    prompt: u64,
    completion: u64,
    cache_read: u64,
    cache_write: u64,
    cache_write_1h: u64,
    reasoning: u64,
    cache_prompt: u64,
    end: Option<(i64, String)>,
}

fn count(tokens: f64) -> u64 {
    tokens.max(0.).round() as u64
}

impl Request {
    /// A provider that reports no total counts its prompt and completion.
    fn add_usage(&mut self, usage: &Usage) {
        let prompt = count(usage.prompt_tokens);
        let completion = count(usage.completion_tokens);
        let total = count(usage.total_tokens);
        self.tokens = self.tokens.saturating_add(if total > 0 {
            total
        } else {
            prompt.saturating_add(completion)
        });
        self.prompt = self.prompt.saturating_add(prompt);
        self.completion = self.completion.saturating_add(completion);
        self.cache_write = self
            .cache_write
            .saturating_add(usage.cache_write_tokens.map_or(0, count));
        self.cache_write_1h = self
            .cache_write_1h
            .saturating_add(usage.cache_write_1h_tokens.map_or(0, count));
        self.reasoning = self
            .reasoning
            .saturating_add(usage.reasoning_tokens.map_or(0, count));
        if let Some(read) = usage.cache_read_tokens {
            self.cache_read = self.cache_read.saturating_add(count(read));
            self.cache_prompt = self.cache_prompt.saturating_add(prompt);
        }
    }

    /// When the request counts, its provider and its model: those of its
    /// call, or its first usage under no provider when the call is missing.
    fn key(&self) -> Option<(&Written, &str, &str)> {
        match &self.call {
            Some(call) => Some((&call.written, &call.provider_id, &call.model_id)),
            None => self.first_usage.as_ref().map(|written| (written, "", "")),
        }
    }

    fn add_to(&self, bucket: &mut RequestUsage) {
        let end = self.end.as_ref().map(|(at, status)| (*at, status.as_str()));
        bucket.requests = bucket.requests.saturating_add(1);
        match end {
            Some((_, "completed")) => bucket.completed = bucket.completed.saturating_add(1),
            Some((_, "failed")) => bucket.failed = bucket.failed.saturating_add(1),
            _ => {}
        }
        bucket.tokens = bucket.tokens.saturating_add(self.tokens);
        bucket.prompt_tokens = bucket.prompt_tokens.saturating_add(self.prompt);
        bucket.completion_tokens = bucket.completion_tokens.saturating_add(self.completion);
        bucket.cache_read_tokens = bucket.cache_read_tokens.saturating_add(self.cache_read);
        bucket.cache_write_tokens = bucket.cache_write_tokens.saturating_add(self.cache_write);
        bucket.cache_write_1h_tokens = bucket
            .cache_write_1h_tokens
            .saturating_add(self.cache_write_1h);
        bucket.reasoning_tokens = bucket.reasoning_tokens.saturating_add(self.reasoning);
        bucket.cache_prompt_tokens = bucket.cache_prompt_tokens.saturating_add(self.cache_prompt);
        if let (Some(call), Some((end, "completed"))) = (&self.call, end)
            && self.completion > 0
            && end > call.written.at
        {
            bucket.output_tokens = bucket.output_tokens.saturating_add(self.completion);
            bucket.output_ms = bucket
                .output_ms
                .saturating_add((end - call.written.at) as u64);
        }
    }
}

/// Each model request once and the longest completed turn, from one scan of
/// `timeline_events`: a forked Session's copies of its facts keep the
/// request's id and the facts' ids.
fn stats_facts(
    connection: &rusqlite::Connection,
) -> Result<(HashMap<String, Request>, Option<u64>)> {
    let mut requests = HashMap::<String, Request>::new();
    let mut usages = HashSet::new();
    let mut turns = HashMap::<String, (Option<i64>, Option<i64>)>::new();
    let has_orphans = connection
        .query_row(ORPHAN_EVENTS_PROBE, [], |_| Ok(()))
        .is_ok();
    let sql = if has_orphans {
        EVENT_FACTS_FILTERED
    } else {
        EVENT_FACTS
    };
    let mut query = connection.prepare(sql).map_err(error)?;
    let facts = query
        .query_map([], |row| {
            Ok(Fact {
                kind: row.get(0)?,
                event_id: row.get(1)?,
                at: row.get(2)?,
                date: row.get(3)?,
                hour: row.get(4)?,
                id: row.get(5)?,
                val: row.get(6)?,
                model_id: row.get(7)?,
            })
        })
        .map_err(error)?;
    for fact in facts {
        let fact = fact.map_err(error)?;
        let Some(at) = fact.at else {
            continue;
        };
        match fact.kind.as_str() {
            "turn/start" => {
                if let Some(turn_id) = fact.id {
                    let turn = turns.entry(turn_id).or_default();
                    turn.0 = Some(turn.0.map_or(at, |start| start.min(at)));
                }
            }
            "turn/end" => {
                if fact.val.as_deref() == Some("completed")
                    && let Some(turn_id) = fact.id
                {
                    let turn = turns.entry(turn_id).or_default();
                    turn.1 = Some(turn.1.map_or(at, |finish| finish.max(at)));
                }
            }
            "model/call" => {
                let (Some(request_id), Some(date), Some(hour), Some(provider_id)) =
                    (fact.id, fact.date, fact.hour, fact.val)
                else {
                    continue;
                };
                let written = Written { at, date, hour };
                let request = requests.entry(request_id).or_default();
                if request
                    .call
                    .as_ref()
                    .is_none_or(|call| at < call.written.at)
                {
                    request.call = Some(Call {
                        written,
                        provider_id,
                        model_id: fact.model_id.unwrap_or_default(),
                    });
                }
            }
            "model/usage" => {
                let (Some(request_id), Some(date), Some(hour), Some(value)) =
                    (fact.id, fact.date, fact.hour, fact.val)
                else {
                    continue;
                };
                let written = Written { at, date, hour };
                if fact.event_id.is_some_and(|id| !usages.insert(id)) {
                    continue;
                }
                let usage: Usage = serde_json::from_str(&value)
                    .map_err(|e| AgentError::Storage(format!("Invalid model/usage fact: {e}")))?;
                let request = requests.entry(request_id).or_default();
                request.add_usage(&usage);
                if request
                    .first_usage
                    .as_ref()
                    .is_none_or(|first| at < first.at)
                {
                    request.first_usage = Some(written);
                }
            }
            "step/model-output-end" => {
                let (Some(request_id), Some(_), Some(_), Some(status)) =
                    (fact.id, fact.date, fact.hour, fact.val)
                else {
                    continue;
                };
                let request = requests.entry(request_id).or_default();
                if request.end.as_ref().is_none_or(|(end, _)| at > *end) {
                    request.end = Some((at, status));
                }
            }
            _ => {}
        }
    }
    let longest_turn_ms = turns
        .values()
        .filter_map(|(start, finish)| match (start, finish) {
            (Some(start), Some(finish)) if finish > start => Some((finish - start) as u64),
            _ => None,
        })
        .max();
    Ok((requests, longest_turn_ms))
}

fn bucket(written: &Written, hour: Option<u8>, provider_id: &str, model_id: &str) -> RequestUsage {
    RequestUsage {
        date: written.date.clone(),
        hour,
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
        ..Default::default()
    }
}

impl SessionStore {
    /// Model usage by the local day each request counts in; a request with
    /// neither a call nor usage is not one.
    pub(crate) async fn stats(&self, cancel: CancellationToken) -> Result<SessionStats> {
        self.timeline
            .db
            .run_read_cancellable(cancel, |connection| {
                let today: String = connection
                    .query_row("SELECT date('now', 'localtime')", [], |row| row.get(0))
                    .map_err(error)?;
                let (requests, longest_turn_ms) = stats_facts(connection)?;
                let mut days = BTreeMap::<&str, u64>::new();
                let mut daily = BTreeMap::<(&str, &str, &str), RequestUsage>::new();
                let mut hourly = BTreeMap::<(u8, &str, &str), RequestUsage>::new();
                for request in requests.values() {
                    let Some((written, provider_id, model_id)) = request.key() else {
                        continue;
                    };
                    let date = written.date.as_str();
                    let day = days.entry(date).or_default();
                    *day = day.saturating_add(request.tokens);
                    request.add_to(
                        daily
                            .entry((date, provider_id, model_id))
                            .or_insert_with(|| bucket(written, None, provider_id, model_id)),
                    );
                    if date == today {
                        request.add_to(
                            hourly
                                .entry((written.hour, provider_id, model_id))
                                .or_insert_with(|| {
                                    bucket(written, Some(written.hour), provider_id, model_id)
                                }),
                        );
                    }
                }
                Ok(SessionStats {
                    days: days
                        .into_iter()
                        .filter(|(_, tokens)| *tokens > 0)
                        .map(|(date, tokens)| UsageDay {
                            date: date.to_owned(),
                            tokens,
                        })
                        .collect(),
                    requests: daily.into_values().collect(),
                    hours: hourly.into_values().collect(),
                    today,
                    longest_turn_ms,
                    models: Vec::new(),
                })
            })
            .await
    }
}
