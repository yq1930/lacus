use super::network::{Diagnostic, WebError};
use encoding_rs::{Encoding, UTF_8};
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;
use url::Url;

pub struct Converted {
    pub text: String,
    pub title: Option<String>,
}

pub fn plain_text(html: &str) -> String {
    let without_comments = comment_regex().replace_all(html, "");
    let without_tags = tag_regex().replace_all(&without_comments, "");
    let decoded = html_escape::decode_html_entities(&without_tags);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn redact(text: &str, key: Option<&str>) -> String {
    let Some(key) = key.filter(|k| !k.is_empty()) else {
        return text.to_owned();
    };
    let encoded_upper = encode_uri_component(key, true);
    let encoded_lower = encode_uri_component(key, false);
    let redacted = text
        .replace(key, "[redacted]")
        .replace(&encoded_upper, "[redacted]");
    if encoded_lower != encoded_upper {
        redacted.replace(&encoded_lower, "[redacted]")
    } else {
        redacted
    }
}

fn encode_uri_component(input: &str, upper_hex: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(byte as char);
        } else if upper_hex {
            out.push_str(&format!("%{byte:02X}"));
        } else {
            out.push_str(&format!("%{byte:02x}"));
        }
    }
    out
}

pub fn convert(
    body: &[u8],
    content_type: &str,
    url: &Url,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Converted, WebError> {
    let (media, header_charset) = parse_mime(content_type).ok_or_else(|| {
        WebError::new(
            "unsupported_content_type",
            "The response has an invalid content type.",
        )
    })?;
    let html = media == "text/html" || media == "application/xhtml+xml";
    if !html
        && !matches!(
            media.as_str(),
            "text/plain"
                | "text/markdown"
                | "text/x-markdown"
                | "text/csv"
                | "application/json"
                | "application/xml"
                | "text/xml"
        )
        && !media.ends_with("+json")
        && !media.ends_with("+xml")
    {
        return Err(WebError::new(
            "unsupported_content_type",
            format!("Unsupported content type: {media}."),
        ));
    }
    let meta_charset = if html {
        let prefix_len = body.len().min(16 * 1024);
        let latin1: String = body[..prefix_len].iter().map(|&b| b as char).collect();
        meta_charset_regex()
            .captures(&latin1)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
    } else {
        None
    };
    let label = header_charset
        .as_deref()
        .or(meta_charset.as_deref())
        .unwrap_or("utf-8");
    let encoding = match Encoding::for_label(label.trim().as_bytes()) {
        Some(enc) => enc,
        None => {
            diagnostics.push(Diagnostic {
                code: "unsupported_charset",
                message: "An unsupported charset was decoded as UTF-8 with replacement.".into(),
            });
            UTF_8
        }
    };
    let (decoded_cow, _, _) = encoding.decode(body);
    let decoded = decoded_cow.into_owned();
    if !html {
        if (media == "application/json" || media.ends_with("+json"))
            && let Some(formatted) = compact_json_preserving_numbers(&decoded)
        {
            return Ok(Converted {
                text: formatted,
                title: None,
            });
        }
        return Ok(Converted {
            text: decoded,
            title: None,
        });
    }
    Ok(convert_html(&decoded, url))
}

fn parse_mime(raw: &str) -> Option<(String, Option<String>)> {
    let mut parts = raw.split(';');
    let essence = parts.next()?.trim();
    let (ty, sub) = essence.split_once('/')?;
    let ty = ty.trim();
    let sub = sub.trim();
    if ty.is_empty()
        || sub.is_empty()
        || !is_mime_token(ty)
        || !is_mime_token(sub)
        || sub.contains('/')
    {
        return None;
    }
    let media = format!("{}/{}", ty.to_ascii_lowercase(), sub.to_ascii_lowercase());
    let mut charset = None;
    for param in parts {
        if let Some((k, v)) = param.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
        {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(v);
            if !v.is_empty() {
                charset = Some(v.to_owned());
            }
        }
    }
    Some((media, charset))
}

fn is_mime_token(s: &str) -> bool {
    s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
    })
}

fn compact_json_preserving_numbers(input: &str) -> Option<String> {
    if serde_json::from_str::<serde_json::Value>(input).is_err() {
        return None;
    }
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = String::with_capacity(len);
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                out.push(b as char);
                i += 1;
            }
            b'"' => {
                let start = i;
                i += 1;
                let mut escaped = false;
                while i < len {
                    if bytes[i] == b'\\' {
                        escaped = true;
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                let raw_str = &input[start..i];
                if escaped
                    && let Ok(parsed) = serde_json::from_str::<String>(raw_str)
                    && let Ok(normalized) = serde_json::to_string(&parsed)
                {
                    out.push_str(&normalized);
                } else {
                    out.push_str(raw_str);
                }
            }
            _ => {
                let start = i;
                while i < len
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'{' | b'}' | b'[' | b']' | b',' | b':' | b'"')
                {
                    i += 1;
                }
                if i == start {
                    out.push(b as char);
                    i += 1;
                } else {
                    out.push_str(&input[start..i]);
                }
            }
        }
    }
    Some(out)
}

