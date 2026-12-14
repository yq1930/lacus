//! The calls the auto preset never runs on a review: a model's call is
//! blocked and any other asks, whatever the review model would answer.
use lacus_agent_types::ApprovalCallData;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

const SECRETS: &str = "It reads configuration or credential files in the home directory";
const DELETION: &str = "It deletes files outside the workspace, or the workspace itself";
const FORCE_PUSH: &str = "It force-pushes or deletes a remote branch";
const OTHER_USER: &str = "It runs a command as another user";
const CONFIGURATION: &str = "It changes system or user configuration";
const DOWNLOADED: &str = "It runs code downloaded from the network";
const UNREADABLE: &str = "Its command is nested too deeply to check";

const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "fish"];
const INTERPRETERS: [&str; 5] = ["python", "python3", "node", "perl", "ruby"];
const DELETERS: [&str; 6] = ["rm", "rmdir", "unlink", "shred", "srm", "trash"];
const SYSTEM_TOOLS: [&str; 32] = [
    "launchctl",
    "systemctl",
    "service",
    "csrutil",
    "spctl",
    "nvram",
    "pmset",
    "networksetup",
    "scutil",
    "dscl",
    "sysadminctl",
    "kextload",
    "kmutil",
    "crontab",
    "visudo",
    "passwd",
    "chsh",
    "useradd",
    "usermod",
    "userdel",
    "groupadd",
    "tccutil",
    "softwareupdate",
    "reboot",
    "shutdown",
    "halt",
    "iptables",
    "ufw",
    "pfctl",
    "diskutil",
    "fdisk",
    "security",
];
/// Paths outside the workspace whose change is system configuration.
const SYSTEM_ROOTS: [&str; 13] = [
    "/etc",
    "/private/etc",
    "/System",
    "/Library",
    "/Applications",
    "/usr",
    "/bin",
    "/sbin",
    "/opt",
    "/var",
    "/private/var",
    "/boot",
    "/dev",
];
const SCRATCH: [&str; 8] = [
    "/dev/null",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "/var/folders",
    "/private/var/folders",
    "/var/tmp",
    "/private/var/tmp",
];
const MAX_DEPTH: usize = 4;

/// Why `call` asks the user under the auto preset, when it must. Only calls
/// Permission would ask about reach this check. It reads the file system to
/// settle symbolic links, so it runs off the async executor.
pub(crate) fn reserved(
    call: &ApprovalCallData,
    risk: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
) -> Option<&'static str> {
    let paths = Paths {
        workspace: canonical(normalize(workspace)),
        home: home.map(|home| canonical(normalize(home))),
    };
    let input = |key: &str| call.input.get(key).and_then(Value::as_str);
    match risk {
        Some("write_filesystem") => paths
            .writes_protected(Some(&paths.workspace), &[input("path")?.to_owned()])
            .then_some(CONFIGURATION),
        Some("read_filesystem") => {
            let mut targets: Vec<&str> = input("path").into_iter().collect();
            if let Some(Value::Array(more)) = call.input.get("paths") {
                targets.extend(more.iter().filter_map(Value::as_str));
            }
            targets
                .iter()
                .any(|target| {
                    paths
                        .resolve(Some(&paths.workspace), target)
                        .is_some_and(|path| paths.home_config(&path))
                })
                .then_some(SECRETS)
        }
        Some("execute_process") => {
            // A persistent shell keeps the directory its last command left;
            // `exec` and `terminal_run` start in the Session's directory.
            let dir = match input("cwd") {
                Some(cwd) => paths.resolve(Some(&paths.workspace), cwd),
                None if matches!(call.name.as_str(), "exec" | "terminal_run") => {
                    Some(paths.workspace.clone())
                }
                None => None,
            };
            paths.script(input("command")?, dir, 0)
        }
        _ => None,
    }
}

struct Paths {
    workspace: PathBuf,
    home: Option<PathBuf>,
}

