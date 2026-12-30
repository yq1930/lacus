mod names;
mod native;
mod reasoning;

#[cfg(test)]
mod tests;

pub(crate) use names::ToolNames;

use crate::config::ProviderKind;
use aimux_core::{
    language_model_message::{
        AssistantPart, FilePart, LanguageModelMessage, ReasoningPart, TextPart, ToolCallPart,
        ToolPart, ToolResultContent, ToolResultOutput, ToolResultPart, UserPart,
    },
    options::{CallOptions, LanguageModelV4ToolChoice},
    shared::{FileBytes, FileData, SharedProviderOptions, provider_namespace},
    tool::{FunctionTool, Tool},
};
use lacus_agent_capabilities::host::HostError;
use lacus_agent_types::{
    ContentBlock, ContentMetadata, ImageSource, ImageSourceType, Message, MessageContent,
    MessagePart, ModelRequest, Role, SystemPrompt, SystemPromptPart, ToolContent, ToolDefinition,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
};

pub(crate) struct PreparedRequest {
    pub options: CallOptions,
    pub tool_names: ToolNames,
    pub recording: Option<crate::recording::Capture>,
    pub reasoning_disabled: bool,
}

/// The tool result's text where an image moved to the following user message.
const TOOL_IMAGE_MARKER: &str = "[Image: sent in the following user message as tool output.]";
/// Names the tool call an image came from, before that image.
const TOOL_IMAGE_LABEL: &str = "Tool output from tool call";

/// Anthropic's limit on cache breakpoints in one request.
const ANTHROPIC_CACHE_BREAKPOINTS: usize = 4;

/// Bedrock's limit on cache points in one request: system, toolConfig and
/// up to two trailing message blocks.
const BEDROCK_CACHE_BREAKPOINTS: usize = 4;

/// Records how many conversation messages precede a request's one-time tail
/// instructions, so cache breakpoints stay on the cached prefix.
const CACHE_PREFIX_MESSAGES_EXTENSION: &str = "cachePrefixMessages";

/// Metadata extension selecting the prompt cache retention policy.
const PROMPT_CACHE_RETENTION_EXTENSION: &str = "promptCacheRetention";

/// The breakpoint this port marks on the System and the conversation tail: the
/// API's five-minute lifetime, or one hour when extended retention is enabled.
fn cache_breakpoint(extended: bool) -> SharedProviderOptions {
    let cache_control = if extended {
        json!({"type": "ephemeral", "ttl": "1h"})
    } else {
        json!({"type": "ephemeral"})
    };
    provider_namespace("anthropic", json!({"cacheControl": cache_control}))
        .expect("a cache breakpoint is an object")
}

/// Bedrock's cache point, read from `amazonBedrock.cachePoint` by the provider.
fn bedrock_cache_point() -> SharedProviderOptions {
    provider_namespace("amazonBedrock", json!({"cachePoint": {"type": "default"}}))
        .expect("a Bedrock cache point is an object")
}

fn is_cacheable_message(message: &LanguageModelMessage) -> bool {
    matches!(
        message,
        LanguageModelMessage::User { .. } | LanguageModelMessage::Tool { .. }
    )
}

/// Logical turn blocks: consecutive `User | Tool` messages fold into one
/// block, and each block is represented by its last message's index.
fn logical_blocks(prompt: &[LanguageModelMessage]) -> Vec<usize> {
    let mut blocks = Vec::new();
    let mut current = None;
    for (index, message) in prompt.iter().enumerate() {
        if is_cacheable_message(message) {
            current = Some(index);
        } else if let Some(tail) = current.take() {
            blocks.push(tail);
        }
    }
    if let Some(tail) = current {
        blocks.push(tail);
    }
    blocks
}

fn mark_message_cache_breakpoint(message: &mut LanguageModelMessage, point: SharedProviderOptions) {
    if let LanguageModelMessage::User {
        provider_options, ..
    }
    | LanguageModelMessage::Tool {
        provider_options, ..
    } = message
    {
        *provider_options = Some(point);
    }
}

fn stable_prompt_cache_key(session_id: &str) -> String {
    if session_id.len() <= 58 && session_id.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return format!("lacus:{session_id}");
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(session_id.as_bytes());
    let mut hash = String::with_capacity(32);
    for byte in &digest[..16] {
        hash.push(HEX[(byte >> 4) as usize] as char);
        hash.push(HEX[(byte & 0x0f) as usize] as char);
    }
    format!("lacus:{hash}")
}

fn canonicalize_json(mut value: Value) -> Value {
    canonicalize_json_in_place(&mut value);
    value
}

fn canonicalize_json_in_place(value: &mut Value) {
    match value {
        Value::Object(object) => {
            let mut ordered = true;
            let mut previous: Option<&str> = None;
            for key in object.keys() {
                if previous.is_some_and(|previous| previous >= key.as_str()) {
                    ordered = false;
                    break;
                }
                previous = Some(key.as_str());
            }
            if ordered {
                for value in object.values_mut() {
                    canonicalize_json_in_place(value);
                }
            } else {
                let mut entries: Vec<(String, Value)> =
                    std::mem::take(object).into_iter().collect();
                entries.sort_by(|left, right| left.0.cmp(&right.0));
                for (key, mut value) in entries {
                    canonicalize_json_in_place(&mut value);
                    object.insert(key, value);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                canonicalize_json_in_place(item);
            }
        }
        _ => {}
    }
}

/// Bounded cache of canonicalized tool schemas keyed by the request's tool-list
/// address; entries hold only a weak reference, so a live address cannot be
/// reused while an entry lives and dead entries are reclaimed on demand.
const TOOL_SCHEMA_CACHE_LIMIT: usize = 32;
type CanonicalToolSchemas = Vec<Result<Value, String>>;
type CachedToolSchemas = Arc<CanonicalToolSchemas>;
struct CacheEntry {
    weak: Weak<Vec<ToolDefinition>>,
    value: CachedToolSchemas,
    generation: u64,
}
struct ToolSchemaCache {
    entries: HashMap<usize, CacheEntry>,
    generation: u64,
}
impl ToolSchemaCache {
    fn get(&mut self, tools: &Arc<Vec<ToolDefinition>>) -> Option<CachedToolSchemas> {
        let key = Arc::as_ptr(tools) as usize;
        let next = self.generation.wrapping_add(1);
        let value = {
            let entry = self.entries.get_mut(&key)?;
            if entry.weak.strong_count() == 0 || entry.weak.as_ptr() != Arc::as_ptr(tools) {
                return None;
            }
            entry.generation = next;
            entry.value.clone()
        };
        self.generation = next;
        Some(value)
    }
    fn insert(&mut self, tools: &Arc<Vec<ToolDefinition>>, value: CachedToolSchemas) {
        let key = Arc::as_ptr(tools) as usize;
        if self.entries.len() >= TOOL_SCHEMA_CACHE_LIMIT {
            self.entries
                .retain(|_, entry| entry.weak.strong_count() > 0);
        }
        while self.entries.len() >= TOOL_SCHEMA_CACHE_LIMIT {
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
                weak: Arc::downgrade(tools),
                value,
                generation: self.generation,
            },
        );
    }
}

