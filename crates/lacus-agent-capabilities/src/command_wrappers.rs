//! The wrappers a command rule sees through ([ADR
//! 025](../../../docs/adr/025-command-rules-see-compound-commands.md)):
//! programs that run the rest of their words as a command. An allow rule sees
//! through the few that only bound, time or prioritize the command; a deny rule
//! sees through any of them, through environment assignments and through a
//! program named by its path, since a deny should match more rather than less.

/// Variables an allow rule may see set before a command: none of them makes a
/// program run other code.
const SAFE_VARIABLES: [&str; 12] = [
    "CI",
    "DEBUG",
    "FORCE_COLOR",
    "LANG",
    "LC_ALL",
    "NODE_ENV",
    "NO_COLOR",
    "PYTHONUNBUFFERED",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "TERM",
    "TZ",
];

/// Programs that run the rest of their words as a command, as a deny rule
/// reads them.
const WRAPPERS: [&str; 30] = [
    "arch",
    "bash",
    "builtin",
    "caffeinate",
    "chrt",
    "command",
    "dash",
    "doas",
    "env",
    "eval",
    "exec",
    "flock",
    "ionice",
    "ksh",
    "nice",
    "nohup",
    "runuser",
    "script",
    "setsid",
    "sh",
    "stdbuf",
    "su",
    "sudo",
    "taskset",
    "time",
    "timeout",
    "unbuffer",
    "watch",
    "xargs",
    "zsh",
];

/// `words` with the wrappers an allow rule sees through taken off its front,
/// as often as they appear: `NAME=value` of a variable in [`SAFE_VARIABLES`],
/// `timeout` with its options and duration, `time` or `time -p`, `nice` alone
/// or with `-n N`, `-N` or `--adjustment=N`, `nohup`, `stdbuf` with its `-i`,
/// `-o` or `-e` modes, and a bare `command`. A wrapper written any other way,
/// or one with no command after it, is kept, so the rule does not match.
pub fn unwrapped(words: &[String]) -> &[String] {
    let mut rest = words;
    while let Some(stripped) = strip(rest) {
        rest = stripped;
    }
    rest
}

/// The word lists a deny rule is tried against for one segment's `words`, as
/// written by whitespace: the words themselves; the words with `'` and `"`
/// removed; past any leading `NAME=value` words, those with the program named
/// by its last path component; and, when that program is one of [`WRAPPERS`],
/// every later run of words, its first also named by its last path component.
/// It is over-inclusive on purpose: `timeout 5 echo git push` is also tried as
/// `git push`, and a deny fails closed.
pub fn deny_candidates(words: &[&str]) -> Vec<Vec<String>> {
    let mut candidates = Vec::new();
    candidates.push(words.iter().map(|word| (*word).to_owned()).collect());
    let unquoted: Vec<String> = words
        .iter()
        .map(|word| unquote_deny_word(word))
        .filter(|word| !word.is_empty())
        .collect();
    candidates.push(unquoted.clone());
    let mut start = 0;
    loop {
        while unquoted.get(start).is_some_and(|word| is_assignment(word)) {
            start += 1;
        }
        if unquoted
            .get(start)
            .is_some_and(|word| PREFIX_KEYWORDS.contains(&word.as_str()))
        {
            start += 1;
            continue;
        }
        break;
    }
    let Some(first) = unquoted.get(start) else {
        return candidates;
    };
    let rest = &unquoted[start..];
    candidates.push(named(rest));
    let program = first.rsplit('/').next().unwrap_or("");
    if WRAPPERS.contains(&program) {
        candidates.extend((1..rest.len()).map(|index| named(&rest[index..])));
    }
    candidates
}

/// POSIX shell prefix and control keywords that may stand before a command.
const PREFIX_KEYWORDS: [&str; 11] = [
    "!", "{", "}", "if", "then", "else", "elif", "do", "while", "until", "coproc",
];

/// `words` after the `count` words of a wrapper, when it leaves a command.
fn tail(words: &[String], count: usize) -> Option<&[String]> {
    let rest = words.get(count..)?;
    (!rest.first()?.starts_with('-')).then_some(rest)
}

/// The words after one wrapper at the front of `words`, if there is one.
fn strip(words: &[String]) -> Option<&[String]> {
    let first = words.first()?;
    if let Some((name, _)) = first.split_once('=') {
        if !SAFE_VARIABLES.contains(&name) {
            return None;
        }
        return tail(words, 1);
    }
    match first.as_str() {
        "nohup" | "command" => tail(words, 1),
        "time" => {
            let count = if words.get(1).is_some_and(|word| word == "-p") {
                2
            } else {
                1
            };
            tail(words, count)
        }
        "nice" => {
            let count = match words.get(1).map(String::as_str) {
                Some("-n") if words.get(2).is_some_and(|word| integer(word)) => 3,
                Some(option) if adjustment(option) => 2,
                _ => 1,
            };
            tail(words, count)
        }
        "timeout" => timeout(words),
        "stdbuf" => stdbuf(words),
        _ => None,
    }
}

/// `timeout` with its options and duration taken off.
fn timeout(words: &[String]) -> Option<&[String]> {
    let mut index = 1;
    while let Some(option) = words.get(index) {
        match option.as_str() {
            "--preserve-status" | "--foreground" | "-v" | "--verbose" => index += 1,
            "-s" | "-k" => index += 2,
            option if option.starts_with("-s") && option.len() > 2 => index += 1,
            option if option.starts_with("-k") && option.len() > 2 => index += 1,
            option if option.starts_with("--signal=") || option.starts_with("--kill-after=") => {
                index += 1;
            }
            _ => break,
        }
    }
    if !words.get(index).is_some_and(|word| duration(word)) {
        return None;
    }
    tail(words, index + 1)
}

