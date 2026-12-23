//! Automatic input a branch capability appends to its own branch. The
//! producer guarantees the input is valid; whether it starts a turn is
//! Loop's decision at dispatch.
use lacus_agent_runtime::{
    Result, Timeline, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope,
};
use lacus_agent_types::{AgentEvent, EventDraft, EventKind, InputBlock, InputMessageData};
use std::{num::NonZeroU64, sync::Arc};

/// Appends `data` with `tags` to the capability's own Timeline, at load or
/// from its tasks afterwards.
pub(crate) fn append_own(
    timeline: &Timeline,
    data: InputMessageData,
    tags: Vec<String>,
) -> Result<Arc<AgentEvent>> {
    let mut draft = EventDraft::from(EventKind::InputMessage(data));
    if !tags.is_empty() {
        draft.tags = Some(tags);
    }
    timeline.append(draft)
}

/// The text of the latest committed keyed raw input block under `key` on
/// this branch, read backwards in bounded pages.
pub(crate) async fn latest_keyed_raw(timeline: &Timeline, key: &str) -> Result<Option<String>> {
    const PAGE: u64 = 16;
    if timeline.restored_sequence() == 0 && timeline.sequence() <= 2 {
        return Ok(None);
    }
    let mut before = None;
    loop {
        let query = TimelineQuery {
            omit_request_bodies: false,
            scope: TimelineQueryScope::Branch,
            include_publishing: false,
            from_event: None,
            from_sequence: before,
            order_by: TimelineQueryOrderBy::Sequence,
            direction: TimelineQueryDirection::Descending,
            kinds: vec!["input/message".into()],
            flags: Vec::new(),
            event_id: None,
            predicate: None,
            limit: NonZeroU64::new(PAGE).expect("a page is nonzero"),
            offset: 0,
        };
        let page = timeline.query(query).await?;
        for event in &page.events {
            let EventKind::InputMessage(data) = &event.kind else {
                continue;
            };
            for block in data.blocks.iter().rev() {
                if let InputBlock::Raw {
                    text,
                    key: Some(found),
                    retire,
                } = block
                    && found == key
                {
                    return Ok((!*retire).then(|| text.clone()));
                }
            }
        }
        let Some(last) = page.events.last() else {
            return Ok(None);
        };
        if (page.events.len() as u64) < PAGE || last.sequence <= 1 {
            return Ok(None);
        }
        before = Some(last.sequence - 1);
    }
}