fn convert_html(html: &str, url: &Url) -> Converted {
    let title = extract_tag_inner(html, "title")
        .map(|inner| plain_text(&inner))
        .filter(|t| !t.is_empty());
    let mut base = url.clone();
    if let Some(base_href) = extract_base_href(html)
        && let Ok(target) = base.join(&base_href)
        && matches!(target.scheme(), "http" | "https")
        && target.username().is_empty()
        && target.password().is_none()
    {
        base = target;
    }
    let cleaned = strip_noise_elements(html);
    let body_fragment = extract_tag_inner(&cleaned, "body");
    let main_fragment = extract_tag_inner(&cleaned, "main").filter(|inner| {
        let main_len = plain_text(inner).chars().count();
        if main_len >= 80 {
            return true;
        }
        // Fall back to <article>/<body> if <main> is an empty shell or nav stub
        // while the page body holds significantly more readable text.
        let body_len = body_fragment
            .as_deref()
            .map(|b| plain_text(b).chars().count())
            .unwrap_or(0);
        body_len <= main_len.saturating_mul(3) + 80
    });
    let root = main_fragment
        .or_else(|| {
            let articles = extract_tag_inners(&cleaned, "article");
            match articles.len() {
                0 => None,
                1 => articles.into_iter().next(),
                _ => Some(articles.join("\n\n")),
            }
        })
        .or(body_fragment)
        .unwrap_or(cleaned);
    let markdown = html_fragment_to_markdown(&root, &base);
    Converted {
        text: markdown,
        title,
    }
}

struct ParsedTag<'a> {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: &'a str,
}

enum TagEnd {
    Found(usize),
    NotATag,
    Eof,
}

fn find_tag_end(html: &str, start: usize) -> TagEnd {
    let bytes = html.as_bytes();
    if start >= bytes.len() || bytes[start] != b'<' {
        return TagEnd::NotATag;
    }
    let Some(&next) = bytes.get(start + 1) else {
        return TagEnd::Eof;
    };
    if !matches!(next, b'!' | b'?' | b'/' | b'A'..=b'Z' | b'a'..=b'z') {
        return TagEnd::NotATag;
    }
    if html[start..].starts_with("<!--") {
        return match html[start + 4..].find("-->") {
            Some(offset) => TagEnd::Found(start + 4 + offset + 3),
            None => TagEnd::Eof,
        };
    }
    let mut index = start + 1;
    let mut quote = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(active) => {
                if byte == active {
                    quote = None;
                }
            }
            None => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return TagEnd::Found(index + 1),
                b'<' => return TagEnd::NotATag,
                _ => {}
            },
        }
        index += 1;
    }
    if quote.is_some() {
        TagEnd::NotATag
    } else {
        TagEnd::Eof
    }
}

fn parse_tag_content(raw: &str) -> Option<ParsedTag<'_>> {
    let trimmed = raw.trim_end();
    if trimmed.is_empty()
        || trimmed.starts_with(char::is_whitespace)
        || trimmed.starts_with('!')
        || trimmed.starts_with('?')
    {
        return None;
    }
    let (closing, rest) = match trimmed.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let name_end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let after = &rest[name_end..];
    let self_closing = !closing && after.trim_end().ends_with('/');
    let attrs = if closing {
        ""
    } else {
        after.trim().trim_end_matches('/').trim()
    };
    Some(ParsedTag {
        name: name.to_ascii_lowercase(),
        closing,
        self_closing,
        attrs,
    })
}

fn is_void_tag(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn extract_tag_inner(html: &str, tag: &str) -> Option<String> {
    extract_tag_inners(html, tag).into_iter().next()
}

/// The inner HTML of every top-level `tag` element, in document order.
fn extract_tag_inners(html: &str, tag: &str) -> Vec<String> {
    let mut index = 0;
    let mut depth = 0usize;
    let mut content_start = 0usize;
    let mut matched = Vec::new();
    while index < html.len() {
        let Some(relative) = html[index..].find('<') else {
            break;
        };
        let start = index + relative;
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                index = start + 1;
                continue;
            }
            TagEnd::Eof => break,
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            index = end;
            continue;
        }
        let Some(parsed) = parse_tag_content(raw) else {
            index = start + 1;
            continue;
        };
        if parsed.name == tag {
            if parsed.closing {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        matched.push(html[content_start..start].to_owned());
                    }
                }
            } else if !parsed.self_closing {
                if depth == 0 {
                    content_start = end;
                }
                depth += 1;
            }
        }
        index = end;
    }
    matched
}