fn cached_tool_schemas(tools: &Arc<Vec<ToolDefinition>>) -> CachedToolSchemas {
    static CACHE: OnceLock<Mutex<ToolSchemaCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        Mutex::new(ToolSchemaCache {
            entries: HashMap::new(),
            generation: 0,
        })
    });
    if let Some(schemas) = cache.lock().unwrap().get(tools) {
        return schemas;
    }
    let schemas: CanonicalToolSchemas = tools
        .iter()
        .map(|tool| {
            serde_json::to_value(&tool.input_schema)
                .map(canonicalize_json)
                .map_err(|error| error.to_string())
        })
        .collect();
    let schemas = Arc::new(schemas);
    let mut entries = cache.lock().unwrap();
    if let Some(cached) = entries.get(tools) {
        return cached;
    }
    entries.insert(tools, schemas.clone());
    schemas
}

/// Bounded cache of canonicalized `ToolUse` inputs keyed by the message's
/// address; entries hold only a weak reference, so dead entries are reclaimed
/// on demand and a live address cannot be reused while an entry lives.
const TOOL_INPUT_CACHE_LIMIT: usize = 512;
/// Total estimated JSON bytes the cache keeps across its entries.
const TOOL_INPUT_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// One message's estimated JSON bytes above which it is not cached.
const TOOL_INPUT_SINGLE_MAX_BYTES: usize = 32 * 1024;
/// How many insertions pass between sweeps of dead entries.
const TOOL_INPUT_CACHE_SWEEP_EVERY: usize = 64;

fn estimated_json_bytes(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(value) => {
            if *value {
                4
            } else {
                5
            }
        }
        Value::Number(number) => number.to_string().len(),
        Value::String(text) => text.len().saturating_add(4),
        Value::Array(items) => items
            .iter()
            .fold(2usize, |total, item| {
                total
                    .saturating_add(1)
                    .saturating_add(estimated_json_bytes(item))
            })
            .saturating_sub(1),
        Value::Object(object) => object
            .iter()
            .fold(2usize, |total, (key, value)| {
                total
                    .saturating_add(1)
                    .saturating_add(key.len())
                    .saturating_add(3)
                    .saturating_add(estimated_json_bytes(value))
            })
            .saturating_sub(1),
    }
}

fn estimated_input_bytes(inputs: &[Value]) -> usize {
    inputs.iter().fold(2usize, |total, input| {
        total
            .saturating_add(1)
            .saturating_add(estimated_json_bytes(input))
    })
}

struct ToolInputCacheEntry {
    weak: Weak<Message>,
    value: Arc<Vec<Value>>,
    generation: u64,
    bytes: usize,
}
struct ToolInputCache {
    entries: HashMap<usize, ToolInputCacheEntry>,
    generation: u64,
    total_bytes: usize,
    insertions: usize,
}
impl ToolInputCache {
    fn remove(&mut self, key: usize) -> Option<ToolInputCacheEntry> {
        let entry = self.entries.remove(&key)?;
        self.total_bytes = self.total_bytes.saturating_sub(entry.bytes);
        Some(entry)
    }

    fn sweep(&mut self) {
        self.entries
            .retain(|_, entry| entry.weak.strong_count() > 0);
        self.total_bytes = self.entries.values().map(|entry| entry.bytes).sum();
    }

    fn get(&mut self, message: &Arc<Message>) -> Option<Arc<Vec<Value>>> {
        let key = Arc::as_ptr(message) as usize;
        let next = self.generation.wrapping_add(1);
        let dead = self.entries.get(&key)?.weak.strong_count() == 0;
        if dead {
            self.remove(key);
            return None;
        }
        let value = {
            let entry = self.entries.get_mut(&key)?;
            if entry.weak.as_ptr() != Arc::as_ptr(message) {
                return None;
            }
            entry.generation = next;
            entry.value.clone()
        };
        self.generation = next;
        Some(value)
    }
    fn insert(&mut self, message: &Arc<Message>, value: Arc<Vec<Value>>, bytes: usize) {
        let key = Arc::as_ptr(message) as usize;
        if let Some(previous) = self.remove(key) {
            let _ = previous;
        }
        self.insertions = self.insertions.wrapping_add(1);
        let reaches_limit = self.insertions.is_multiple_of(TOOL_INPUT_CACHE_SWEEP_EVERY)
            || self.entries.len() >= TOOL_INPUT_CACHE_LIMIT
            || self.total_bytes.saturating_add(bytes) >= TOOL_INPUT_CACHE_MAX_BYTES;
        if reaches_limit {
            self.sweep();
        }
        while self.entries.len() >= TOOL_INPUT_CACHE_LIMIT
            || self.total_bytes.saturating_add(bytes) > TOOL_INPUT_CACHE_MAX_BYTES
        {
            let Some((&oldest, _)) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.generation)
            else {
                break;
            };
            self.remove(oldest);
        }
        self.generation = self.generation.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(
            key,
            ToolInputCacheEntry {
                weak: Arc::downgrade(message),
                value,
                generation: self.generation,
                bytes,
            },
        );
    }
}

fn cached_tool_inputs(message: &Arc<Message>) -> Arc<Vec<Value>> {
    static CACHE: OnceLock<Mutex<ToolInputCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        Mutex::new(ToolInputCache {
            entries: HashMap::new(),
            generation: 0,
            total_bytes: 0,
            insertions: 0,
        })
    });
    if let Some(inputs) = cache.lock().unwrap().get(message) {
        return inputs;
    }
    let inputs: Vec<Value> = match &message.content {
        MessageContent::Text(_) => Vec::new(),
        MessageContent::Parts(parts) => parts
            .iter()
            .filter_map(|part| match part {
                MessagePart::ToolUse { input, .. } => {
                    Some(canonicalize_json(Value::Object(input.clone())))
                }
                _ => None,
            })
            .collect(),
    };
    let inputs = Arc::new(inputs);
    let bytes = estimated_input_bytes(&inputs);
    let mut entries = cache.lock().unwrap();
    if let Some(cached) = entries.get(message) {
        return cached;
    }
    if bytes <= TOOL_INPUT_SINGLE_MAX_BYTES {
        entries.insert(message, inputs.clone(), bytes);
    }
    inputs
}

