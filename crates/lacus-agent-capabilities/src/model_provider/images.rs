//! Image blocks in a request the model cannot take become text, per request
//! (Attachments A.1). The rule covers user content and tool results alike.
//! Tool-result images older than the newest few become text too: every later
//! request would carry them again. They leave in batches, so the prefix a
//! provider caches changes once per batch rather than with every new image.
//! The adopted input and the history are never changed.
use crate::host::{AuxiliaryModelHost, AuxiliaryRequest, ImageUnderstandResolverHost};
use lacus_agent_types::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const NO_IMAGE_INPUT: &str = "[Image omitted: the current model does not accept images.]";
const UNSENDABLE: &str = "[Image omitted: the image cannot be sent to this model.]";
const EVICTED: &str = "[Image removed from context: only the most recent tool images are kept. Run the tool again to see it.]";
const VISION_FALLBACK_CACHE_CAP: usize = 64;
const VISION_FALLBACK_SYSTEM: &str = "You are a visual understanding bridge for a text-only assistant. Describe the supplied image objectively, accurately, and concisely. Transcribe visible text, labels, UI elements, code, numbers, and error messages verbatim when relevant. Never fabricate details that are not visible.";
const VISION_FALLBACK_PROMPT: &str = "Describe this image in clear, structured detail and transcribe all important visible text so a text-only assistant can answer the user's request accurately.";

/// Bounded FIFO/LRU cache of image descriptions keyed by `(provider_id, model_id, sha256(media_type + data))`.
#[derive(Default)]
pub(super) struct VisionFallbackCache {
    entries: HashMap<String, String>,
    order: VecDeque<String>,
}

impl VisionFallbackCache {
    fn get(&self, key: &str) -> Option<String> {
        self.entries.get(key).cloned()
    }