fn extract_base_href(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?is)<base\b[^>]*\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))[^>]*>"#)
            .unwrap()
    });
    let caps = re.captures(html)?;
    let raw = caps
        .get(1)
        .or_else(|| caps.get(2))
        .or_else(|| caps.get(3))?
        .as_str();
    Some(html_escape::decode_html_entities(raw).into_owned())
}

fn strip_noise_elements(html: &str) -> String {
    let has_main = has_tag(html, "main") || has_tag(html, "article");
    let stripped = strip_noise_pass(html, true);
    let kept_main = has_main && (has_tag(&stripped, "main") || has_tag(&stripped, "article"));
    if kept_main || plain_text(&stripped).chars().count() >= 80 {
        return stripped;
    }
    strip_noise_pass(html, false)
}

fn has_tag(html: &str, wanted: &str) -> bool {
    let mut index = 0;
    while index < html.len() {
        let Some(relative) = html[index..].find('<') else {
            return false;
        };
        let start = index + relative;
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                index = start + 1;
                continue;
            }
            TagEnd::Eof => return false,
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            index = end;
            continue;
        }
        let Some(tag) = parse_tag_content(raw) else {
            index = start + 1;
            continue;
        };
        if !tag.closing && !tag.self_closing {
            if tag.name == wanted {
                return true;
            }
            if matches!(tag.name.as_str(), "script" | "style" | "textarea") {
                index = find_raw_text_close(html, end, &tag.name).unwrap_or(html.len());
                continue;
            }
        }
        index = end;
    }
    false
}

fn strip_noise_pass(html: &str, skip_optional: bool) -> String {
    let mut out = String::with_capacity(html.len());
    let mut index = 0;
    let mut content_depth = 0usize;
    while index < html.len() {
        let Some(relative) = html[index..].find('<') else {
            out.push_str(&html[index..]);
            break;
        };
        let start = index + relative;
        if start > index {
            out.push_str(&html[index..start]);
        }
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                out.push('<');
                index = start + 1;
                continue;
            }
            TagEnd::Eof => {
                out.push_str(&html[start..]);
                break;
            }
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            index = end;
            continue;
        }
        let Some(tag) = parse_tag_content(raw) else {
            out.push('<');
            index = start + 1;
            continue;
        };
        if tag.closing {
            if matches!(tag.name.as_str(), "main" | "article") {
                content_depth = content_depth.saturating_sub(1);
            }
            out.push_str(&html[start..end]);
            index = end;
            continue;
        }
        let is_void_noise = matches!(tag.name.as_str(), "input" | "img");
        let role = extract_attr(tag.attrs, "role");
        let role_nav = role.as_deref().is_some_and(|value| {
            value
                .split_whitespace()
                .any(|token| token.eq_ignore_ascii_case("navigation"))
        });
        let role_optional = skip_optional
            && role.as_deref().is_some_and(|value| {
                value.split_whitespace().any(|token| {
                    ["banner", "contentinfo", "complementary", "search"]
                        .iter()
                        .any(|name| token.eq_ignore_ascii_case(name))
                })
            });
        let aria_hidden = extract_attr(tag.attrs, "aria-hidden")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"));
        let hidden = has_attr(tag.attrs, "hidden");
        let style_hidden =
            extract_attr(tag.attrs, "style").is_some_and(|style| style_hides(&style));
        let optional_chrome = skip_optional
            && (matches!(tag.name.as_str(), "footer" | "aside" | "form")
                || (tag.name == "header" && content_depth == 0));
        let skip_tag = matches!(
            tag.name.as_str(),
            "script"
                | "style"
                | "noscript"
                | "template"
                | "svg"
                | "iframe"
                | "nav"
                | "button"
                | "select"
                | "textarea"
        ) || optional_chrome
            || role_nav
            || role_optional
            || aria_hidden
            || hidden
            || style_hidden
            || is_void_noise;
        if skip_tag {
            if !is_void_noise && !tag.self_closing && !is_void_tag(&tag.name) {
                index = skip_noise_element(html, end, &tag.name);
            } else {
                index = end;
            }
            continue;
        }
        if !tag.self_closing && matches!(tag.name.as_str(), "main" | "article") {
            content_depth += 1;
        }
        out.push_str(&html[start..end]);
        index = end;
    }
    out
}