/// `stdbuf` with its options taken off; at least one option is required.
fn stdbuf(words: &[String]) -> Option<&[String]> {
    let mut index = 1;
    while let Some(option) = words.get(index) {
        match option.as_str() {
            "-i" | "-o" | "-e" => index += 2,
            option if option.starts_with("-i") && option.len() > 2 => index += 1,
            option if option.starts_with("-o") && option.len() > 2 => index += 1,
            option if option.starts_with("-e") && option.len() > 2 => index += 1,
            option
                if option.starts_with("--input=")
                    || option.starts_with("--output=")
                    || option.starts_with("--error=") =>
            {
                index += 1;
            }
            _ => break,
        }
    }
    if index == 1 {
        return None;
    }
    tail(words, index)
}

/// Whether `word` is an integer that may start with `-`.
fn integer(word: &str) -> bool {
    let digits = word.strip_prefix('-').unwrap_or(word);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `word` is `-N` or `--adjustment=N`, as `nice` takes its adjustment.
fn adjustment(word: &str) -> bool {
    word.strip_prefix("--adjustment=").is_some_and(integer)
        || word.strip_prefix('-').is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Whether `word` is a duration `timeout` takes: digits, an optional fraction
/// and an optional unit.
fn duration(word: &str) -> bool {
    let bytes = word.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut index = 1;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let digits = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == digits {
            return false;
        }
    }
    match bytes.get(index) {
        None => true,
        Some(b's' | b'm' | b'h' | b'd') => index + 1 == bytes.len(),
        Some(_) => false,
    }
}

/// `words` with its first word reduced to its last path component.
fn named(words: &[String]) -> Vec<String> {
    let mut named = Vec::with_capacity(words.len());
    if let Some((first, rest)) = words.split_first() {
        named.push(first.rsplit('/').next().unwrap_or("").to_owned());
        named.extend(rest.iter().cloned());
    }
    named
}

/// Unquotes one shell word for deny-rule matching, decoding ANSI-C `$'...'`
/// escapes (including `\xHH`, `\uHHHH`, `\UHHHHHHHH`, and octal sequences) in
/// addition to stripping `'`, `"`, and `\`.
fn unquote_deny_word(word: &str) -> String {
    let bytes = word.as_bytes();
    let mut out = String::with_capacity(word.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\'' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    match bytes[i] {
                        b'\\' => {
                            out.push('\\');
                            i += 1;
                        }
                        b'\'' => {
                            out.push('\'');
                            i += 1;
                        }
                        b'"' => {
                            out.push('"');
                            i += 1;
                        }
                        b'n' => {
                            out.push('\n');
                            i += 1;
                        }
                        b'r' => {
                            out.push('\r');
                            i += 1;
                        }
                        b't' => {
                            out.push('\t');
                            i += 1;
                        }
                        b'a' => {
                            out.push('\x07');
                            i += 1;
                        }
                        b'b' => {
                            out.push('\x08');
                            i += 1;
                        }
                        b'e' | b'E' => {
                            out.push('\x1b');
                            i += 1;
                        }
                        b'f' => {
                            out.push('\x0c');
                            i += 1;
                        }
                        b'v' => {
                            out.push('\x0b');
                            i += 1;
                        }
                        b'x' => {
                            i += 1;
                            let start = i;
                            let mut val = 0u32;
                            while i < bytes.len() && i - start < 2 {
                                let Some(d) = (bytes[i] as char).to_digit(16) else {
                                    break;
                                };
                                val = val * 16 + d;
                                i += 1;
                            }
                            if i > start
                                && let Some(ch) = char::from_u32(val)
                            {
                                out.push(ch);
                            }
                        }
                        b'u' | b'U' => {
                            let max_digits = if bytes[i] == b'u' { 4 } else { 8 };
                            i += 1;
                            let start = i;
                            let mut val = 0u32;
                            while i < bytes.len() && i - start < max_digits {
                                let Some(d) = (bytes[i] as char).to_digit(16) else {
                                    break;
                                };
                                val = val * 16 + d;
                                i += 1;
                            }
                            if i > start
                                && let Some(ch) = char::from_u32(val)
                            {
                                out.push(ch);
                            }
                        }
                        b'0'..=b'7' => {
                            let start = i;
                            let mut val = 0u32;
                            while i < bytes.len()
                                && i - start < 3
                                && (b'0'..=b'7').contains(&bytes[i])
                            {
                                val = val * 8 + u32::from(bytes[i] - b'0');
                                i += 1;
                            }
                            if let Some(ch) = char::from_u32(val & 0xff) {
                                out.push(ch);
                            }
                        }
                        _ => {
                            if let Some(ch) = word[i..].chars().next() {
                                out.push(ch);
                                i += ch.len_utf8();
                            } else {
                                i += 1;
                            }
                        }
                    }
                } else if let Some(ch) = word[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                } else {
                    i += 1;
                }
            }
            if i < bytes.len() && bytes[i] == b'\'' {
                i += 1;
            }
            continue;
        }
        let Some(ch) = word[i..].chars().next() else {
            break;
        };
        if !matches!(ch, '\'' | '"' | '\\') {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

/// Whether `word` is a shell variable assignment: `NAME=value` with a valid
/// name.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
