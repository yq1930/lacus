//! Window facts of a profile that compacts, from the model's declared limits
//! with a local token estimate (ContextCompaction §5.1).
use crate::host::*;
use lacus_agent_types::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio_util::sync::CancellationToken;

/// The trigger leaves `RESERVE_RATIO` of the window: the next request's
/// output allowance plus headroom for its estimation error, `HEADROOM_TOKENS`
/// and at most half the reserve.
const RESERVE_RATIO: f64 = 0.169;
const HEADROOM_TOKENS: f64 = 16_000.;
/// The reserve never cuts the output allowance below this; a window too small
/// for it reserves more.
const OUTPUT_FLOOR_TOKENS: f64 = 8_192.;
/// Serialized ASCII bytes per estimated token.
const BYTES_PER_TOKEN: f64 = 4.;
/// Serialized non-ASCII UTF-8 bytes per estimated token (~1.5-1.7 tokens per
/// CJK char on modern tokenizers, keeping CJK compaction budgets safe).
const NON_ASCII_BYTES_PER_TOKEN: f64 = 1.8;
/// Estimated tokens of one image part.
const IMAGE_TOKENS: f64 = 1_600.;
/// Bounded caches of serialized byte counts keyed by allocation address; each
/// entry holds only a weak reference, so a live address cannot be reused while
/// the entry lives and dead entries are dropped on demand.
const TOOL_SCHEMA_CACHE_LIMIT: usize = 32;
const SYSTEM_PROMPT_CACHE_LIMIT: usize = 32;
const MESSAGE_CACHE_LIMIT: usize = 2048;

struct CacheEntry<T, V> {
    weak: Weak<T>,
    value: V,
    generation: u64,
}

struct WeakCache<T, V> {
    entries: HashMap<usize, CacheEntry<T, V>>,
    generation: u64,
    limit: usize,
}

impl<T, V: Clone> WeakCache<T, V> {
    fn new(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            generation: 0,
            limit,
        }
    }

    fn get(&mut self, arc: &Arc<T>) -> Option<V> {
        let key = Arc::as_ptr(arc) as usize;
        let next = self.generation.wrapping_add(1);
        let value = {
            let entry = self.entries.get_mut(&key)?;
            if entry.weak.strong_count() == 0 || entry.weak.as_ptr() != Arc::as_ptr(arc) {
                return None;
            }
            entry.generation = next;
            entry.value.clone()
        };
        self.generation = next;
        Some(value)
    }

    fn insert(&mut self, arc: &Arc<T>, value: V) {
        let key = Arc::as_ptr(arc) as usize;
        if self.entries.len() >= self.limit {
            self.entries
                .retain(|_, entry| entry.weak.strong_count() > 0);
        }
        while self.entries.len() >= self.limit {
            let Some((&oldest, _)) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.generation)
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.generation = self.generation.wrapping_add(1);
        self.entries.insert(
            key,
            CacheEntry {
                weak: Arc::downgrade(arc),
                value,
                generation: self.generation,
            },
        );
    }
}

type ToolSchemaCache = WeakCache<Vec<ToolDefinition>, (usize, usize)>;
type SystemPromptCache = WeakCache<SystemPrompt, (usize, usize)>;
/// Serialized bytes of one message: text ASCII/non-ASCII, image count, and
/// thinking ASCII/non-ASCII tracked apart so completed turns can omit it.
type MessageBytes = (usize, usize, f64, usize, usize);
type MessageCache = WeakCache<Message, MessageBytes>;

/// Resolves window facts from the request alone; no service is needed.
pub struct ProductContextModel;
impl ResolveContextModel for ProductContextModel {
    fn resolve(
        &self,
        request: Arc<ModelRequest>,
        _: CancellationToken,
    ) -> HostFuture<'_, Arc<dyn ContextModel>> {
        Box::pin(async move {
            let snapshot = request.capability_snapshot.as_ref().ok_or_else(|| {
                HostError::classified(
                    HostErrorKind::InvalidRequest,
                    "Model capabilities are not adopted; select the model again",
                )
            })?;
            snapshot
                .validate_for(&request.provider_id, &request.model_id)
                .map_err(|message| HostError::classified(HostErrorKind::InvalidRequest, message))?;
            Ok(window_facts(
                snapshot.capabilities.context_window,
                snapshot.capabilities.max_output_tokens,
                &request,
            ))
        })
    }
}