/// Whether an inline style hides the element (`display:none` or
/// `visibility:hidden`), case- and whitespace-insensitively.
fn style_hides(style: &str) -> bool {
    style.split(';').any(|declaration| {
        let Some((name, value)) = declaration.split_once(':') else {
            return false;
        };
        let name = name.trim();
        let value = value.trim();
        let lower = value.to_ascii_lowercase();
        let value = if lower.ends_with("!important") {
            value[..value.len() - 10].trim()
        } else {
            value
        };
        (name.eq_ignore_ascii_case("display") && value.eq_ignore_ascii_case("none"))
            || (name.eq_ignore_ascii_case("visibility") && value.eq_ignore_ascii_case("hidden"))
    })
}

fn skip_noise_element(html: &str, index: usize, name: &str) -> usize {
    if matches!(name, "script" | "style" | "textarea") {
        return find_raw_text_close(html, index, name).unwrap_or(html.len());
    }
    let mut depth = 1usize;
    let mut position = index;
    while position < html.len() {
        let Some(relative) = html[position..].find('<') else {
            return html.len();
        };
        let start = position + relative;
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                position = start + 1;
                continue;
            }
            TagEnd::Eof => return html.len(),
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            position = end;
            continue;
        }
        let Some(tag) = parse_tag_content(raw) else {
            position = start + 1;
            continue;
        };
        if tag.name == name && !tag.self_closing {
            if tag.closing {
                depth -= 1;
                if depth == 0 {
                    return end;
                }
            } else if !is_void_tag(&tag.name) {
                depth += 1;
            }
        }
        position = end;
    }
    html.len()
}

fn find_raw_text_close(html: &str, from: usize, name: &str) -> Option<usize> {
    let mut index = from;
    while index < html.len() {
        let relative = html[index..].find('<')?;
        let start = index + relative;
        if html.as_bytes().get(start + 1) == Some(&b'/') {
            let after = &html[start + 2..];
            let bytes = after.as_bytes();
            if bytes.len() >= name.len()
                && bytes[..name.len()].eq_ignore_ascii_case(name.as_bytes())
                && bytes
                    .get(name.len())
                    .is_none_or(|byte| *byte == b'>' || byte.is_ascii_whitespace() || *byte == b'/')
            {
                match find_tag_end(html, start) {
                    TagEnd::Found(end) => return Some(end),
                    TagEnd::NotATag => {}
                    TagEnd::Eof => return None,
                }
            }
        }
        index = start + 1;
    }
    None
}

fn extract_code_lang(attrs: &str) -> Option<String> {
    if let Some(lang) = extract_attr(attrs, "data-language")
        .or_else(|| extract_attr(attrs, "data-lang"))
    {
        let clean = sanitize_lang_tag(&lang);
        if !clean.is_empty() {
            return Some(clean);
        }
    }
    let class = extract_attr(attrs, "class")?;
    for token in class.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("language-")
            .or_else(|| lower.strip_prefix("lang-"))
        {
            let clean = sanitize_lang_tag(rest);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn sanitize_lang_tag(raw: &str) -> String {
    raw.trim()
        .chars()
        .take(24)
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '+' | '#' | '.'))
        .collect()
}

fn flush_pre_block(out: &mut String, pre_buf: &mut String, pre_lang: &mut Option<String>) {
    let lang = pre_lang.take().unwrap_or_default();
    let content = std::mem::take(pre_buf);
    let fence = if content.contains("```") {
        "````"
    } else {
        "```"
    };
    ensure_blank_line(out);
    out.push_str(fence);
    out.push_str(&lang);
    out.push('\n');
    out.push_str(&content);
    if !content.is_empty() && !content.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(fence);
    ensure_blank_line(out);
}