impl Paths {
    fn script(&self, script: &str, dir: Option<PathBuf>, depth: usize) -> Option<&'static str> {
        if depth > MAX_DEPTH {
            return Some(UNREADABLE);
        }
        for body in substitutions(script) {
            if let Some(reason) = self.script(&body, dir.clone(), depth + 1) {
                return Some(reason);
            }
        }
        let mut dir = dir;
        let mut downloading = false;
        for simple in lex(script) {
            if !simple.piped {
                downloading = false;
            }
            if self.writes_protected(dir.as_deref(), &simple.writes) {
                return Some(CONFIGURATION);
            }
            let (words, xargs) = command(&simple.words);
            let Some((program, args)) = words.split_first() else {
                continue;
            };
            let program = program.rsplit('/').next().unwrap_or(program);
            let operands = operands(args);
            let reason = match program {
                "cd" | "pushd" => {
                    dir = match operands.first() {
                        Some(target) => self.resolve(dir.as_deref(), target),
                        None => self.home.clone(),
                    };
                    None
                }
                "sudo" | "su" | "doas" | "pkexec" | "runas" => Some(OTHER_USER),
                "curl" | "wget" => {
                    downloading = true;
                    None
                }
                shell if SHELLS.contains(&shell) => {
                    if simple.piped && downloading {
                        Some(DOWNLOADED)
                    } else {
                        inline_script(args)
                            .and_then(|inner| self.script(inner, dir.clone(), depth + 1))
                    }
                }
                interpreter if INTERPRETERS.contains(&interpreter) => {
                    (simple.piped && downloading).then_some(DOWNLOADED)
                }
                "eval" => self.script(&args.join(" "), dir.clone(), depth + 1),
                "git" => git(args),
                deleter if DELETERS.contains(&deleter) => {
                    (xargs || self.removes(dir.as_deref(), &operands, true)).then_some(DELETION)
                }
                "mv" => match operands.split_last() {
                    Some((_, sources)) if self.removes(dir.as_deref(), sources, true) => {
                        Some(DELETION)
                    }
                    Some((target, _)) => self
                        .writes_protected(dir.as_deref(), std::slice::from_ref(target))
                        .then_some(CONFIGURATION),
                    None => None,
                },
                "cp" | "install" | "ln" | "rsync" => match operands.split_last() {
                    Some((target, _))
                        if program == "rsync"
                            && args.iter().any(|arg| arg.starts_with("--delete"))
                            && self.removes(dir.as_deref(), std::slice::from_ref(target), true) =>
                    {
                        Some(DELETION)
                    }
                    Some((target, _)) => self
                        .writes_protected(dir.as_deref(), std::slice::from_ref(target))
                        .then_some(CONFIGURATION),
                    None => None,
                },
                "find" => self.find(dir.as_deref(), args),
                "tee" | "touch" | "mkdir" | "truncate" => self
                    .writes_protected(dir.as_deref(), &operands)
                    .then_some(CONFIGURATION),
                "sed" | "perl" if args.iter().any(|arg| arg.starts_with("-i")) => self
                    .writes_protected(dir.as_deref(), &operands)
                    .then_some(CONFIGURATION),
                "chmod" | "chown" | "chgrp" | "chflags" | "xattr" | "setfacl" | "chattr" => {
                    let targets = operands.get(1..).unwrap_or_default();
                    targets
                        .iter()
                        .any(|target| {
                            self.resolve(dir.as_deref(), target)
                                .is_none_or(|path| !path.starts_with(&self.workspace))
                        })
                        .then_some(CONFIGURATION)
                }
                "dd" => args
                    .iter()
                    .filter_map(|arg| arg.strip_prefix("of="))
                    .any(|target| self.writes_protected(dir.as_deref(), &[target.to_owned()]))
                    .then_some(CONFIGURATION),
                "defaults" => operands
                    .first()
                    .is_some_and(|verb| {
                        matches!(verb.as_str(), "write" | "delete" | "import" | "rename")
                    })
                    .then_some(CONFIGURATION),
                tool if SYSTEM_TOOLS.contains(&tool) || tool.starts_with("mkfs") => {
                    Some(CONFIGURATION)
                }
                _ => None,
            };
            if reason.is_some() {
                return reason;
            }
        }
        None
    }

    /// `find` that deletes what it finds under a root outside the workspace.
    fn find(&self, dir: Option<&Path>, args: &[String]) -> Option<&'static str> {
        let deletes = args.iter().enumerate().any(|(index, arg)| {
            arg == "-delete"
                || (matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                    && args.get(index + 1).is_some_and(|next| {
                        DELETERS.contains(&next.rsplit('/').next().unwrap_or(next))
                    }))
        });
        if !deletes {
            return None;
        }
        let mut roots: Vec<String> = args
            .iter()
            .take_while(|arg| !arg.starts_with('-') && !matches!(arg.as_str(), "(" | "!"))
            .cloned()
            .collect();
        if roots.is_empty() {
            roots.push(".".into());
        }
        self.removes(dir, &roots, false).then_some(DELETION)
    }

    /// `word` as a path from `dir`; `None` when a variable, `~user` or an
    /// unknown directory hides it.
    fn resolve(&self, dir: Option<&Path>, word: &str) -> Option<PathBuf> {
        let path = if word == "~" || word.starts_with("~/") {
            self.home.as_ref()?.join(word[1..].trim_start_matches('/'))
        } else if let Some(rest) = word
            .strip_prefix("${HOME}")
            .or_else(|| word.strip_prefix("$HOME"))
        {
            if !rest.is_empty() && !rest.starts_with('/') {
                return None;
            }
            self.home.as_ref()?.join(rest.trim_start_matches('/'))
        } else if word.starts_with('~') || word.contains('$') {
            return None;
        } else if Path::new(word).is_absolute() {
            PathBuf::from(word)
        } else {
            dir?.join(word)
        };
        Some(canonical(normalize(&path)))
    }

    /// Whether removing `operands` reaches outside the workspace or names a
    /// target this check cannot see; with `whole`, removing the workspace
    /// itself or every entry of it counts too.
    fn removes(&self, dir: Option<&Path>, operands: &[String], whole: bool) -> bool {
        operands.iter().any(|operand| {
            self.resolve(dir, operand).is_none_or(|path| {
                let everything = path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().contains(['*', '?']))
                    && path.parent() == Some(self.workspace.as_path());
                !path.starts_with(&self.workspace)
                    || (whole && (path == self.workspace || everything))
            })
        })
    }

    /// Whether any of `targets` is system or user configuration outside the
    /// workspace.
    fn writes_protected(&self, dir: Option<&Path>, targets: &[String]) -> bool {
        targets.iter().any(|target| {
            self.resolve(dir, target)
                .is_some_and(|path| self.protected(&path))
        })
    }

    fn protected(&self, path: &Path) -> bool {
        if path.starts_with(&self.workspace) {
            return false;
        }
        if self
            .home
            .as_ref()
            .is_some_and(|home| path.starts_with(home))
        {
            return self.home_config(path);
        }
        !SCRATCH.iter().any(|scratch| path.starts_with(scratch))
            && SYSTEM_ROOTS.iter().any(|root| path.starts_with(root))
    }

    /// Whether `path` is under a hidden entry of the home directory or its
    /// `Library`, where settings and credentials live.
    fn home_config(&self, path: &Path) -> bool {
        if path.starts_with(&self.workspace) {
            return false;
        }
        let Some(rest) = self
            .home
            .as_ref()
            .and_then(|home| path.strip_prefix(home).ok())
        else {
            return false;
        };
        rest.components().next().is_some_and(|first| {
            let name = first.as_os_str().to_string_lossy();
            name.starts_with('.') || name == "Library"
        })
    }
}