pub(crate) fn convert(
    request: &ModelRequest,
    kind: &ProviderKind,
    preset: Option<&str>,
) -> Result<PreparedRequest, HostError> {
    let mut tool_names = ToolNames::default();
    let mut prompt = Vec::new();
    let mut cache_breakpoints = 0;
    let mut system_has_implicit_breakpoint = false;
    let mut system_has_explicit_5m_breakpoint = false;
    let extended_cache_retention = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get(PROMPT_CACHE_RETENTION_EXTENSION))
        .and_then(Value::as_str)
        == Some("extended");
    match request.system.as_deref() {
        Some(SystemPrompt::Text(text)) => {
            let provider_options = if text.is_empty() {
                None
            } else {
                match kind {
                    ProviderKind::Anthropic => {
                        system_has_implicit_breakpoint = true;
                        Some(cache_breakpoint(extended_cache_retention))
                    }
                    ProviderKind::Bedrock => Some(bedrock_cache_point()),
                    _ => None,
                }
            };
            cache_breakpoints = usize::from(provider_options.is_some());
            prompt.push(LanguageModelMessage::System {
                content: text.clone(),
                provider_options,
            });
        }
        Some(SystemPrompt::Parts(parts)) => {
            let explicit = parts
                .iter()
                .filter(|part| {
                    matches!(
                        part,
                        SystemPromptPart::Text {
                            text,
                            cache_control: Some(_),
                        } if !text.is_empty()
                    )
                })
                .count();
            let last_nonempty = parts.iter().rposition(|part| {
                let SystemPromptPart::Text { text, .. } = part;
                !text.is_empty()
            });
            let implicit = matches!(kind, ProviderKind::Anthropic | ProviderKind::Bedrock)
                && explicit == 0
                && last_nonempty.is_some();
            if explicit > 0 && *kind == ProviderKind::Anthropic {
                system_has_explicit_5m_breakpoint = true;
            }
            if implicit && *kind == ProviderKind::Anthropic {
                system_has_implicit_breakpoint = true;
            }
            cache_breakpoints = explicit + usize::from(implicit);
            for (
                index,
                SystemPromptPart::Text {
                    text,
                    cache_control,
                },
            ) in parts.iter().enumerate()
            {
                if cache_control.is_some() && *kind != ProviderKind::Anthropic {
                    return Err(error(
                        request,
                        &format!("system[{index}].cache_control"),
                        "cache control is only supported by Anthropic",
                    ));
                }
                let provider_options = if text.is_empty() {
                    None
                } else if let Some(control) = cache_control {
                    Some(
                        provider_namespace("anthropic", json!({"cacheControl": control}))
                            .expect("a cache control value is an object"),
                    )
                } else if implicit && Some(index) == last_nonempty {
                    match kind {
                        ProviderKind::Anthropic => Some(cache_breakpoint(extended_cache_retention)),
                        ProviderKind::Bedrock => Some(bedrock_cache_point()),
                        _ => None,
                    }
                } else {
                    None
                };
                prompt.push(LanguageModelMessage::System {
                    content: text.clone(),
                    provider_options,
                });
            }
        }
        None => {}
    }
    let mut tools = request
        .tools
        .as_ref()
        .filter(|tools| !tools.is_empty())
        .map(|tools| {
            let schemas = cached_tool_schemas(tools);
            tools
                .iter()
                .enumerate()
                .map(|(index, tool)| {
                    let name = tool_names.register(&tool.name).map_err(|reason| {
                        error(request, &format!("tools[{index}].name"), &reason)
                    })?;
                    let schema = schemas[index].clone().map_err(|reason| {
                        error(request, &format!("tools[{index}].inputSchema"), &reason)
                    })?;
                    Ok(Tool::Function(
                        FunctionTool::new(name, schema).with_description(&tool.description),
                    ))
                })
                .collect::<Result<Vec<_>, HostError>>()
        })
        .transpose()?;
    if let Some(tools) = tools.as_mut()
        && let Some(Tool::Function(tool)) = tools.last_mut()
    {
        match kind {
            // In extended (1h) mode, when `system` already carries an implicit
            // 1h breakpoint it covers the preceding `tools` prefix automatically
            // (`tools -> system -> messages`). Reclaiming this slot lets the
            // conversation keep `[turn_anchor(1h), penultimate(5m), tail(5m)]`,
            // preventing >20-block parallel tool bursts from missing cache.
            ProviderKind::Anthropic
                if cache_breakpoints < ANTHROPIC_CACHE_BREAKPOINTS
                    && !(extended_cache_retention && system_has_implicit_breakpoint) =>
            {
                tool.provider_options = Some(cache_breakpoint(extended_cache_retention));
                cache_breakpoints += 1;
            }
            ProviderKind::Bedrock if cache_breakpoints < BEDROCK_CACHE_BREAKPOINTS => {
                tool.provider_options = Some(bedrock_cache_point());
                cache_breakpoints += 1;
            }
            _ => {}
        }
    }

    let mut calls = HashMap::new();
    // Images a tool message cannot carry, in tool-call order; they become one
    // user message once the step's tool messages end.
    let mut following = Vec::new();
    let cache_prefix_messages = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get(CACHE_PREFIX_MESSAGES_EXTENSION))
        .and_then(Value::as_u64)
        .map(|prefix| prefix as usize)
        .filter(|&prefix| prefix <= request.messages.len());
    let mut cache_prefix_end = None;
    let mut last_real_user_prompt_idx = None;
    for (index, source) in request.messages.iter().enumerate() {
        if cache_prefix_messages == Some(index) && cache_prefix_end.is_none() {
            if !following.is_empty() {
                prompt.push(LanguageModelMessage::User {
                    content: std::mem::take(&mut following),
                    provider_options: None,
                });
            }
            cache_prefix_end = Some(prompt.len());
        }
        if source.role != Role::ToolResult && !following.is_empty() {
            prompt.push(LanguageModelMessage::User {
                content: std::mem::take(&mut following),
                provider_options: None,
            });
        }
        let path = format!("messages[{index}].content");
        let message = match source.role {
            Role::User => user_message(request, kind, &path, &source.content)?,
            Role::Assistant => {
                assistant_message(request, kind, &path, source, &mut tool_names, &mut calls)?
            }
            Role::ToolResult => tool_message(
                request,
                kind,
                &path,
                &source.content,
                &calls,
                &mut following,
            )?,
        };
        if source.role == Role::User
            && !is_runtime_injected_message(source)
            && cache_prefix_messages.is_none_or(|prefix| index < prefix)
        {
            last_real_user_prompt_idx = Some(prompt.len());
        }
        if !matches!(
            &message,
            LanguageModelMessage::Assistant { content, .. } if content.is_empty()
        ) {
            prompt.push(message);
        }
    }
    if !following.is_empty() {
        prompt.push(LanguageModelMessage::User {
            content: following,
            provider_options: None,
        });
    }
    if cache_prefix_messages == Some(request.messages.len()) && cache_prefix_end.is_none() {
        cache_prefix_end = Some(prompt.len());
    }

    let mut options = CallOptions {
        tool_choice: Some(if tools.is_some() {
            LanguageModelV4ToolChoice::Auto
        } else {
            LanguageModelV4ToolChoice::None
        }),
        tools,
        strict_stream: Some(true),
        ..CallOptions::new(prompt)
    };
    if let Some(config) = &request.config {
        options.temperature = config.temperature;
        options.top_p = config.top_p;
        options.top_k = config.top_k;
        options.stop_sequences = config.stop_sequences.clone();
        // The xAI Chat protocol is the generic compatible one, whose own
        // token-limit key is `max_tokens`. The API documents
        // `max_completion_tokens`, written through the provider namespace
        // after `reasoning::apply` below, next to `top_k`.
        if *kind != ProviderKind::Xai {
            options.max_output_tokens = config
                .max_tokens
                .map(|value| {
                    if !value.is_finite()
                        || value.fract() != 0.0
                        || !(1.0..=f64::from(u32::MAX)).contains(&value)
                    {
                        Err(error(
                            request,
                            "config.maxTokens",
                            "must be an integer in 1..=4294967295 for aimux",
                        ))
                    } else {
                        Ok(value as u32)
                    }
                })
                .transpose()?;
        } else if let Some(value) = config.max_tokens
            && (!value.is_finite()
                || value.fract() != 0.0
                || !(1.0..=f64::from(u32::MAX)).contains(&value))
        {
            return Err(error(
                request,
                "config.maxTokens",
                "must be an integer in 1..=4294967295 for aimux",
            ));
        }
    }
    reasoning::apply(
        request,
        request.config.as_ref().unwrap_or(&Default::default()),
        kind,
        preset,
        &mut options,
    )?;
    let explicit_prompt_cache_key = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get("promptCacheKey"))
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty());
    let session_id = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.session_id.as_deref())
        .filter(|id| !id.is_empty());
    let prompt_cache_key = explicit_prompt_cache_key
        .map(str::to_owned)
        .or_else(|| session_id.map(stable_prompt_cache_key));
    if let Some(prompt_cache_key) = prompt_cache_key {
        let namespace = match kind {
            ProviderKind::OpenaiChat | ProviderKind::OpenaiResponses => Some("openai"),
            ProviderKind::XaiResponses => Some("xai"),
            _ => None,
        };
        if let Some(namespace) = namespace {
            let values = options
                .provider_options
                .get_or_insert_default()
                .entry(namespace.into())
                .or_default();
            values
                .entry("promptCacheKey")
                .or_insert_with(|| json!(prompt_cache_key));
            if namespace == "openai"
                && extended_cache_retention
                && preset != Some("openai-codex")
            {
                let normalized_id = crate::driver::normalize_model_id_tail(&request.model_id);
                let caps =
                    aimux_providers::openai::language_model_capabilities::get_model_capabilities(
                        &normalized_id,
                    );
                if caps.supports_configuration_update {
                    values
                        .entry("promptCacheOptions")
                        .or_insert_with(|| json!({ "mode": "implicit", "ttl": "30m" }));
                } else if supports_openai_24h_cache_retention(&normalized_id) {
                    values
                        .entry("promptCacheRetention")
                        .or_insert_with(|| json!("24h"));
                }
            }
        }
    }
    // The OpenAI-compatible Chat model consumes the fields of its generic
    // schema and passes any other namespace field to the request body, which
    // is how the wire keeps `top_k`: its own `topK` switch stays off for the
    // generic endpoint. The OpenAI Chat model reads `top_k` from the request.
    if *kind == ProviderKind::OpenaiCompatible
        && let Some(top_k) = options.top_k.take()
    {
        options
            .provider_options
            .get_or_insert_default()
            .entry(preset.unwrap_or("openai").into())
            .or_default()
            .insert("top_k".into(), json!(top_k));
    }
    // A model the tag classifies as a reasoning model takes the request rules
    // main applied on both Chat protocols. The OpenAI Chat model applies the
    // token key and the system role itself; the compatible one has no setting
    // for the system role, so the prompt carries it.
    if matches!(
        kind,
        ProviderKind::OpenaiChat | ProviderKind::OpenaiCompatible
    ) {
        let normalized_id = crate::driver::normalize_model_id_tail(&request.model_id);
        let capabilities =
            aimux_providers::openai::language_model_capabilities::get_model_capabilities(
                &normalized_id,
            );
        if capabilities.is_reasoning_model {
            reasoning_model_rules(&mut options, kind, preset, &capabilities);
        }
    }
    if *kind == ProviderKind::OpenaiResponses {
        let normalized_id = crate::driver::normalize_model_id_tail(&request.model_id);
        let capabilities =
            aimux_providers::openai::language_model_capabilities::get_model_capabilities(
                &normalized_id,
            );
        let effort = options
            .provider_options
            .as_ref()
            .and_then(|p| p.get("openai"))
            .and_then(|p| p.get("reasoningEffort"))
            .and_then(Value::as_str);
        if capabilities.is_reasoning_model
            && !(capabilities.supports_non_reasoning_parameters && effort == Some("none"))
        {
            options.temperature = None;
            options.top_p = None;
        }
    }
    // Same forwarding for the xAI Chat protocol's `max_completion_tokens`.
    if *kind == ProviderKind::Xai
        && let Some(max_tokens) = request.config.as_ref().and_then(|config| config.max_tokens)
    {
        options
            .provider_options
            .get_or_insert_default()
            .entry("xai".into())
            .or_default()
            .insert("max_completion_tokens".into(), json!(max_tokens as u32));
    }
    // Anthropic can only continue stored thinking when this request asks for
    // thinking; with it off every stored thinking part is left out, exactly
    // as a part without continuation data for this protocol would be.
    if *kind == ProviderKind::Anthropic {
        let thinking_enabled = options
            .provider_options
            .as_ref()
            .and_then(|p| p.get("anthropic"))
            .and_then(|p| p.get("thinking"))
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            .is_some_and(|kind| matches!(kind, "enabled" | "adaptive" | "between_tools"));
        if thinking_enabled {
            options.temperature = None;
            options.top_p = None;
            options.top_k = None;
        } else {
            strip_reasoning(
                &mut options.prompt,
                &mut cache_prefix_end,
                &mut last_real_user_prompt_idx,
                kind,
            );
        }
    }
    if *kind == ProviderKind::Bedrock {
        let thinking_enabled = options
            .provider_options
            .as_ref()
            .and_then(|p| p.get("bedrock"))
            .and_then(|p| p.get("additionalModelRequestFields"))
            .and_then(|p| p.get("thinking"))
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str)
            == Some("enabled");
        if thinking_enabled {
            options.temperature = None;
            options.top_p = None;
        } else {
            strip_reasoning(
                &mut options.prompt,
                &mut cache_prefix_end,
                &mut last_real_user_prompt_idx,
                kind,
            );
        }
    }
    let reasoning_disabled = reasoning_explicitly_disabled(kind, preset, &options);
    if matches!(
        kind,
        ProviderKind::OpenaiCompatible
            | ProviderKind::OpenaiChat
            | ProviderKind::OpenaiResponses
            | ProviderKind::Xai
            | ProviderKind::XaiResponses
            | ProviderKind::Gemini
    ) && reasoning_disabled
    {
        strip_reasoning(
            &mut options.prompt,
            &mut cache_prefix_end,
            &mut last_real_user_prompt_idx,
            kind,
        );
    }
    if matches!(
        kind,
        ProviderKind::OpenaiCompatible | ProviderKind::OpenaiChat
    ) && !reasoning_disabled
    {
        strip_prior_turn_reasoning(
            &mut options.prompt,
            &mut cache_prefix_end,
            last_real_user_prompt_idx,
        );
    }
    match kind {
        ProviderKind::Anthropic => {
            let (prefix, blocks) = match cache_prefix_end {
                Some(end) => (
                    &options.prompt[..end],
                    logical_blocks(&options.prompt[..end]),
                ),
                None => (&options.prompt[..], logical_blocks(&options.prompt)),
            };
            let tail_is_cacheable = prefix.last().is_some_and(is_cacheable_message);
            if (tail_is_cacheable || cache_prefix_end.is_some()) && !blocks.is_empty() {
                if blocks.len() >= 2 && cache_breakpoints + 2 <= ANTHROPIC_CACHE_BREAKPOINTS {
                    let tail = blocks[blocks.len() - 1];
                    if extended_cache_retention && !system_has_explicit_5m_breakpoint {
                        // Anchor the 1h breakpoint at the last stable block
                        // strictly before the current user turn so multi-step
                        // tool loops never promote every intermediate tool
                        // step from 5m (1.25x) to 1h (2.0x = 3.25x total).
                        let turn_anchor = last_real_user_prompt_idx.and_then(|turn_start| {
                            blocks
                                .iter()
                                .copied()
                                .rev()
                                .find(|&index| index < turn_start && index < tail)
                        });
                        let penultimate = blocks[blocks.len() - 2];
                        if let Some(anchor) = turn_anchor {
                            mark_message_cache_breakpoint(
                                &mut options.prompt[anchor],
                                cache_breakpoint(true),
                            );
                            if penultimate != anchor
                                && cache_breakpoints + 3 <= ANTHROPIC_CACHE_BREAKPOINTS
                            {
                                mark_message_cache_breakpoint(
                                    &mut options.prompt[penultimate],
                                    cache_breakpoint(false),
                                );
                            }
                            mark_message_cache_breakpoint(
                                &mut options.prompt[tail],
                                cache_breakpoint(false),
                            );
                        } else {
                            mark_message_cache_breakpoint(
                                &mut options.prompt[penultimate],
                                cache_breakpoint(false),
                            );
                            mark_message_cache_breakpoint(
                                &mut options.prompt[tail],
                                cache_breakpoint(false),
                            );
                        }
                    } else {
                        let penultimate = blocks[blocks.len() - 2];
                        mark_message_cache_breakpoint(
                            &mut options.prompt[penultimate],
                            cache_breakpoint(false),
                        );
                        mark_message_cache_breakpoint(
                            &mut options.prompt[tail],
                            cache_breakpoint(false),
                        );
                    }
                } else if cache_breakpoints < ANTHROPIC_CACHE_BREAKPOINTS
                    && let Some(&index) = blocks.last()
                {
                    mark_message_cache_breakpoint(
                        &mut options.prompt[index],
                        cache_breakpoint(false),
                    );
                }
            }
        }
        ProviderKind::Bedrock => {
            let blocks = match cache_prefix_end {
                Some(end) => logical_blocks(&options.prompt[..end]),
                None => logical_blocks(&options.prompt),
            };
            if !blocks.is_empty() {
                let start = blocks.len().saturating_sub(2);
                for index in blocks[start..].iter().copied() {
                    if cache_breakpoints >= BEDROCK_CACHE_BREAKPOINTS {
                        break;
                    }
                    mark_message_cache_breakpoint(
                        &mut options.prompt[index],
                        bedrock_cache_point(),
                    );
                    cache_breakpoints += 1;
                }
            }
        }
        _ => {}
    }
    let call_id = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get(crate::plugin::REQUEST_ID_EXTENSION))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let startup = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.startup.as_ref())
        .is_some_and(|startup| startup.connection.is_some());
    let recording = crate::recording::capture(call_id, startup);
    Ok(PreparedRequest {
        options,
        tool_names,
        recording,
        reasoning_disabled,
    })
}