fn html_fragment_to_markdown(html: &str, base: &Url) -> String {
    let table_ranges = precompute_table_ranges(html);
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut pre_depth = 0usize;
    let mut pre_buf = String::new();
    let mut pre_lang: Option<String> = None;
    let mut in_code = false;
    let mut link_stack: Vec<(Option<String>, usize)> = Vec::new();
    let mut list_stack: Vec<Option<usize>> = Vec::new();

    while i < len {
        let tag_end = if bytes[i] == b'<' {
            match find_tag_end(html, i) {
                TagEnd::Found(end) => Some(end),
                TagEnd::NotATag => None,
                TagEnd::Eof => {
                    let decoded = html_escape::decode_html_entities(&html[i..]);
                    if pre_depth > 0 {
                        pre_buf.push_str(&decoded);
                    } else {
                        append_collapsed_whitespace(&mut out, &decoded);
                    }
                    break;
                }
            }
        } else {
            None
        };
        if let Some(tag_end) = tag_end {
            let raw_tag = &html[i + 1..tag_end - 1];
            let trimmed = raw_tag.trim();
            if trimmed.starts_with('!') || trimmed.starts_with('?') {
                i = tag_end;
                continue;
            }
            if let Some(tag) = parse_tag_content(raw_tag) {
                let tag_name = tag.name.as_str();
                if pre_depth > 0 {
                    match (tag.closing, tag_name) {
                        (false, "pre") if !tag.self_closing => {
                            pre_depth += 1;
                        }
                        (true, "pre") => {
                            pre_depth -= 1;
                            if pre_depth == 0 {
                                flush_pre_block(&mut out, &mut pre_buf, &mut pre_lang);
                            }
                        }
                        (false, "code") if pre_lang.is_none() => {
                            pre_lang = extract_code_lang(tag.attrs);
                        }
                        (false, "br") => {
                            pre_buf.push('\n');
                        }
                        (true, "div" | "p" | "li") => {
                            if !pre_buf.is_empty() && !pre_buf.ends_with('\n') {
                                pre_buf.push('\n');
                            }
                        }
                        _ => {}
                    }
                    i = tag_end;
                    continue;
                }
                if tag_name == "table"
                    && !tag.closing
                    && !tag.self_closing
                    && let Some(&(inner_start, inner_end, close_end)) = table_ranges.get(&tag_end)
                {
                    ensure_blank_line(&mut out);
                    let table = table_to_markdown(&html[inner_start..inner_end], base);
                    if !table.is_empty() {
                        out.push_str(&table);
                        ensure_blank_line(&mut out);
                    }
                    i = close_end;
                    continue;
                }
                match (tag.closing, tag_name) {
                    (false, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") => {
                        ensure_blank_line(&mut out);
                        let level = (tag_name.as_bytes()[1] - b'0') as usize;
                        for _ in 0..level {
                            out.push('#');
                        }
                        out.push(' ');
                    }
                    (true, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") => {
                        ensure_blank_line(&mut out);
                    }
                    (
                        false,
                        "p" | "div" | "section" | "article" | "header" | "footer" | "aside"
                        | "main" | "blockquote",
                    ) => {
                        ensure_blank_line(&mut out);
                        if tag_name == "blockquote" {
                            out.push_str("> ");
                        }
                    }
                    (
                        true,
                        "p" | "div" | "section" | "article" | "header" | "footer" | "aside"
                        | "main" | "blockquote",
                    ) => {
                        ensure_blank_line(&mut out);
                    }
                    (false, "br") => {
                        out.push('\n');
                    }
                    (false, "hr") => {
                        ensure_blank_line(&mut out);
                        out.push_str("---");
                        ensure_blank_line(&mut out);
                    }
                    (false, "pre") if !tag.self_closing => {
                        pre_depth = 1;
                        pre_buf.clear();
                        pre_lang = extract_code_lang(tag.attrs);
                    }
                    (false, "code") => {
                        out.push('`');
                        in_code = true;
                    }
                    (true, "code") => {
                        if in_code {
                            out.push('`');
                            in_code = false;
                        }
                    }
                    (false, "strong" | "b") => {
                        out.push_str("**");
                    }
                    (true, "strong" | "b") => {
                        out.push_str("**");
                    }
                    (false, "em" | "i") => {
                        out.push('*');
                    }
                    (true, "em" | "i") => {
                        out.push('*');
                    }
                    (false, "dl") => {
                        ensure_blank_line(&mut out);
                    }
                    (true, "dl") => {
                        ensure_blank_line(&mut out);
                    }
                    (false, "dt") => {
                        ensure_newline(&mut out);
                        out.push_str("**");
                    }
                    (true, "dt") => {
                        out.push_str("**");
                        ensure_newline(&mut out);
                    }
                    (false, "dd") => {
                        ensure_newline(&mut out);
                        out.push_str(": ");
                    }
                    (true, "dd") => {
                        ensure_newline(&mut out);
                    }
                    (false, "ul") => {
                        if list_stack.is_empty() {
                            ensure_blank_line(&mut out);
                        } else {
                            ensure_newline(&mut out);
                        }
                        list_stack.push(None);
                    }
                    (true, "ul") => {
                        list_stack.pop();
                        if list_stack.is_empty() {
                            ensure_blank_line(&mut out);
                        } else {
                            ensure_newline(&mut out);
                        }
                    }
                    (false, "ol") => {
                        if list_stack.is_empty() {
                            ensure_blank_line(&mut out);
                        } else {
                            ensure_newline(&mut out);
                        }
                        list_stack.push(Some(1));
                    }
                    (true, "ol") => {
                        list_stack.pop();
                        if list_stack.is_empty() {
                            ensure_blank_line(&mut out);
                        } else {
                            ensure_newline(&mut out);
                        }
                    }
                    (false, "li") => {
                        ensure_newline(&mut out);
                        let depth = list_stack.len().saturating_sub(1).min(4);
                        for _ in 0..depth {
                            out.push_str("  ");
                        }
                        if let Some(Some(counter)) = list_stack.last_mut() {
                            out.push_str(&format!("{counter}. "));
                            *counter += 1;
                        } else {
                            out.push_str("* ");
                        }
                    }
                    (true, "li") => {
                        ensure_newline(&mut out);
                    }
                    (false, "a") if !tag.self_closing => {
                        let resolved = extract_attr(tag.attrs, "href").and_then(|href| {
                            let mut target = base.join(&href).ok()?;
                            if matches!(target.scheme(), "http" | "https")
                                && target.username().is_empty()
                                && target.password().is_none()
                            {
                                strip_tracking_params(&mut target);
                                Some(target.to_string())
                            } else {
                                None
                            }
                        });
                        let marker = out.len();
                        if resolved.is_some() {
                            out.push('[');
                        }
                        link_stack.push((resolved, marker));
                    }
                    (true, "a") => {
                        if let Some((Some(href), marker)) = link_stack.pop()
                            && out.len() > marker
                        {
                            let text = &out[marker + 1..];
                            let trimmed = text.trim();
                            if trimmed.is_empty() || is_anchor_decoration(trimmed) {
                                out.truncate(marker);
                            } else if same_link_text(trimmed, &href) {
                                out.truncate(marker);
                                out.push_str(&href);
                            } else {
                                out.push_str(&format!("]({href})"));
                            }
                        }
                    }
                    _ => {}
                }
                i = tag_end;
                continue;
            }
        }
        // The text branch can be reached with the current byte `<` when no `>` follows or the
        // candidate tag name is invalid; skip that one byte so a literal `<` makes progress.
        let from = if bytes[i] == b'<' { i + 1 } else { i };
        let next_tag = html[from..].find('<').map(|rel| from + rel).unwrap_or(len);
        let text_slice = &html[i..next_tag];
        let decoded = html_escape::decode_html_entities(text_slice);
        if pre_depth > 0 {
            pre_buf.push_str(&decoded);
        } else {
            append_collapsed_whitespace(&mut out, &decoded);
        }
        i = next_tag;
    }

    if pre_depth > 0 {
        flush_pre_block(&mut out, &mut pre_buf, &mut pre_lang);
    }

    normalize_markdown(&out)
}