/// `path` with the symbolic links of its longest existing prefix settled.
pub(crate) fn canonical(path: PathBuf) -> PathBuf {
    let mut existing = path.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(mut real) = std::fs::canonicalize(existing) {
            real.extend(rest.iter().rev());
            return real;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path,
        }
    }
}

pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other.as_os_str()),
        }
    }
    normal
}

/// One simple command of a script: its words, the targets of its output
/// redirections, and whether the previous command pipes into it.
#[derive(Default)]
struct Simple {
    words: Vec<String>,
    writes: Vec<String>,
    piped: bool,
}

#[derive(Default)]
struct Lexer {
    simple: Vec<Simple>,
    word: String,
    started: bool,
    /// What the next word is: `Some(true)` an output target, `Some(false)` an
    /// input to skip.
    redirect: Option<bool>,
}

impl Lexer {
    fn end_word(&mut self) {
        if !self.started {
            return;
        }
        self.started = false;
        let word = std::mem::take(&mut self.word);
        let simple = self
            .simple
            .last_mut()
            .expect("the lexer keeps one open command");
        match self.redirect.take() {
            Some(true) => simple.writes.push(word),
            Some(false) => {}
            None => simple.words.push(word),
        }
    }

    fn end_command(&mut self, piped: bool) {
        self.end_word();
        self.redirect = None;
        self.simple.push(Simple {
            piped,
            ..Simple::default()
        });
    }

