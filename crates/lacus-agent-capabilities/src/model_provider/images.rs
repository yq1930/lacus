//! Image blocks in a request the model cannot take become text, per request
//! (Attachments A.1). The rule covers user content and tool results alike.
//! Tool-result images older than the newest few become text too: every later
//! request would carry them again. They leave in batches, so the prefix a
//! provider caches changes once per batch rather than with every new image.
//! The adopted input and the history are never changed.
use lacus_agent_types::*;
use std::sync::Arc;

const NO_IMAGE_INPUT: &str = "[Image omitted: the current model does not accept images.]";
const UNSENDABLE: &str = "[Image omitted: the image cannot be sent to this model.]";
const EVICTED: &str = "[Image removed from context: only the most recent tool images are kept. Run the tool again to see it.]";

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