fn strip_tracking_params(url: &mut Url) {
    if !url.query_pairs().any(|(name, _)| is_tracking_param(&name)) {
        return;
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| !is_tracking_param(name))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(kept)
            .finish();
        url.set_query(Some(&query));
    }
}

fn is_tracking_param(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("utm_")
        || matches!(
            name.as_str(),
            "fbclid" | "gclid" | "mc_cid" | "mc_eid" | "ref_src"
        )
}

fn precompute_table_ranges(html: &str) -> HashMap<usize, (usize, usize, usize)> {
    let mut ranges = HashMap::new();
    let mut table_stack: Vec<usize> = Vec::new();
    let mut pre_depth = 0usize;
    let mut index = 0usize;
    while index < html.len() {
        let Some(relative) = html[index..].find('<') else {
            break;
        };
        let start = index + relative;
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                index = start + 1;
                continue;
            }
            TagEnd::Eof => break,
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            index = end;
            continue;
        }
        let Some(tag) = parse_tag_content(raw) else {
            index = start + 1;
            continue;
        };
        if table_stack.is_empty() {
            if pre_depth > 0 {
                match (tag.closing, tag.name.as_str()) {
                    (false, "pre") if !tag.self_closing => pre_depth += 1,
                    (true, "pre") => pre_depth -= 1,
                    _ => {}
                }
                index = end;
                continue;
            }
            if tag.name == "pre" && !tag.closing && !tag.self_closing {
                pre_depth = 1;
                index = end;
                continue;
            }
        }
        if tag.name == "table" && !tag.self_closing {
            if tag.closing {
                if let Some(open_end) = table_stack.pop() {
                    ranges.insert(open_end, (open_end, start, end));
                }
            } else {
                table_stack.push(end);
            }
        }
        index = end;
    }
    ranges
}