/// Window facts for a model whose limits are declared: `context_window` and
/// its `max_output_tokens` limit, which the request's own `maxTokens` never
/// exceeds. The output allowance is what fits the reserve beside its headroom.
pub fn window_facts(
    context_window: u64,
    max_output_tokens: u64,
    request: &ModelRequest,
) -> Arc<dyn ContextModel> {
    let window = context_window as f64;
    let limit = max_output_tokens as f64;
    let requested = request
        .config
        .as_ref()
        .and_then(|config| config.max_tokens)
        .map_or(limit, |max| max.min(limit));
    let reserve = (RESERVE_RATIO * window).round();
    let headroom = HEADROOM_TOKENS.min((reserve / 2.).floor());
    let output_tokens = requested.min((reserve - headroom).max(OUTPUT_FLOOR_TOKENS));
    Arc::new(WindowFacts {
        context_window: window,
        output_tokens,
        reserve: reserve.max(output_tokens + headroom),
        auto_compact_window: request
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.startup.as_ref())
            .and_then(|startup| startup.auto_compact_window),
    })
}

struct WindowFacts {
    context_window: f64,
    output_tokens: f64,
    reserve: f64,
    auto_compact_window: Option<u64>,
}
impl ContextModel for WindowFacts {
    fn context_window(&self) -> f64 {
        self.context_window
    }
    fn output_tokens(&self) -> f64 {
        self.output_tokens
    }
    fn threshold_tokens(&self) -> f64 {
        let threshold = (self.context_window - self.reserve).max(0.);
        self.auto_compact_window.map_or(threshold, |window| {
            threshold.min((window as f64 - self.output_tokens).max(0.))
        })
    }
    fn auto_compact_window(&self) -> Option<u64> {
        self.auto_compact_window
    }
    fn count_tokens(&self, request: &ModelRequest) -> f64 {
        let mut tally = Tally::default();
        if let Some(system) = request.system.as_ref() {
            let (ascii, non_ascii) = cached_system_prompt_bytes(system);
            tally.ascii += ascii;
            tally.non_ascii += non_ascii;
        }
        match &request.tools {
            Some(tools) => {
                let (ascii, non_ascii) = cached_tool_schema_bytes(tools);
                tally.ascii += ascii;
                tally.non_ascii += non_ascii;
            }
            None => tally.add(&request.tools),
        }
        let mut images = 0.;
        let last_user = request
            .messages
            .iter()
            .rposition(|message| message.role == Role::User && !is_runtime_injected_message(message));
        for (index, message) in request.messages.iter().enumerate() {
            let (ascii, non_ascii, msg_images, thinking_ascii, thinking_non_ascii) =
                cached_message_bytes(message);
            tally.ascii += ascii;
            tally.non_ascii += non_ascii;
            images += msg_images;
            if last_user.is_none_or(|last| index >= last) {
                tally.ascii += thinking_ascii;
                tally.non_ascii += thinking_non_ascii;
            }
        }
        tally.ascii as f64 / BYTES_PER_TOKEN
            + tally.non_ascii as f64 / NON_ASCII_BYTES_PER_TOKEN
            + images * IMAGE_TOKENS
    }
}

/// True when `text` is a closed `<lacus-*>...</lacus-*>` runtime control block.
pub fn is_runtime_tag(text: &str) -> bool {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("<lacus-") else {
        return false;
    };
    let tag_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        .count();
    if tag_len == 0 {
        return false;
    }
    let after = rest.as_bytes().get(tag_len).copied();
    if !matches!(after, Some(b' ' | b'>' | b'\n' | b'\t')) {
        return false;
    }
    let tag = &rest[..tag_len];
    trimmed.ends_with(&format!("</lacus-{tag}>"))
}

/// True when `message` consists solely of runtime-injected `<lacus-*>` blocks
/// rather than a real user turn (aligned with `aimux::request`).
pub fn is_runtime_injected_message(message: &Message) -> bool {
    match &message.content {
        MessageContent::Text(text) => is_runtime_tag(text),
        MessageContent::Parts(parts) => {
            !parts.is_empty()
                && parts.iter().all(|part| match part {
                    MessagePart::Text { text, .. } => is_runtime_tag(text),
                    _ => false,
                })
        }
    }
}

