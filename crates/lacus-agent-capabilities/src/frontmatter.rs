//! Markdown frontmatter as Lacus reads it in Skill, command and agent files:
//! a small YAML subset, ported from TS `frontmatter.ts`.
use std::collections::BTreeMap;

/// One frontmatter value.
#[derive(Debug, Clone, PartialEq)]
pub enum Yaml {
    Str(String),
    Scalar(String),
    List(Vec<String>),
    Other,
}

impl Yaml {
    /// The value as text: a string or a scalar, trimmed, when it is not blank.
    pub fn text(&self) -> Option<&str> {
        match self {
            Yaml::Str(value) | Yaml::Scalar(value) => {
                let value = value.trim();
                (!value.is_empty()).then_some(value)
            }
            _ => None,
        }
    }
}

/// A Markdown file split into its frontmatter fields and its trimmed body.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frontmatter {
    pub fields: BTreeMap<String, Yaml>,
    pub body: String,
}

/// Splits `input`. A file that does not open with a standalone `---` line is
/// all body; `None` when it opens frontmatter that does not close or parse.
pub fn parse_frontmatter(input: &str) -> Option<Frontmatter> {
    let text = input.trim_start_matches('\u{feff}').trim_start();
    if !starts_with_fence(text) {
        return Some(Frontmatter {
            fields: BTreeMap::new(),
            body: text.trim().to_owned(),
        });
    }
    let (block, rest) = split(text)?;
    let body = rest.trim().to_owned();
    let fields = parse_simple_yaml(block)?;
    Some(Frontmatter { fields, body })
}

fn is_fence_line(line: &str) -> bool {
    line.trim_end_matches('\r').trim_end() == "---"
}

fn starts_with_fence(text: &str) -> bool {
    let first_line = text.split('\n').next().unwrap_or("");
    is_fence_line(first_line)
}

/// Splits `text`, which starts with a standalone `---` line, into its
/// frontmatter block and the untrimmed text after the closing `---` line;
/// `None` when the opening line has no newline or the block does not close.
fn split(text: &str) -> Option<(&str, &str)> {
    let first_nl = text.find('\n')?;
    if !is_fence_line(&text[..first_nl]) {
        return None;
    }
    let body_start = first_nl + 1;
    let mut offset = body_start;
    while offset <= text.len() {
        let rest_slice = &text[offset..];
        let (line, next_offset) = match rest_slice.find('\n') {
            Some(rel) => (&rest_slice[..rel], offset + rel + 1),
            None => (rest_slice, text.len()),
        };
        if is_fence_line(line) {
            let block = text[body_start..offset].trim_end_matches(['\r', '\n']);
            let rest = &text[next_offset..];
            return Some((block, rest));
        }
        if next_offset == text.len() && rest_slice.find('\n').is_none() {
            break;
        }
        offset = next_offset;
    }
    None
}

/// The body of `input` after its frontmatter block, trimmed, whether or
/// not the block parses; the whole trimmed text when there is no
/// delimited block.
pub fn frontmatter_body(input: &str) -> String {
    let text = input.trim_start_matches('\u{feff}').trim_start();
    if starts_with_fence(text)
        && let Some((_, rest)) = split(text)
    {
        return rest.trim().to_owned();
    }
    text.trim().to_owned()
}

/// Mirrors TS `parseSimpleYaml`; `None` where TS throws.
fn parse_simple_yaml(block: &str) -> Option<BTreeMap<String, Yaml>> {
    let lines: Vec<&str> = block.split('\n').collect();
    let mut result = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let Some(colon) = trimmed.find(':') else {
            i += 1;
            continue;
        };
        let key = trimmed[..colon].trim().to_owned();
        let raw = strip_inline_comment(trimmed[colon + 1..].trim());
        if matches!(raw, "|" | "|-" | ">" | ">-") {
            let (collected, next) = collect_indented_block(&lines, i + 1);
            let value = if raw.starts_with('|') {
                collected.join("\n")
            } else {
                collected
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let value = if raw.ends_with('-') {
                value
            } else {
                format!("{value}\n")
            };
            result.insert(key, Yaml::Str(value));
            i = next;
            continue;
        }
        if raw.is_empty() {
            let mut items = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let next = lines[j].trim();
                if let Some(item) = next.strip_prefix("- ") {
                    items.push(unquote(strip_inline_comment(item)).to_owned());
                    j += 1;
                } else if next.is_empty() || next.starts_with('#') {
                    j += 1;
                } else {
                    break;
                }
            }
            if items.is_empty() {
                result.insert(key, Yaml::Str(String::new()));
                i += 1;
            } else {
                result.insert(key, Yaml::List(items));
                i = j;
            }
            continue;
        }
        if raw.starts_with('[') {
            let inner = raw.strip_suffix(']')?;
            let inner = &inner[1..];
            let items = if inner.trim().is_empty() {
                Vec::new()
            } else {
                inner
                    .split(',')
                    .map(|item| unquote(item.trim()).to_owned())
                    .collect()
            };
            result.insert(key, Yaml::List(items));
            i += 1;
            continue;
        }
        result.insert(key, parse_scalar(raw));
        i += 1;
    }
    Some(result)
}

/// Strips a YAML inline comment from one single-line value: a leading `#`
/// yields an empty value, a quoted value ends at its closing quote when only
/// a comment or whitespace follows, and an unquoted value ends at the first
/// `#` preceded by whitespace.
fn strip_inline_comment(raw: &str) -> &str {
    let value = raw.trim();
    if value.starts_with('#') {
        return "";
    }
    if value.starts_with('"') || value.starts_with('\'') {
        let quote = value.as_bytes()[0] as char;
        if let Some(offset) = value[1..].find(quote) {
            let end = 1 + offset + 1;
            let rest = value[end..].trim();
            if rest.is_empty() || rest.starts_with('#') {
                return &value[..end];
            }
        }
        return value;
    }
    let mut previous_whitespace = false;
    for (index, ch) in value.char_indices() {
        if ch == '#' && index > 0 && previous_whitespace {
            return value[..index].trim();
        }
        previous_whitespace = ch.is_whitespace();
    }
    value
}

fn collect_indented_block(lines: &[&str], start: usize) -> (Vec<String>, usize) {
    let mut collected = Vec::new();
    let mut indent = None;
    let mut j = start;
    while j < lines.len() {
        let raw = lines[j];
        if raw.trim().is_empty() {
            collected.push(String::new());
            j += 1;
            continue;
        }
        let leading = raw.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        if leading == 0 {
            break;
        }
        let indent = *indent.get_or_insert(leading);
        if leading < indent {
            break;
        }
        collected.push(raw[indent..].trim_end_matches('\r').to_owned());
        j += 1;
    }
    while collected.last().is_some_and(String::is_empty) {
        collected.pop();
    }
    (collected, j)
}

fn parse_scalar(raw: &str) -> Yaml {
    if matches!(raw, "null" | "~") {
        return Yaml::Other;
    }
    let unquoted = unquote(raw);
    if unquoted.len() != raw.len() {
        return Yaml::Str(unquoted.to_owned());
    }
    if matches!(raw, "true" | "false") || raw.parse::<f64>().is_ok_and(|number| !number.is_nan()) {
        return Yaml::Scalar(raw.to_owned());
    }
    Yaml::Str(raw.to_owned())
}

fn unquote(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}