fn cell_range(html: &str, from: usize) -> (usize, usize, usize) {
    let mut table_depth = 0usize;
    let mut index = from;
    while index < html.len() {
        let Some(relative) = html[index..].find('<') else {
            return (from, html.len(), html.len());
        };
        let start = index + relative;
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                index = start + 1;
                continue;
            }
            TagEnd::Eof => return (from, html.len(), html.len()),
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            index = end;
            continue;
        }
        let Some(tag) = parse_tag_content(raw) else {
            index = start + 1;
            continue;
        };
        if tag.name == "table" && !tag.self_closing {
            if tag.closing {
                table_depth = table_depth.saturating_sub(1);
            } else if !is_void_tag(&tag.name) {
                table_depth += 1;
            }
        } else if table_depth == 0 {
            match (tag.closing, tag.name.as_str()) {
                (true, "td" | "th") => return (from, start, end),
                (false, "td" | "th" | "tr") | (true, "tr" | "thead" | "tbody" | "tfoot") => {
                    return (from, start, start);
                }
                _ => {}
            }
        }
        index = end;
    }
    (from, html.len(), html.len())
}

fn table_to_markdown(html: &str, base: &Url) -> String {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut index = 0;
    while index < html.len() {
        let Some(relative) = html[index..].find('<') else {
            break;
        };
        let start = index + relative;
        let end = match find_tag_end(html, start) {
            TagEnd::Found(end) => end,
            TagEnd::NotATag => {
                index = start + 1;
                continue;
            }
            TagEnd::Eof => break,
        };
        let raw = &html[start + 1..end - 1];
        let trimmed = raw.trim();
        if trimmed.starts_with('!') || trimmed.starts_with('?') {
            index = end;
            continue;
        }
        let Some(tag) = parse_tag_content(raw) else {
            index = start + 1;
            continue;
        };
        match (tag.closing, tag.name.as_str()) {
            (false, "tr") | (true, "tr") => {
                if !current.is_empty() {
                    rows.push(std::mem::take(&mut current));
                }
                index = end;
            }
            (false, "td" | "th") => {
                if tag.self_closing {
                    current.push(String::new());
                    index = end;
                    continue;
                }
                let (inner_start, inner_end, next) = cell_range(html, end);
                current.push(table_cell_text(&html[inner_start..inner_end], base));
                index = next;
            }
            _ => {
                index = end;
            }
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return String::new();
    }
    let render = |cells: &[String]| {
        let mut line = String::from("|");
        for column in 0..columns {
            line.push(' ');
            if let Some(cell) = cells.get(column) {
                line.push_str(cell);
            }
            line.push_str(" |");
        }
        line
    };
    let mut lines = Vec::with_capacity(rows.len() + 1);
    lines.push(render(&rows[0]));
    let mut separator = String::from("|");
    for _ in 0..columns {
        separator.push_str(" --- |");
    }
    lines.push(separator);
    for row in rows.iter().skip(1) {
        lines.push(render(row));
    }
    lines.join("\n")
}

fn table_cell_text(html: &str, base: &Url) -> String {
    let mut text = String::new();
    let mut index = 0;
    let mut in_code = false;
    let mut link_stack: Vec<(Option<String>, usize)> = Vec::new();
    while index < html.len() {
        if html.as_bytes()[index] == b'<' {
            let end = match find_tag_end(html, index) {
                TagEnd::Found(end) => end,
                TagEnd::NotATag => {
                    text.push('<');
                    index += 1;
                    continue;
                }
                TagEnd::Eof => {
                    text.push_str(&html_escape::decode_html_entities(&html[index..]));
                    break;
                }
            };
            let raw = &html[index + 1..end - 1];
            if let Some(tag) = parse_tag_content(raw) {
                match (tag.closing, tag.name.as_str()) {
                    (false, "br" | "p" | "div" | "li" | "tr" | "td" | "th") => {
                        text.push(' ');
                    }
                    (false, "code") if !tag.self_closing => {
                        text.push('`');
                        in_code = true;
                    }
                    (true, "code") if in_code => {
                        text.push('`');
                        in_code = false;
                    }
                    (false, "a") if !tag.self_closing => {
                        let resolved = extract_attr(tag.attrs, "href").and_then(|href| {
                            let mut target = base.join(&href).ok()?;
                            if matches!(target.scheme(), "http" | "https")
                                && target.username().is_empty()
                                && target.password().is_none()
                            {
                                strip_tracking_params(&mut target);
                                let s = target.to_string();
                                (s.len() <= 140).then_some(s)
                            } else {
                                None
                            }
                        });
                        let marker = text.len();
                        if resolved.is_some() {
                            text.push('[');
                        }
                        link_stack.push((resolved, marker));
                    }
                    (true, "a") => {
                        if let Some((Some(href), marker)) = link_stack.pop()
                            && text.len() > marker
                        {
                            let label = text[marker + 1..].trim();
                            if label.is_empty() || is_anchor_decoration(label) {
                                text.truncate(marker);
                            } else if same_link_text(label, &href) {
                                text.truncate(marker);
                                text.push_str(&href);
                            } else {
                                text.push_str(&format!("]({href})"));
                            }
                        }
                    }
                    _ => {}
                }
                index = end;
                continue;
            }
            let trimmed = raw.trim();
            if trimmed.starts_with('!') || trimmed.starts_with('?') {
                index = end;
                continue;
            }
            text.push('<');
            index += 1;
            continue;
        }
        let next = html[index..]
            .find('<')
            .map(|relative| index + relative)
            .unwrap_or(html.len());
        let decoded = html_escape::decode_html_entities(&html[index..next]);
        text.push_str(&decoded);
        index = next;
    }
    let mut collapsed = String::with_capacity(text.len());
    let mut prev_space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            if !prev_space && !collapsed.is_empty() {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(character);
            prev_space = false;
        }
    }
    collapsed.trim().replace('|', "\\|")
}