#[derive(Default)]
struct Tally {
    ascii: usize,
    non_ascii: usize,
}

impl Tally {
    fn add_str(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let non_ascii = bytes.iter().filter(|byte| !byte.is_ascii()).count();
        self.ascii += bytes.len() - non_ascii;
        self.non_ascii += non_ascii;
    }
    fn add(&mut self, value: &impl serde::Serialize) {
        let before = (self.ascii, self.non_ascii);
        if serde_json::to_writer(TallyWriter { tally: self }, value).is_err() {
            self.ascii = before.0;
            self.non_ascii = before.1;
        }
    }
}

fn cached_system_prompt_bytes(system: &Arc<SystemPrompt>) -> (usize, usize) {
    static CACHE: OnceLock<Mutex<SystemPromptCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(WeakCache::new(SYSTEM_PROMPT_CACHE_LIMIT)));
    if let Some(bytes) = cache.lock().unwrap().get(system) {
        return bytes;
    }
    let mut tally = Tally::default();
    match system.as_ref() {
        SystemPrompt::Text(text) => tally.add_str(text),
        SystemPrompt::Parts(parts) => {
            for part in parts {
                let SystemPromptPart::Text { text, .. } = part;
                tally.add_str(text);
            }
        }
    }
    let bytes = (tally.ascii, tally.non_ascii);
    let mut entries = cache.lock().unwrap();
    if let Some(cached) = entries.get(system) {
        return cached;
    }
    entries.insert(system, bytes);
    bytes
}

fn cached_message_bytes(message: &Arc<Message>) -> MessageBytes {
    static CACHE: OnceLock<Mutex<MessageCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(WeakCache::new(MESSAGE_CACHE_LIMIT)));
    if let Some(counted) = cache.lock().unwrap().get(message) {
        return counted;
    }
    let mut tally = Tally::default();
    let mut thinking = Tally::default();
    let mut images = 0.;
    match &message.content {
        MessageContent::Text(text) => tally.add_str(text),
        MessageContent::Parts(parts) => {
            for part in parts {
                match part {
                    MessagePart::Text { text, .. } => tally.add_str(text),
                    MessagePart::Thinking {
                        thinking: value, ..
                    } => thinking.add_str(value),
                    MessagePart::ToolUse {
                        id, name, input, ..
                    } => {
                        tally.add_str(id);
                        tally.add_str(name);
                        tally.add(input);
                    }
                    MessagePart::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => {
                        tally.add_str(tool_use_id);
                        match content {
                            ToolContent::Text(text) => tally.add_str(text),
                            ToolContent::Blocks(blocks) => {
                                for block in blocks {
                                    match block {
                                        ContentBlock::Image { .. } => images += 1.,
                                        ContentBlock::Text { text } => tally.add_str(text),
                                    }
                                }
                            }
                        }
                    }
                    MessagePart::Image { .. } => images += 1.,
                }
            }
        }
    }
    let counted = (
        tally.ascii,
        tally.non_ascii,
        images,
        thinking.ascii,
        thinking.non_ascii,
    );
    let mut entries = cache.lock().unwrap();
    if let Some(cached) = entries.get(message) {
        return cached;
    }
    entries.insert(message, counted);
    counted
}

fn cached_tool_schema_bytes(tools: &Arc<Vec<ToolDefinition>>) -> (usize, usize) {
    static CACHE: OnceLock<Mutex<ToolSchemaCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(WeakCache::new(TOOL_SCHEMA_CACHE_LIMIT)));
    if let Some(bytes) = cache.lock().unwrap().get(tools) {
        return bytes;
    }
    let mut tally = Tally::default();
    tally.add(tools.as_ref());
    let bytes = (tally.ascii, tally.non_ascii);
    let mut entries = cache.lock().unwrap();
    if let Some(cached) = entries.get(tools) {
        return cached;
    }
    entries.insert(tools, bytes);
    bytes
}

struct TallyWriter<'a> {
    tally: &'a mut Tally,
}

impl std::io::Write for TallyWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let non_ascii = bytes.iter().filter(|byte| !byte.is_ascii()).count();
        self.tally.ascii += bytes.len() - non_ascii;
        self.tally.non_ascii += non_ascii;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