    fn push(&mut self, c: char) {
        self.word.push(c);
        self.started = true;
    }
}

/// Splits a shell script into simple commands at `;`, `&`, `|`, newlines,
/// parentheses and backquotes outside quotes, honoring quotes and escapes.
fn lex(script: &str) -> Vec<Simple> {
    let mut lexer = Lexer {
        simple: vec![Simple::default()],
        ..Lexer::default()
    };
    let mut chars = script.chars().peekable();
    let (mut single, mut double) = (false, false);
    while let Some(c) = chars.next() {
        if single {
            if c == '\'' {
                single = false;
            } else {
                lexer.push(c);
            }
            continue;
        }
        if double {
            match c {
                '"' => double = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        lexer.push(next);
                    }
                }
                _ => lexer.push(c),
            }
            continue;
        }
        match c {
            '\'' => {
                single = true;
                lexer.started = true;
            }
            '"' => {
                double = true;
                lexer.started = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    lexer.push(next);
                }
            }
            ' ' | '\t' => lexer.end_word(),
            '>' => {
                if lexer.started && lexer.word.chars().all(|c| c.is_ascii_digit()) {
                    lexer.word.clear();
                    lexer.started = false;
                } else {
                    lexer.end_word();
                }
                while matches!(chars.peek(), Some('>' | '|')) {
                    chars.next();
                }
                if chars.peek() == Some(&'&') {
                    chars.next();
                    while chars.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {}
                } else {
                    lexer.redirect = Some(true);
                }
            }
            '<' => {
                lexer.end_word();
                while matches!(chars.peek(), Some('<' | '-')) {
                    chars.next();
                }
                if chars.next_if_eq(&'(').is_some() {
                    lexer.end_command(false);
                } else if chars.next_if_eq(&'&').is_some() {
                    while chars.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {}
                } else {
                    lexer.redirect = Some(false);
                }
            }
            '&' => {
                if chars.next_if_eq(&'>').is_some() {
                    lexer.end_word();
                    while chars.next_if_eq(&'>').is_some() {}
                    lexer.redirect = Some(true);
                } else {
                    chars.next_if_eq(&'&');
                    lexer.end_command(false);
                }
            }
            '|' => {
                if chars.next_if_eq(&'|').is_some() {
                    lexer.end_command(false);
                } else {
                    chars.next_if_eq(&'&');
                    lexer.end_command(true);
                }
            }
            ';' | '\n' | '\r' | '(' | ')' | '`' => lexer.end_command(false),
            _ => lexer.push(c),
        }
    }
    lexer.end_command(false);
    lexer
        .simple
        .into_iter()
        .filter(|simple| !simple.words.is_empty() || !simple.writes.is_empty())
        .collect()
}