/// The request rules main applied to a model the tag classifies as a
/// reasoning model, as far as the two Chat models cannot apply them
/// themselves: no sampling value the model rejects, and, on the compatible
/// model, the token key and the `developer` role.
fn reasoning_model_rules(
    options: &mut CallOptions,
    kind: &ProviderKind,
    preset: Option<&str>,
    capabilities: &aimux_providers::openai::language_model_capabilities::ModelCapabilities,
) {
    let namespace = if *kind == ProviderKind::OpenaiChat {
        "openai"
    } else {
        preset.unwrap_or("openai")
    };
    let effort = options
        .provider_options
        .as_ref()
        .and_then(|options| options.get(namespace))
        .and_then(|options| options.get("reasoningEffort"))
        .and_then(Value::as_str);
    // A reasoning model takes a sampling value only with reasoning turned off,
    // and only where the model takes a non-reasoning parameter at all. The
    // OpenAI Chat model would otherwise drop the value and warn, and a strict
    // stream fails the call on that warning.
    if !(effort == Some("none") && capabilities.supports_non_reasoning_parameters) {
        options.temperature = None;
        options.top_p = None;
    }
    if *kind == ProviderKind::OpenaiChat {
        return;
    }
    // A registry row that names its own token key keeps it: the preset builds
    // its model with that key. Anything else sends `max_completion_tokens`
    // through the model's own namespace.
    let row_key = preset
        .and_then(aimux_providers::preset::lookup)
        .and_then(|entry| entry.descriptor.max_tokens_key.as_deref());
    if row_key.is_none()
        && let Some(max_tokens) = options.max_output_tokens.take()
    {
        options
            .provider_options
            .get_or_insert_default()
            .entry(namespace.into())
            .or_default()
            .insert("max_completion_tokens".into(), json!(max_tokens));
    }
    // The compatible model writes every system message with the `system` role
    // and has no setting for another. It spreads a message's
    // `openaiCompatible` metadata onto the wire message, which is where the
    // role main sent travels.
    for message in &mut options.prompt {
        if let LanguageModelMessage::System {
            provider_options, ..
        } = message
        {
            *provider_options = Some(
                provider_namespace("openaiCompatible", json!({"role": "developer"}))
                    .expect("a message role is an object"),
            );
        }
    }
}

