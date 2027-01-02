//! Masks secrets in text that leaves the conversation, such as saved
//! memories and pushed summaries. The Web workspace masks what it shows by
//! the same rules (`web/src/secret-mask.ts`). Design:
//! `docs/design/plugins/Memory.md` §6.

use regex::{Captures, Regex};
use std::sync::LazyLock;

/// Characters a masked secret keeps when it has at least `SHOWN * 2`.
const SHOWN: usize = 8;

/// A pattern and the capture group that is the secret.
struct Rule {
    regex: Regex,
    group: usize,
    assignment: bool,
}

fn rule(pattern: &str, group: usize) -> Rule {
    Rule {
        regex: Regex::new(pattern).expect("valid secret pattern"),
        group,
        assignment: false,
    }
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        rule(
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----([\s\S]*?)(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
            1,
        ),
        rule(r"(?-u:\b)sk-[A-Za-z0-9_-]{16,}", 0),
        rule(r"(?-u:\b)[sr]k_(?:live|test)_[A-Za-z0-9]{16,}", 0),
        rule(r"(?-u:\b)gh[pousr]_[A-Za-z0-9]{20,}", 0),
        rule(r"(?-u:\b)github_pat_[A-Za-z0-9_]{20,}", 0),
        rule(r"(?-u:\b)glpat-[A-Za-z0-9_-]{20,}", 0),
        rule(r"(?-u:\b)(?:hf|npm|gsk)_[A-Za-z0-9]{20,}", 0),
        rule(r"(?-u:\b)(?:pypi|pplx|tvly)-[A-Za-z0-9_-]{20,}", 0),
        rule(r"(?-u:\b)(?:AKIA|ASIA)[A-Z0-9]{16}(?-u:\b)", 0),
        rule(r"(?-u:\b)xox[abposr]-[A-Za-z0-9-]{10,}", 0),
        rule(r"(?-u:\b)AIza[A-Za-z0-9_-]{35}", 0),
        rule(
            r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
            0,
        ),
        rule(r"(?i)(?-u:\b)bearer\s+([A-Za-z0-9._~+/-]{16,}=*)", 1),
        rule(
            r"(?-u:\b)[A-Za-z][A-Za-z0-9+.-]*://[^\s:/@]+:([^\s@/]+)@",
            1,
        ),
        Rule {
            assignment: true,
            ..rule(
                r#"(?i)(?-u:\b)[A-Za-z0-9_.-]*?(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credentials?)[A-Za-z0-9_-]*["']?\s*(?::=|[:=])\s*(["'`]?)([^\s"'`,;&<>(){}\[\]]+)"#,
                2,
            )
        },
    ]
});

/// `text` with each secret masked: keys and tokens of known formats, values
/// assigned to names such as `password`, `token` or `api_key`, passwords in
/// URLs and private key blocks. A secret of at least 16 characters keeps its
/// first 8; every other character but whitespace becomes `*`.
pub fn mask_secrets(text: &str) -> String {
    replace(text, false, mask)
}

/// `text` with each secret replaced by `******` whole, for text sent off this
/// computer: the same secrets, and any assigned value of 4 or more characters.
pub fn hide_secrets(text: &str) -> String {
    replace(text, true, |_, into| into.push_str("******"))
}

fn replace(text: &str, strict: bool, cover: fn(&str, &mut String)) -> String {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for rule in RULES.iter() {
        for captures in rule.regex.captures_iter(text) {
            let Some(secret) = captures.get(rule.group) else {
                continue;
            };
            if secret.is_empty() || (rule.assignment && !assigned(text, &captures, strict)) {
                continue;
            }
            found.push((secret.start(), secret.end()));
        }
    }
    if found.is_empty() {
        return text.to_owned();
    }
    found.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(found.len());
    for (start, end) in found {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut covered = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end) in merged {
        covered.push_str(&text[at..start]);
        cover(&text[start..end], &mut covered);
        at = end;
    }
    covered.push_str(&text[at..]);
    covered
}

/// Whether an assignment's value looks like a secret rather than code: not a
/// reference or a path; `strict`, 4 or more characters; quoted, with a digit
/// or at least 12 characters; unquoted, with a letter and a digit and no `.`.
fn assigned(text: &str, captures: &Captures<'_>, strict: bool) -> bool {
    let (Some(quote), Some(value)) = (captures.get(1), captures.get(2)) else {
        return false;
    };
    let value_text = value.as_str();
    if value_text.starts_with(['$', '%', '/', '~', '.', '@']) {
        return false;
    }
    let length = value_text.chars().count();
    if strict {
        return length >= 4;
    }
    let digit = value_text.chars().any(|c| c.is_ascii_digit());
    if quote.is_empty() {
        return length >= 6
            && digit
            && value_text.chars().any(|c| c.is_ascii_alphabetic())
            && !value_text.contains('.');
    }
    text[value.end()..].starts_with(quote.as_str()) && ((digit && length >= 6) || length >= 12)
}

fn mask(secret: &str, into: &mut String) {
    let shown = if secret.chars().filter(|c| !c.is_whitespace()).count() >= SHOWN * 2 {
        SHOWN
    } else {
        0
    };
    let mut kept = 0;
    for c in secret.chars() {
        if c.is_whitespace() {
            into.push(c);
        } else if kept < shown {
            kept += 1;
            into.push(c);
        } else {
            into.push('*');
        }
    }
}