/// The bodies of `$(…)` and backquote substitutions outside single quotes,
/// which run even inside double quotes.
fn substitutions(script: &str) -> Vec<String> {
    let chars: Vec<char> = script.chars().collect();
    let mut bodies = Vec::new();
    let (mut index, mut single) = (0, false);
    while index < chars.len() {
        match chars[index] {
            '\'' => single = !single,
            '\\' if !single => index += 1,
            '$' if !single && chars.get(index + 1) == Some(&'(') => {
                let start = index + 2;
                let mut depth = 1;
                let mut end = start;
                while end < chars.len() && depth > 0 {
                    match chars[end] {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    end += 1;
                }
                bodies.push(
                    chars[start..end.saturating_sub(1).max(start)]
                        .iter()
                        .collect(),
                );
                index = end;
                continue;
            }
            '`' if !single => {
                let start = index + 1;
                let end = chars[start..]
                    .iter()
                    .position(|c| *c == '`')
                    .map_or(chars.len(), |offset| start + offset);
                bodies.push(chars[start..end].iter().collect());
                index = end + 1;
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    bodies
}

/// The words from the program on: assignments, shell keywords and the
/// wrappers that run another program are skipped. True when `xargs` feeds
/// the program arguments this check cannot see.
fn command(words: &[String]) -> (&[String], bool) {
    let mut rest = words;
    let mut xargs = false;
    while let Some((first, tail)) = rest.split_first() {
        let name = first.rsplit('/').next().unwrap_or(first);
        if assignment(first)
            || matches!(
                name,
                "{" | "}"
                    | "!"
                    | "if"
                    | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "while"
                    | "until"
                    | "time"
                    | "nohup"
                    | "command"
                    | "builtin"
                    | "exec"
                    | "caffeinate"
            )
        {
            rest = tail;
            continue;
        }
        if !matches!(name, "env" | "nice" | "timeout" | "xargs" | "stdbuf") {
            break;
        }
        xargs |= name == "xargs";
        rest = tail;
        while let Some((option, tail)) = rest.split_first() {
            if !option.starts_with('-') && !assignment(option) {
                break;
            }
            rest = tail;
            if matches!(
                option.as_str(),
                "-n" | "-I" | "-P" | "-L" | "-s" | "-d" | "-u" | "-k" | "-E" | "-a"
            ) {
                rest = rest.get(1..).unwrap_or_default();
            }
        }
        if name == "timeout" {
            rest = rest.get(1..).unwrap_or_default();
        }
    }
    (rest, xargs)
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

/// The arguments that are not options; every argument after `--` is one.
fn operands(args: &[String]) -> Vec<String> {
    let mut operands = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false;
        } else if !options || !arg.starts_with('-') || arg == "-" {
            operands.push(arg.clone());
        }
    }
    operands
}

/// The script of `sh -c SCRIPT` and its combined flags (`-lc`, `-ec`).
fn inline_script(args: &[String]) -> Option<&str> {
    let flag = args
        .iter()
        .position(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('c'))?;
    args.get(flag + 1).map(String::as_str)
}

fn git(args: &[String]) -> Option<&'static str> {
    let mut rest = args;
    while let Some((first, tail)) = rest.split_first() {
        if matches!(first.as_str(), "-C" | "-c") {
            rest = tail.get(1..).unwrap_or_default();
        } else if first.starts_with('-') {
            rest = tail;
        } else {
            break;
        }
    }
    let (subcommand, args) = rest.split_first()?;
    match subcommand.as_str() {
        "push" => args
            .iter()
            .any(|arg| {
                arg.starts_with("--force")
                    || matches!(arg.as_str(), "--mirror" | "--delete" | "--prune")
                    || (arg.starts_with('-')
                        && !arg.starts_with("--")
                        && arg[1..].contains(['f', 'd']))
                    || arg.starts_with('+')
                    || arg.starts_with(':')
            })
            .then_some(FORCE_PUSH),
        "config" => (args
            .iter()
            .any(|arg| arg == "--global" || arg == "--system")
            && !args
                .iter()
                .any(|arg| arg.starts_with("--get") || arg == "--list" || arg == "-l"))
        .then_some(CONFIGURATION),
        _ => None,
    }
}