/// One user message, built as the user role's own part type.
fn user_message(
    request: &ModelRequest,
    kind: &ProviderKind,
    path: &str,
    content: &MessageContent,
) -> Result<LanguageModelMessage, HostError> {
    let content = match content {
        MessageContent::Text(text) => vec![UserPart::Text(TextPart {
            text: text.clone(),
            provider_options: None,
        })],
        MessageContent::Parts(parts) => {
            let mut content = Vec::with_capacity(parts.len());
            for (index, part) in parts.iter().enumerate() {
                let path = format!("{path}[{index}]");
                let mut provider_options = None;
                let include =
                    continuation(request, kind, &path, part, &mut provider_options, false)?;
                match part {
                    MessagePart::Text { text, .. } if include => {
                        content.push(UserPart::Text(TextPart {
                            text: text.clone(),
                            provider_options,
                        }));
                    }
                    MessagePart::Image { source } if include => {
                        content.push(image_part(request, &path, source)?);
                    }
                    MessagePart::Text { .. } | MessagePart::Image { .. } => {}
                    _ => {
                        return Err(error(
                            request,
                            &path,
                            "content cannot be represented for this message role",
                        ));
                    }
                }
            }
            content
        }
    };
    Ok(LanguageModelMessage::User {
        content,
        provider_options: None,
    })
}