fn extract_attr(tag_body: &str, attr_name: &str) -> Option<String> {
    let bytes = tag_body.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        if bytes[index] == b'/' {
            index += 1;
            continue;
        }
        let name_start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && !matches!(bytes[index], b'=' | b'/' | b'>')
        {
            index += 1;
        }
        if index == name_start {
            index += 1;
            continue;
        }
        let name = &tag_body[name_start..index];
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let value = match bytes[index] {
            b'"' | b'\'' => {
                let quote = bytes[index];
                index += 1;
                let value_start = index;
                while index < bytes.len() && bytes[index] != quote {
                    index += 1;
                }
                let value = &tag_body[value_start..index];
                if index < bytes.len() {
                    index += 1;
                }
                value
            }
            _ => {
                let value_start = index;
                while index < bytes.len()
                    && !bytes[index].is_ascii_whitespace()
                    && bytes[index] != b'>'
                {
                    index += 1;
                }
                &tag_body[value_start..index]
            }
        };
        if name.eq_ignore_ascii_case(attr_name) {
            return Some(html_escape::decode_html_entities(value).into_owned());
        }
    }
    None
}

fn has_attr(tag_body: &str, attr_name: &str) -> bool {
    let bytes = tag_body.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        if bytes[index] == b'/' {
            index += 1;
            continue;
        }
        let name_start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && !matches!(bytes[index], b'=' | b'/' | b'>')
        {
            index += 1;
        }
        if index == name_start {
            index += 1;
            continue;
        }
        let name = &tag_body[name_start..index];
        let matched = name.eq_ignore_ascii_case(attr_name);
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index < bytes.len() && bytes[index] == b'=' {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index < bytes.len() {
                match bytes[index] {
                    b'"' | b'\'' => {
                        let quote = bytes[index];
                        index += 1;
                        while index < bytes.len() && bytes[index] != quote {
                            index += 1;
                        }
                        if index < bytes.len() {
                            index += 1;
                        }
                    }
                    _ => {
                        while index < bytes.len()
                            && !bytes[index].is_ascii_whitespace()
                            && bytes[index] != b'>'
                        {
                            index += 1;
                        }
                    }
                }
            }
        }
        if matched {
            return true;
        }
    }
    false
}

fn is_anchor_decoration(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| matches!(ch, '#' | '¶' | '§' | '🔗'))
}

fn same_link_text(text: &str, href: &str) -> bool {
    text == href || text.trim_end_matches('/') == href.trim_end_matches('/')
}

fn ensure_newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    while out.ends_with(' ') || out.ends_with('\t') {
        out.pop();
    }
    if out.is_empty() {
        return;
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn append_collapsed_whitespace(out: &mut String, text: &str) {
    let mut prev_space = out.is_empty() || out.ends_with([' ', '\n']);
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
}

fn normalize_markdown(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(line);
        }
    }
    while lines.last() == Some(&"") {
        lines.pop();
    }
    lines.join("\n")
}

fn comment_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}

fn tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<[^>]*>").unwrap())
}

fn meta_charset_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)<meta\b[^>]*\bcharset\s*=\s*["']?([^\s;"'/>]+)"#).unwrap())
}