    fn insert(&mut self, key: String, value: String) {
        if self.entries.contains_key(&key) {
            self.entries.insert(key, value);
            return;
        }
        while self.order.len() >= VISION_FALLBACK_CACHE_CAP {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

/// Whether `request` targets a non-vision model and carries at least one
/// sendable image block that can be bridged through `modality.image.understand`.
pub(super) fn needs_vision_fallback(request: &ModelRequest) -> bool {
    let vision = request
        .capability_snapshot
        .as_ref()
        .is_none_or(|snapshot| snapshot.capabilities.vision);
    if vision {
        return false;
    }
    for message in &request.messages {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        for part in parts {
            match part {
                MessagePart::Image { source } if sendable(source) => return true,
                MessagePart::ToolResult {
                    content: ToolContent::Blocks(blocks),
                    ..
                } => {
                    if blocks.iter().any(|block| match block {
                        ContentBlock::Image { source } => sendable(source),
                        _ => false,
                    }) {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// When the active model does not accept image inputs, resolves the effective
/// `modality.image.understand` vision model and replaces sendable image blocks
/// with cached text descriptions so non-vision models can still inspect user
/// screenshots and tool images. Falls back cleanly to [`adapt`] whenever no
/// distinct vision model is available or an image analysis call fails.
pub(super) async fn adapt_with_vision_fallback(
    request: &Arc<ModelRequest>,
    session_id: &str,
    resolver: &ImageUnderstandResolverHost,
    auxiliary: &AuxiliaryModelHost,
    cache: &Mutex<VisionFallbackCache>,
    cancel: &CancellationToken,
) -> Arc<ModelRequest> {
    if !needs_vision_fallback(request) {
        return adapt(request);
    }
    let understand_model = match resolver.0.resolve(cancel.clone()).await {
        Ok(Some(model)) => model,
        Ok(None) => return adapt(request),
        Err(error) => {
            tracing::warn!(
                %error,
                "Failed to resolve image.understand model for automatic vision fallback; keeping omitted placeholder"
            );
            return adapt(request);
        }
    };
    if understand_model.provider_id == request.provider_id
        && understand_model.model_id == request.model_id
    {
        return adapt(request);
    }

    let answered = request
        .messages
        .iter()
        .rposition(|message| message.role == Role::Assistant)
        .map_or(0, |index| index + 1);
    let mut tool_images = 0usize;
    let mut removable_tool_images = 0usize;
    for (index, message) in request.messages.iter().enumerate() {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        for part in parts {
            if let MessagePart::ToolResult {
                content: ToolContent::Blocks(blocks),
                ..
            } = part
            {
                for block in blocks {
                    if let ContentBlock::Image { source } = block
                        && sendable(source)
                    {
                        tool_images += 1;
                        if index < answered {
                            removable_tool_images += 1;
                        }
                    }
                }
            }
        }
    }
    const BATCH: usize = MAX_TOOL_IMAGES + 1 - KEPT_TOOL_IMAGES;
    let evict_total = (tool_images.saturating_sub(KEPT_TOOL_IMAGES) / BATCH * BATCH)
        .min(removable_tool_images);

    let mut unique: Vec<(String, ImageSource)> = Vec::new();
    let mut skip_tool_images = evict_total;
    for message in &request.messages {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        for part in parts {
            match part {
                MessagePart::Image { source } if sendable(source) => {
                    let key = cache_key(&understand_model, source);
                    if !unique.iter().any(|(existing, _)| existing == &key) {
                        unique.push((key, source.clone()));
                    }
                }
                MessagePart::ToolResult {
                    content: ToolContent::Blocks(blocks),
                    ..
                } => {
                    for block in blocks {
                        if let ContentBlock::Image { source } = block
                            && sendable(source)
                        {
                            if skip_tool_images > 0 {
                                skip_tool_images -= 1;
                                continue;
                            }
                            let key = cache_key(&understand_model, source);
                            if !unique.iter().any(|(existing, _)| existing == &key) {
                                unique.push((key, source.clone()));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut descriptions: HashMap<String, String> = HashMap::with_capacity(unique.len());
    for (key, source) in unique {
        if cancel.is_cancelled() {
            return adapt(request);
        }
        if let Some(cached) = cache.lock().unwrap().get(&key) {
            descriptions.insert(key, cached);
            continue;
        }
        let aux_request = AuxiliaryRequest {
            system: Some(VISION_FALLBACK_SYSTEM.to_owned()),
            messages: vec![Message {
                role: Role::User,
                content: MessageContent::Parts(vec![
                    MessagePart::Image { source },
                    MessagePart::Text {
                        provider_metadata: None,
                        text: VISION_FALLBACK_PROMPT.to_owned(),
                        start_time: None,
                        end_time: None,
                    },
                ]),
            }],
            max_output_tokens: Some(2048),
            session_id: Some(session_id.to_owned()),
            reasoning_effort: None,
        };
        match auxiliary
            .0
            .complete(understand_model.clone(), aux_request, cancel.clone())
            .await
        {
            Ok(reply) => {
                let text = reply.text.trim().to_owned();
                if !text.is_empty() {
                    let formatted = format!(
                        "[Image understood via {}/{}:\n{}]",
                        understand_model.provider_id, understand_model.model_id, text
                    );
                    cache
                        .lock()
                        .unwrap()
                        .insert(key.clone(), formatted.clone());
                    descriptions.insert(key, formatted);
                }
            }
            Err(error) => {
                tracing::warn!(
                    provider_id = %understand_model.provider_id,
                    model_id = %understand_model.model_id,
                    error = %error,
                    "Automatic image.understand vision fallback failed; keeping omitted placeholder"
                );
            }
        }
    }

    if descriptions.is_empty() {
        return adapt(request);
    }

    let mut evict_remaining = evict_total;
    let replaced: Vec<Option<Message>> = request
        .messages
        .iter()
        .map(|message| {
            replace_with_descriptions(message, &understand_model, &descriptions, &mut evict_remaining)
        })
        .collect();
    if replaced.iter().all(Option::is_none) {
        return adapt(request);
    }
    let mut adapted = (**request).clone();
    adapted.messages = request
        .messages
        .iter()
        .zip(replaced)
        .map(|(message, replaced)| replaced.map_or_else(|| message.clone(), Arc::new))
        .collect();
    Arc::new(adapted)
}

fn cache_key(model: &ModelId, source: &ImageSource) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source.media_type.as_bytes());
    hasher.update(b"\0");
    if let Some(data) = source.data.as_deref() {
        hasher.update(data.as_bytes());
    }
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(HEX[(byte >> 4) as usize] as char);
        hex.push(HEX[(byte & 0x0f) as usize] as char);
    }
    format!("{}/{}:{}", model.provider_id, model.model_id, hex)
}

fn replace_with_descriptions(
    message: &Message,
    model: &ModelId,
    descriptions: &HashMap<String, String>,
    evict_remaining: &mut usize,
) -> Option<Message> {
    let MessageContent::Parts(parts) = &message.content else {
        return None;
    };
    let mut changed = false;
    let parts = parts
        .iter()
        .map(|part| match part {
            MessagePart::Image { source } => {
                changed = true;
                let text = if sendable(source) {
                    descriptions
                        .get(&cache_key(model, source))
                        .cloned()
                        .unwrap_or_else(|| NO_IMAGE_INPUT.to_owned())
                } else {
                    UNSENDABLE.to_owned()
                };
                MessagePart::Text {
                    provider_metadata: None,
                    text,
                    start_time: None,
                    end_time: None,
                }
            }
            MessagePart::ToolResult {
                tool_use_id,
                content,
                structured_content,
                is_error,
            } => {
                let ToolContent::Blocks(blocks) = content else {
                    return part.clone();
                };
                let mut replaced = false;
                let blocks = blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Image { source } => {
                            replaced = true;
                            let text = if sendable(source) {
                                if *evict_remaining > 0 {
                                    *evict_remaining -= 1;
                                    EVICTED.to_owned()
                                } else {
                                    descriptions
                                        .get(&cache_key(model, source))
                                        .cloned()
                                        .unwrap_or_else(|| NO_IMAGE_INPUT.to_owned())
                                }
                            } else {
                                UNSENDABLE.to_owned()
                            };
                            ContentBlock::Text { text }
                        }
                        other => other.clone(),
                    })
                    .collect();
                if !replaced {
                    return part.clone();
                }
                changed = true;
                MessagePart::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    content: ToolContent::Blocks(blocks),
                    structured_content: structured_content.clone(),
                    is_error: *is_error,
                }
            }
            _ => part.clone(),
        })
        .collect();
    changed.then(|| Message {
        role: message.role,
        content: MessageContent::Parts(parts),
    })
}

/// The tool-result images a request keeps after a batch leaves, counting from
/// the newest. One the model has not answered yet is carried whatever the count.
const KEPT_TOOL_IMAGES: usize = 3;
/// The most tool-result images a request carries before the oldest leave:
/// the image after this one takes the count back to [`KEPT_TOOL_IMAGES`].
const MAX_TOOL_IMAGES: usize = 8;

/// Image formats every adapter accepts (feature list).
const FORMATS: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// Returns the request to send: the same request when every image is sent as
/// is, otherwise a copy whose unsendable and evicted images are text
/// placeholders.
pub(super) fn adapt(request: &Arc<ModelRequest>) -> Arc<ModelRequest> {
    // Unknown capability: the image is sent and the provider decides (A4).
    let vision = request
        .capability_snapshot
        .as_ref()
        .is_none_or(|snapshot| snapshot.capabilities.vision);
    let answered = request
        .messages
        .iter()
        .rposition(|message| message.role == Role::Assistant)
        .map_or(0, |index| index + 1);
    let mut flags: Vec<bool> = Vec::new();
    let mut removable = 0usize;
    let mut images = 0usize;
    let mut found = false;
    for (index, message) in request.messages.iter().enumerate() {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        for part in parts {
            match part {
                MessagePart::Image { source } => {
                    found = true;
                    flags.push(vision && sendable(source));
                }
                MessagePart::ToolResult {
                    content: ToolContent::Blocks(blocks),
                    ..
                } => {
                    for block in blocks {
                        if let ContentBlock::Image { source } = block {
                            found = true;
                            let sendable = vision && sendable(source);
                            flags.push(sendable);
                            if sendable {
                                images += 1;
                                if index < answered {
                                    removable += 1;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if !found {
        return request.clone();
    }
    const BATCH: usize = MAX_TOOL_IMAGES + 1 - KEPT_TOOL_IMAGES;
    let mut evict = (images.saturating_sub(KEPT_TOOL_IMAGES) / BATCH * BATCH).min(removable);
    let mut flags = flags.into_iter();
    let replaced: Vec<_> = request
        .messages
        .iter()
        .map(|message| replace_images(message, vision, &mut evict, &mut flags))
        .collect();
    if replaced.iter().all(Option::is_none) {
        return request.clone();
    }
    let mut adapted = (**request).clone();
    adapted.messages = request
        .messages
        .iter()
        .zip(replaced)
        .map(|(message, replaced)| replaced.map_or_else(|| message.clone(), Arc::new))
        .collect();
    Arc::new(adapted)
}

/// The message with its unsendable images replaced and its first `evict`
/// sendable tool-result images removed, or `None` if nothing changed.
fn replace_images(
    message: &Message,
    vision: bool,
    evict: &mut usize,
    flags: &mut impl Iterator<Item = bool>,
) -> Option<Message> {
    let MessageContent::Parts(parts) = &message.content else {
        return None;
    };
    let mut changed = false;
    let parts = parts
        .iter()
        .map(|part| match part {
            MessagePart::Image { .. } => {
                let sendable = flags.next().expect("one flag per image");
                let Some(text) = placeholder(sendable, vision) else {
                    return part.clone();
                };
                changed = true;
                MessagePart::Text {
                    provider_metadata: None,
                    text: text.into(),
                    start_time: None,
                    end_time: None,
                }
            }
            MessagePart::ToolResult {
                tool_use_id,
                content,
                structured_content,
                is_error,
            } => {
                let ToolContent::Blocks(blocks) = content else {
                    return part.clone();
                };
                let mut replaced = false;
                let blocks = blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Image { .. } => {
                            let sendable = flags.next().expect("one flag per image");
                            let text = placeholder(sendable, vision).or_else(|| {
                                let evicted = *evict > 0;
                                *evict -= usize::from(evicted);
                                evicted.then_some(EVICTED)
                            });
                            match text {
                                Some(text) => {
                                    replaced = true;
                                    ContentBlock::Text { text: text.into() }
                                }
                                None => block.clone(),
                            }
                        }
                        block => block.clone(),
                    })
                    .collect();
                if !replaced {
                    return part.clone();
                }
                changed = true;
                MessagePart::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    content: ToolContent::Blocks(blocks),
                    structured_content: structured_content.clone(),
                    is_error: *is_error,
                }
            }
            _ => part.clone(),
        })
        .collect();
    changed.then(|| Message {
        role: message.role,
        content: MessageContent::Parts(parts),
    })
}

/// The placeholder an image becomes, or `None` when the image is sent as is.
fn placeholder(sendable: bool, vision: bool) -> Option<&'static str> {
    if !vision {
        Some(NO_IMAGE_INPUT)
    } else if !sendable {
        Some(UNSENDABLE)
    } else {
        None
    }
}

/// A URL source, undecodable data or a format adapters do not accept (A10).
fn sendable(source: &ImageSource) -> bool {
    source.source_type == ImageSourceType::Base64
        && FORMATS.contains(&source.media_type.as_str())
        && source
            .data
            .as_deref()
            .is_some_and(|data| !data.is_empty() && is_valid_standard_base64(data))
}

/// Zero-allocation canonical standard Base64 validation, matching
/// `base64::engine::general_purpose::STANDARD`.
fn is_valid_standard_base64(data: &str) -> bool {
    let bytes = data.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return false;
    }
    let mut padding = 0usize;
    let mut last = 0u8;
    for &byte in bytes {
        if byte == b'=' {
            padding += 1;
            if padding > 2 {
                return false;
            }
            continue;
        }
        if padding > 0 {
            return false;
        }
        let Some(value) = base64_value(byte) else {
            return false;
        };
        last = value;
    }
    match padding {
        0 => true,
        1 => last & 0x03 == 0,
        2 => last & 0x0F == 0,
        _ => false,
    }
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