/// One assistant message, built as the assistant role's own part type. The
/// tool names this message registers stay in force for the results after it.
fn assistant_message<'a>(
    request: &ModelRequest,
    kind: &ProviderKind,
    path: &str,
    message: &'a Arc<Message>,
    tool_names: &mut ToolNames,
    calls: &mut HashMap<&'a str, String>,
) -> Result<LanguageModelMessage, HostError> {
    let content = &message.content;
    let content = match content {
        MessageContent::Text(text) => vec![AssistantPart::Text(TextPart {
            text: text.clone(),
            provider_options: None,
        })],
        MessageContent::Parts(parts) => {
            let mut content = Vec::with_capacity(parts.len());
            let mut tool_inputs: Option<Arc<Vec<Value>>> = None;
            let mut tool_input_index = 0usize;
            for (index, part) in parts.iter().enumerate() {
                let path = format!("{path}[{index}]");
                let later_encrypted = *kind == ProviderKind::OpenaiResponses
                    && later_encrypted(&parts[index + 1..], part);
                let mut provider_options = None;
                let include = continuation(
                    request,
                    kind,
                    &path,
                    part,
                    &mut provider_options,
                    later_encrypted,
                )?;
                match part {
                    MessagePart::Text { text, .. } if include => {
                        content.push(AssistantPart::Text(TextPart {
                            text: text.clone(),
                            provider_options,
                        }));
                    }
                    MessagePart::Thinking { thinking, .. } if include => {
                        content.push(AssistantPart::Reasoning(ReasoningPart {
                            text: thinking.clone(),
                            provider_options,
                        }));
                    }
                    MessagePart::ToolUse { id, name, .. } if include => {
                        let name = tool_names
                            .register(name)
                            .map_err(|reason| error(request, &format!("{path}.name"), &reason))?;
                        calls.insert(id.as_str(), name.clone());
                        let inputs = tool_inputs.get_or_insert_with(|| cached_tool_inputs(message));
                        let input = inputs
                            .get(tool_input_index)
                            .cloned()
                            .expect("cached tool input for every ToolUse part");
                        tool_input_index += 1;
                        content.push(AssistantPart::ToolCall(ToolCallPart {
                            tool_call_id: id.clone(),
                            tool_name: name,
                            input,
                            provider_executed: None,
                            provider_options,
                        }));
                    }
                    MessagePart::Text { .. } | MessagePart::Thinking { .. } => {}
                    MessagePart::ToolUse { .. } => tool_input_index += 1,
                    _ => {
                        return Err(error(
                            request,
                            &path,
                            "content cannot be represented for this message role",
                        ));
                    }
                }
            }
            content
        }
    };
    Ok(LanguageModelMessage::Assistant {
        content,
        provider_options: None,
    })
}

/// One tool message, built as the tool role's own part type. The result has
/// to name a tool call an earlier assistant message registered.
fn tool_message<'a>(
    request: &ModelRequest,
    kind: &ProviderKind,
    path: &str,
    content: &'a MessageContent,
    calls: &HashMap<&'a str, String>,
    following: &mut Vec<UserPart>,
) -> Result<LanguageModelMessage, HostError> {
    let content = match content {
        MessageContent::Text(_) => {
            return Err(error(request, path, "tool results require a tool call ID"));
        }
        MessageContent::Parts(parts) => {
            let mut content = Vec::with_capacity(parts.len());
            for (index, part) in parts.iter().enumerate() {
                let path = format!("{path}[{index}]");
                let MessagePart::ToolResult {
                    tool_use_id,
                    content: tool_content,
                    is_error,
                    ..
                } = part
                else {
                    return Err(error(
                        request,
                        &path,
                        "content cannot be represented for this message role",
                    ));
                };
                let name = calls.get(tool_use_id.as_str()).ok_or_else(|| {
                    error(
                        request,
                        &format!("{path}.tool_use_id"),
                        "no preceding tool call",
                    )
                })?;
                let output = tool_result(
                    request,
                    kind,
                    &path,
                    tool_use_id,
                    tool_content,
                    *is_error == Some(true),
                    following,
                )?;
                let mut provider_options = None;
                if continuation(request, kind, &path, part, &mut provider_options, false)? {
                    content.push(ToolPart::ToolResult(ToolResultPart {
                        tool_call_id: tool_use_id.clone(),
                        tool_name: name.clone(),
                        output,
                        provider_options,
                    }));
                }
            }
            content
        }
    };
    Ok(LanguageModelMessage::Tool {
        content,
        provider_options: None,
    })
}

/// An image part as the protocols' user messages carry it.
fn image_part(
    request: &ModelRequest,
    path: &str,
    source: &ImageSource,
) -> Result<UserPart, HostError> {
    let data = match source.source_type {
        ImageSourceType::Base64 => {
            let data = source.data.as_ref().ok_or_else(|| {
                error(
                    request,
                    &format!("{path}.source.data"),
                    "base64 image has no data",
                )
            })?;
            FileData::Data {
                data: FileBytes::Base64(data.clone()),
            }
        }
        ImageSourceType::Url => {
            let url = source.url.as_ref().ok_or_else(|| {
                error(
                    request,
                    &format!("{path}.source.url"),
                    "URL image has no URL",
                )
            })?;
            FileData::Url {
                url: url.clone(),
                original_url: None,
            }
        }
    };
    Ok(UserPart::File(FilePart {
        data,
        media_type: source.media_type.clone(),
        filename: None,
        provider_options: None,
    }))
}

/// A tool result's output. Protocols whose tool message carries an image keep
/// it inside the result; the others mark its place in the text and put the
/// image in `following` (one user message after the step's tools).
fn tool_result(
    request: &ModelRequest,
    kind: &ProviderKind,
    path: &str,
    tool_use_id: &str,
    content: &ToolContent,
    is_error: bool,
    following: &mut Vec<UserPart>,
) -> Result<ToolResultOutput, HostError> {
    let blocks = match content {
        ToolContent::Text(text) => {
            return Ok(if is_error {
                ToolResultOutput::ErrorText {
                    value: text.clone(),
                    provider_options: None,
                }
            } else {
                ToolResultOutput::Text {
                    value: text.clone(),
                    provider_options: None,
                }
            });
        }
        ToolContent::Blocks(blocks) => blocks,
    };
    // A result without images keeps its existing text-only form.
    if !blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::Image { .. }))
    {
        let mut text = String::new();
        for block in blocks {
            if let ContentBlock::Text { text: block } = block {
                text.push_str(block);
            }
        }
        return Ok(if is_error {
            ToolResultOutput::ErrorText {
                value: text,
                provider_options: None,
            }
        } else {
            ToolResultOutput::Text {
                value: text,
                provider_options: None,
            }
        });
    }
    let inside = matches!(kind, ProviderKind::Anthropic | ProviderKind::Bedrock);
    let mut result = Vec::with_capacity(blocks.len());
    let mut text = String::new();
    for block in blocks {
        let marker = match block {
            ContentBlock::Text { text: block } => {
                if inside {
                    result.push(ToolResultContent::Text(TextPart {
                        text: block.clone(),
                        provider_options: None,
                    }));
                } else {
                    text.push_str(block);
                }
                continue;
            }
            ContentBlock::Image { source } => match (inside, base64_data(source)) {
                (true, Some(data)) => {
                    result.push(inside_image(source, data));
                    continue;
                }
                _ => {
                    following.push(UserPart::Text(TextPart {
                        text: format!(
                            "{TOOL_IMAGE_LABEL} {tool_use_id}: the image after this text is that call's result."
                        ),
                        provider_options: None,
                    }));
                    following.push(image_part(request, path, source)?);
                    TOOL_IMAGE_MARKER
                }
            },
        };
        if inside {
            result.push(ToolResultContent::Text(TextPart {
                text: marker.to_owned(),
                provider_options: None,
            }));
        } else {
            text.push_str(marker);
        }
    }
    if inside {
        Ok(ToolResultOutput::Content {
            value: result,
            is_error: is_error.then_some(true),
        })
    } else if is_error {
        Ok(ToolResultOutput::ErrorText {
            value: text,
            provider_options: None,
        })
    } else {
        Ok(ToolResultOutput::Text {
            value: text,
            provider_options: None,
        })
    }
}

fn base64_data(source: &ImageSource) -> Option<&str> {
    if source.source_type != ImageSourceType::Base64 {
        return None;
    }
    source.data.as_deref()
}

/// An image inside a tool result, in the form both protocols' converters read.
fn inside_image(source: &ImageSource, data: &str) -> ToolResultContent {
    ToolResultContent::File(FilePart {
        data: FileData::Data {
            data: FileBytes::Base64(data.to_owned()),
        },
        media_type: source.media_type.clone(),
        filename: None,
        provider_options: None,
    })
}

fn error(request: &ModelRequest, path: &str, reason: &str) -> HostError {
    HostError::failed(format!(
        "{}/{}: {path}: {reason}",
        request.provider_id, request.model_id
    ))
}

/// The protocol a stored part's continuation data belongs to. The Chat
/// protocols store none, so every metadata value there is another protocol's.
fn metadata_protocol(metadata: &ContentMetadata) -> ProviderKind {
    match metadata {
        ContentMetadata::Bedrock { .. } | ContentMetadata::BedrockRedacted { .. } => {
            ProviderKind::Bedrock
        }
        ContentMetadata::Anthropic { .. } | ContentMetadata::AnthropicRedacted { .. } => {
            ProviderKind::Anthropic
        }
        ContentMetadata::Gemini { .. } => ProviderKind::Gemini,
        ContentMetadata::XaiResponses { .. } => ProviderKind::XaiResponses,
        ContentMetadata::OpenaiResponses { .. } => ProviderKind::OpenaiResponses,
    }
}

/// Attaches the native continuation fields a stored part carries, and says
/// whether the part belongs in the request. A thinking part without usable
/// continuation data for this protocol stays in the Timeline and in display,
/// but is not sent back: the endpoint cannot continue it, and an empty or
/// invented signature is rejected by a strict Anthropic implementation.
fn continuation(
    request: &ModelRequest,
    kind: &ProviderKind,
    path: &str,
    part: &MessagePart,
    provider_options: &mut Option<SharedProviderOptions>,
    later_encrypted: bool,
) -> Result<bool, HostError> {
    let thinking = matches!(part, MessagePart::Thinking { .. });
    let metadata = match part {
        MessagePart::Text {
            provider_metadata, ..
        }
        | MessagePart::Thinking {
            provider_metadata, ..
        }
        | MessagePart::ToolUse {
            provider_metadata, ..
        } => provider_metadata.as_ref(),
        _ => None,
    };
    // Continuation data reaches only the protocol that produced it; data from
    // another protocol is no data for this request.
    let metadata = metadata.filter(|metadata| metadata_protocol(metadata) == *kind);
    let Some(metadata) = metadata else {
        if thinking
            && matches!(
                kind,
                ProviderKind::Anthropic
                    | ProviderKind::OpenaiResponses
                    | ProviderKind::XaiResponses
                    | ProviderKind::Bedrock
            )
        {
            warn_dropped(kind);
            return Ok(false);
        }
        return Ok(true);
    };
    let (namespace, fields) = match (kind, metadata) {
        (ProviderKind::Bedrock, ContentMetadata::Bedrock { signature }) if thinking => {
            match signature {
                Some(signature) if !signature.is_empty() => {
                    ("bedrock", json!({"signature":signature}))
                }
                _ => {
                    warn_dropped(kind);
                    return Ok(false);
                }
            }
        }
        (ProviderKind::Bedrock, ContentMetadata::BedrockRedacted { data }) if thinking => {
            if data.is_empty() {
                warn_dropped(kind);
                return Ok(false);
            }
            // The canonical namespace key; the model also reads the older
            // `redactedData` spelling, which reaches the wire in another form.
            ("bedrock", json!({"redactedContent":data}))
        }
        (ProviderKind::Anthropic, ContentMetadata::Anthropic { signature }) if thinking => {
            if signature.is_empty() {
                warn_dropped(kind);
                return Ok(false);
            }
            ("anthropic", json!({"signature":signature}))
        }
        (ProviderKind::Anthropic, ContentMetadata::AnthropicRedacted { data }) if thinking => {
            if data.is_empty() {
                warn_dropped(kind);
                return Ok(false);
            }
            ("anthropic", json!({"redactedData":data}))
        }
        (ProviderKind::Gemini, ContentMetadata::Gemini { thought_signature }) => {
            if thought_signature.is_empty() {
                return Ok(true);
            }
            ("google", json!({"thoughtSignature":thought_signature}))
        }
        (
            ProviderKind::XaiResponses,
            ContentMetadata::XaiResponses {
                item_id,
                encrypted_content,
            },
        ) => {
            if thinking && encrypted_content.as_ref().is_none_or(String::is_empty) {
                warn_dropped(kind);
                return Ok(false);
            }
            let mut options = serde_json::Map::from_iter([("itemId".into(), json!(item_id))]);
            if let Some(encrypted) = encrypted_content.as_deref().filter(|s| !s.is_empty()) {
                options.insert("reasoningEncryptedContent".into(), json!(encrypted));
            }
            ("xai", Value::Object(options))
        }
        (
            ProviderKind::OpenaiResponses,
            ContentMetadata::OpenaiResponses {
                item_id,
                encrypted_content,
                summary_index,
                phase,
            },
        ) => {
            if thinking
                && encrypted_content.as_ref().is_none_or(String::is_empty)
                && !later_encrypted
            {
                warn_dropped(kind);
                return Ok(false);
            }
            let mut options = serde_json::Map::from_iter([("itemId".into(), json!(item_id))]);
            if let Some(encrypted) = encrypted_content.as_deref().filter(|s| !s.is_empty()) {
                options.insert("reasoningEncryptedContent".into(), json!(encrypted));
            }
            if let Some(index) = summary_index {
                options.insert("summaryIndex".into(), json!(index));
            }
            if let Some(phase) = phase {
                options.insert("phase".into(), json!(phase));
            }
            ("openai", Value::Object(options))
        }
        _ => {
            return Err(error(
                request,
                &format!("{path}.providerMetadata"),
                "continuation metadata does not fit this content kind",
            ));
        }
    };
    *provider_options =
        Some(provider_namespace(namespace, fields).expect("continuation fields are an object"));
    Ok(true)
}

/// Whether a later part of the same assistant message continues the same
/// OpenAI reasoning item with encrypted content. The Responses endpoint takes
/// the item's summary parts together, so an earlier summary-only part belongs
/// in the request even though it cannot continue the item by itself; a lone
/// unsigned part cannot, and is left out.
fn later_encrypted(rest: &[MessagePart], part: &MessagePart) -> bool {
    let item_id = match part {
        MessagePart::Thinking {
            provider_metadata:
                Some(ContentMetadata::OpenaiResponses {
                    item_id,
                    encrypted_content: None,
                    ..
                }),
            ..
        } => item_id,
        _ => return false,
    };
    rest.iter().any(|part| {
        matches!(
            part,
            MessagePart::Thinking {
                provider_metadata:
                    Some(ContentMetadata::OpenaiResponses {
                        item_id: later,
                        encrypted_content: Some(encrypted),
                        ..
                    }),
                ..
            } if later == item_id && !encrypted.is_empty()
        )
    })
}

/// `ProviderReasoningConfig.enabled` only carries `true`; an explicit off
/// reaches provider options as a disabled thinking switch or a `none` effort.
fn reasoning_explicitly_disabled(
    kind: &ProviderKind,
    preset: Option<&str>,
    options: &CallOptions,
) -> bool {
    if *kind == ProviderKind::Gemini
        && options.reasoning == Some(aimux_core::types::ReasoningEffort::None)
    {
        return true;
    }
    let namespace = match kind {
        ProviderKind::OpenaiChat | ProviderKind::OpenaiResponses => "openai",
        ProviderKind::OpenaiCompatible => preset.unwrap_or("openai"),
        ProviderKind::Xai | ProviderKind::XaiResponses => "xai",
        ProviderKind::Gemini => "google",
        _ => return false,
    };
    let Some(values) = options
        .provider_options
        .as_ref()
        .and_then(|options| options.get(namespace))
    else {
        return false;
    };
    match kind {
        ProviderKind::OpenaiChat | ProviderKind::OpenaiCompatible => {
            values.get("reasoningEffort").and_then(Value::as_str) == Some("none")
                || values
                    .get("thinking")
                    .and_then(|thinking| thinking.get("type"))
                    .and_then(Value::as_str)
                    == Some("disabled")
                || values.get("enable_thinking").and_then(Value::as_bool) == Some(false)
        }
        ProviderKind::OpenaiResponses | ProviderKind::Xai | ProviderKind::XaiResponses => {
            values.get("reasoningEffort").and_then(Value::as_str) == Some("none")
        }
        ProviderKind::Gemini => {
            values
                .get("thinkingConfig")
                .and_then(|config| config.get("thinkingBudget"))
                .and_then(Value::as_f64)
                == Some(0.0)
        }
        _ => false,
    }
}

fn supports_openai_24h_cache_retention(model_id: &str) -> bool {
    let Some(version) =
        aimux_providers::openai::language_model_capabilities::get_gpt_version(model_id)
    else {
        return false;
    };
    let is_chat = version
        .variant
        .as_deref()
        .is_some_and(|v| v.starts_with("chat"));
    let is_nano = version
        .variant
        .as_deref()
        .is_some_and(|v| v.starts_with("nano"));
    (version.major == 4 && version.minor == Some(1) && !is_nano)
        || (version.major == 5 && !is_chat && !is_nano)
}

fn strip_reasoning(
    prompt: &mut Vec<LanguageModelMessage>,
    cache_prefix_end: &mut Option<usize>,
    last_user_idx: &mut Option<usize>,
    kind: &ProviderKind,
) {
    let mut dropped = 0;
    for message in prompt.iter_mut() {
        if let LanguageModelMessage::Assistant { content, .. } = message {
            content.retain(|part| {
                let keep = !matches!(part, AssistantPart::Reasoning(_));
                dropped += usize::from(!keep);
                keep
            });
        }
    }
    let original_end = *cache_prefix_end;
    let original_user = *last_user_idx;
    let mut removed_before_end = 0usize;
    let mut removed_before_user = 0usize;
    let mut index = 0;
    prompt.retain(|message| {
        let keep = !matches!(
            message,
            LanguageModelMessage::Assistant { content, .. } if content.is_empty()
        );
        if !keep {
            if original_end.is_some_and(|end| index < end) {
                removed_before_end += 1;
            }
            if original_user.is_some_and(|user| index < user) {
                removed_before_user += 1;
            }
        }
        index += 1;
        keep
    });
    if let Some(end) = cache_prefix_end.as_mut() {
        *end = end.saturating_sub(removed_before_end);
        if *end == 0 {
            *cache_prefix_end = None;
        }
    }
    if let Some(user) = last_user_idx.as_mut() {
        *user = user.saturating_sub(removed_before_user);
    }
    for _ in 0..dropped {
        warn_dropped(kind);
    }
}

fn is_runtime_tag(text: &str) -> bool {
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

fn is_runtime_injected_message(source: &Message) -> bool {
    match &source.content {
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

/// Drops historical reasoning parts from completed user turns on the
/// OpenAI-compatible and OpenAI Chat protocols, keeping the active turn's
/// reasoning (including its tool-call loop) intact.
fn strip_prior_turn_reasoning(
    prompt: &mut Vec<LanguageModelMessage>,
    cache_prefix_end: &mut Option<usize>,
    last_user_idx: Option<usize>,
) {
    let Some(last_user_idx) = last_user_idx else {
        return;
    };
    if last_user_idx == 0 || last_user_idx >= prompt.len() {
        return;
    }
    for message in &mut prompt[..last_user_idx] {
        if let LanguageModelMessage::Assistant { content, .. } = message {
            content.retain(|part| !matches!(part, AssistantPart::Reasoning(_)));
        }
    }
    let original_end = *cache_prefix_end;
    let mut removed_before_end = 0usize;
    let mut index = 0usize;
    prompt.retain(|message| {
        let keep = index >= last_user_idx
            || !matches!(
                message,
                LanguageModelMessage::Assistant { content, .. } if content.is_empty()
            );
        if !keep && original_end.is_some_and(|end| index < end) {
            removed_before_end += 1;
        }
        index += 1;
        keep
    });
    if let Some(end) = cache_prefix_end.as_mut() {
        *end = end.saturating_sub(removed_before_end);
        if *end == 0 {
            *cache_prefix_end = None;
        }
    }
}

fn warn_dropped(kind: &ProviderKind) {
    tracing::warn!(
        protocol = match kind {
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::OpenaiResponses => "openai-responses",
            ProviderKind::XaiResponses => "xai-responses",
            ProviderKind::OpenaiChat => "openai-chat",
            ProviderKind::OpenaiCompatible => "openai-compatible",
            ProviderKind::Xai => "xai",
            ProviderKind::Gemini => "gemini",
            ProviderKind::Bedrock => "bedrock",
        },
        "thinking without usable continuation data was left out of the request"
    );
}
