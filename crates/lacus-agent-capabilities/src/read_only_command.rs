//! The rule for a command that only reads inside the workspace ([ADR
//! 024](../../../docs/adr/024-read-only-commands.md)): an `exec` script of plain
//! commands from a fixed list that only read there. Permission applies it under
//! the `read-only`, `ask` and `workspace-write` presets, which run such a call
//! without asking. Under `auto`, AutoReview applies it after its reserved check
//! ([AutoReview §3.3](../../../docs/design/plugins/AutoReview.md#33-read-only-commands)).
//! Permission also applies it with the user's allow command rules, which may
//! accept a script's other commands ([ADR
//! 025](../../../docs/adr/025-command-rules-see-compound-commands.md)).
//! Whatever this check does not recognize is not admitted.
use lacus_agent_types::ApprovalCallData;
use serde_json::Value;
use std::{
    iter::Peekable,
    path::{Component, Path, PathBuf},
    str::Chars,
};

/// A longer script goes to the review: every word of an admitted one is
/// settled against the file system.
const SCRIPT_BYTES: usize = 2000;
/// Directories a script may be in at once; a script that may be in more is
/// not admitted.
const MAX_PLACES: usize = 16;
/// Characters a shell may expand against the entries of a directory; the
/// last three only under zsh's extended globbing.
const WILDCARDS: [char; 6] = ['*', '?', '[', '^', '#', '~'];
/// `find` primaries that write, run a program or follow links out of the tree.
const FIND_ACTIONS: [&str; 13] = [
    "-delete",
    "-exec",
    "-execdir",
    "-ok",
    "-okdir",
    "-fprint",
    "-fprint0",
    "-fprintf",
    "-fls",
    "-files0-from",
    "-follow",
    "-L",
    "-H",
];
/// `grep` short options that take no value, so the word after them is the pattern.
const GREP_FLAGS: &str = "EFGHIPabchilnoqrsvwxz";
/// `rg` short options that take no value.
const RG_FLAGS: &str = "FHINPSUabchilnopqsuvwxz";
/// Long options of `grep`/`rg` that take no value and only read.
const SEARCH_FLAGS: &[&str] = &[
    "basic-regexp",
    "byte-offset",
    "case-sensitive",
    "column",
    "count",
    "crlf",
    "extended-regexp",
    "files-with-matches",
    "files-without-match",
    "fixed-strings",
    "heading",
    "help",
    "hidden",
    "ignore-case",
    "initial-tab",
    "invert-match",
    "json",
    "line-buffered",
    "line-number",
    "line-regexp",
    "mmap",
    "multiline",
    "multiline-dotall",
    "no-color",
    "no-column",
    "no-config",
    "no-crlf",
    "no-filename",
    "no-group-separator",
    "no-heading",
    "no-ignore",
    "no-ignore-case",
    "no-ignore-dot",
    "no-ignore-files",
    "no-ignore-global",
    "no-ignore-hidden",
    "no-ignore-messages",
    "no-ignore-parent",
    "no-ignore-vcs",
    "no-line-number",
    "no-messages",
    "no-mmap",
    "no-require-git",
    "no-search-zip",
    "no-unicode",
    "null",
    "null-data",
    "one-file-system",
    "only-matching",
    "pcre2",
    "perl-regexp",
    "quiet",
    "recursive",
    "search-zip",
    "silent",
    "smart-case",
    "stats",
    "text",
    "trim",
    "unicode",
    "unix-byte-offsets",
    "version",
    "vimgrep",
    "with-filename",
    "word-regexp",
];
/// Long options of `grep`/`rg` whose value is not a path.
const SEARCH_VALUE_FLAGS: &[&str] = &[
    "type",
    "type-not",
    "glob",
    "iglob",
    "after-context",
    "before-context",
    "context",
    "max-count",
    "regexp",
    "include",
    "exclude",
    "exclude-dir",
    "max-depth",
    "max-filesize",
    "sort",
    "sortr",
    "type-add",
    "encoding",
    "engine",
    "replace",
];
const BRANCH_FLAGS: [&str; 19] = [
    "-a",
    "--all",
    "-r",
    "--remotes",
    "-v",
    "-vv",
    "--verbose",
    "--show-current",
    "--color",
    "--no-color",
    "--column",
    "--no-column",
    "--sort",
    "--format",
    "--abbrev",
    "--no-abbrev",
    "-i",
    "--ignore-case",
    "--omit-empty",
];
const BRANCH_FILTERS: [&str; 6] = [
    "--list",
    "--merged",
    "--no-merged",
    "--contains",
    "--no-contains",
    "--points-at",
];
const TAG_FLAGS: [&str; 10] = [
    "-n",
    "--sort",
    "--format",
    "--color",
    "--no-color",
    "--column",
    "--no-column",
    "-i",
    "--ignore-case",
    "--omit-empty",
];
const TAG_FILTERS: [&str; 7] = [
    "-l",
    "--list",
    "--merged",
    "--no-merged",
    "--contains",
    "--no-contains",
    "--points-at",
];

/// Whether `call` is an `exec` command that only reads inside `workspace`. It
/// reads the file system to settle symbolic links, so it runs off the async
/// executor. It follows `cd` to a bare name because exec's shell clears
/// `CDPATH` (HostPlatform).
pub fn admits(
    call: &ApprovalCallData,
    risk: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
) -> bool {
    admits_each(call, risk, workspace, home, &|_| false) == Some(false)
}

/// How one command of a script stands against an allow check and the
/// read-only rule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// The allow check accepted it.
    Allowed,
    /// It only reads inside the workspace from every directory it may run in.
    Reads,
    /// Neither.
    Neither,
}

/// Each command of `call`'s `exec` script other than `cd`, with its words as
/// the shell reads them and how it stands, read as for [`admits_each`];
/// `None` when the script is not one this check reads.
fn standings(
    call: &ApprovalCallData,
    risk: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
    allowed: &dyn Fn(&[String]) -> bool,
) -> Option<Vec<(Vec<String>, Standing)>> {
    if !cfg!(unix) || risk != Some("execute_process") || call.name != "exec" {
        return None;
    }
    let script = call.input.get("command").and_then(Value::as_str)?;
    if script.len() > SCRIPT_BYTES {
        return None;
    }
    let scope = Scope {
        workspace: canonical(normalize(workspace)),
        home: home.map(|home| canonical(normalize(home))),
    };
    let start = match call.input.get("cwd").and_then(Value::as_str) {
        Some(cwd) => scope.directory(&scope.workspace, cwd),
        None => Some(scope.workspace.clone()),
    };
    let (Some(dir), Some(commands)) = (start, plain(script)) else {
        return None;
    };
    if commands.is_empty() {
        return None;
    }
    let places = scope.places(dir, &commands)?;
    Some(
        commands
            .iter()
            .zip(&places)
            .filter(|(command, _)| !command.words.first().is_some_and(|word| word.text == "cd"))
            .map(|(command, dirs)| {
                let words: Vec<String> =
                    command.words.iter().map(|word| word.text.clone()).collect();
                let standing = if allowed(&words) {
                    Standing::Allowed
                } else if dirs.iter().all(|dir| scope.reads(dir, command)) {
                    Standing::Reads
                } else {
                    Standing::Neither
                };
                (words, standing)
            })
            .collect(),
    )
}

/// Whether every command of `call`'s `exec` script, read as for [`admits`],
/// either only reads inside `workspace` or is one `allowed` accepts ([ADR
/// 025](../../../docs/adr/025-command-rules-see-compound-commands.md)):
/// `Some(true)` when `allowed` accepted at least one command, `Some(false)`
/// when every command only reads, and `None` when a command does neither or
/// the script is not one this check reads. `allowed` gets each command's words
/// as the shell reads them, quotes removed; `cd` is followed, not given to it.
pub fn admits_each(
    call: &ApprovalCallData,
    risk: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
    allowed: &dyn Fn(&[String]) -> bool,
) -> Option<bool> {
    let standings = standings(call, risk, workspace, home, allowed)?;
    if standings
        .iter()
        .any(|(_, standing)| *standing == Standing::Neither)
    {
        return None;
    }
    Some(
        standings
            .iter()
            .any(|(_, standing)| *standing == Standing::Allowed),
    )
}

/// The words of each command of `call`'s `exec` script, read as for
/// [`admits_each`], that need an allow rule: the commands `allowed` does not
/// accept and that do not only read; or, when every command only reads, every
/// command, since auto does not lift read-only commands and its review can
/// still ask, so a rule for each lets the script run; empty when every command
/// is allowed or only reads and at least one is allowed. `None` when the script
/// is not one this check reads. Permission proposes an allow rule for each
/// ([ADR 026](../../../docs/adr/026-always-allow-saves-a-rule-per-command.md)).
pub fn unadmitted(
    call: &ApprovalCallData,
    risk: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
    allowed: &dyn Fn(&[String]) -> bool,
) -> Option<Vec<Vec<String>>> {
    let standings = standings(call, risk, workspace, home, allowed)?;
    if standings
        .iter()
        .any(|(_, standing)| *standing == Standing::Neither)
    {
        return Some(
            standings
                .into_iter()
                .filter(|(_, standing)| *standing == Standing::Neither)
                .map(|(words, _)| words)
                .collect(),
        );
    }
    if standings
        .iter()
        .any(|(_, standing)| *standing == Standing::Allowed)
    {
        return Some(Vec::new());
    }
    Some(standings.into_iter().map(|(words, _)| words).collect())
}

/// The words of each command of `text` as the shell reads them, when this
/// check reads it as plain commands; `None` otherwise. Permission tries deny
/// rules against them too, so a quoted or escaped word does not hide a command
/// ([ADR 025](../../../docs/adr/025-command-rules-see-compound-commands.md)
/// D3).
pub fn script_words(text: &str) -> Option<Vec<Vec<String>>> {
    Some(
        plain(text)?
            .iter()
            .map(|command| command.words.iter().map(|word| word.text.clone()).collect())
            .collect(),
    )
}

/// The words of `text` when it is one plain command, read as [`admits_each`]
/// reads a script's commands; `None` otherwise. Permission reads an allow
/// rule's command with it.
pub fn command_words(text: &str) -> Option<Vec<String>> {
    match script_words(text)?.as_mut_slice() {
        [words] => Some(std::mem::take(words)),
        _ => None,
    }
}

/// How a command connects to the one after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    And,
    Or,
    Then,
    Pipe,
    End,
}

struct Command {
    words: Vec<Word>,
    next: Link,
}

/// One word of a command. `expands`: it holds a wildcard outside quotes, so
/// the shell may replace it with the entries of a directory.
struct Word {
    text: String,
    expands: bool,
}

impl std::ops::Deref for Word {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

#[derive(Default)]
struct Reader {
    commands: Vec<Command>,
    words: Vec<Word>,
    word: String,
    started: bool,
    /// Whether a quote or an escape wrote part of the word under way.
    quoted: bool,
    expands: bool,
}

impl Reader {
    fn end_word(&mut self) {
        if self.started {
            self.words.push(Word {
                text: std::mem::take(&mut self.word),
                expands: self.expands,
            });
            self.started = false;
        }
        (self.quoted, self.expands) = (false, false);
    }

    /// Drops a descriptor digit written right before a redirection, as in
    /// `2>&1`; any other word ends there. zsh reads only one digit this way.
    fn end_descriptor(&mut self) {
        if !self.quoted && matches!(self.word.as_bytes(), [digit] if digit.is_ascii_digit()) {
            self.word.clear();
            self.started = false;
        } else {
            self.end_word();
        }
    }

    /// Ends the command under way; false when it has no words.
    fn end_command(&mut self, next: Link) -> bool {
        self.end_word();
        if self.words.is_empty() {
            return false;
        }
        self.commands.push(Command {
            words: std::mem::take(&mut self.words),
            next,
        });
        true
    }
}

/// `script` as plain commands joined by `&&`, `||`, `;`, newlines and `|`, or
/// `None` when it uses anything else: an expansion, a substitution, a group, a
/// comment, a background job, or a redirection other than to `/dev/null` or
/// another descriptor.
fn plain(script: &str) -> Option<Vec<Command>> {
    let mut reader = Reader::default();
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                (reader.started, reader.quoted) = (true, true);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => reader.word.push(c),
                    }
                }
            }
            '"' => {
                (reader.started, reader.quoted) = (true, true);
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.next()? {
                            '\n' => {}
                            c @ ('"' | '\\' | '$' | '`') => reader.word.push(c),
                            c => reader.word.extend(['\\', c]),
                        },
                        c => reader.word.push(c),
                    }
                }
            }
            '\\' => match chars.next()? {
                '\n' => {}
                c => {
                    reader.word.push(c);
                    (reader.started, reader.quoted) = (true, true);
                }
            },
            ' ' | '\t' => reader.end_word(),
            '\n' => {
                reader.end_command(Link::Then);
            }
            ';' => {
                if !reader.end_command(Link::Then) {
                    return None;
                }
            }
            '|' => {
                let next = if chars.next_if_eq(&'|').is_some() {
                    Link::Or
                } else {
                    Link::Pipe
                };
                if chars.peek() == Some(&'&') || !reader.end_command(next) {
                    return None;
                }
            }
            // `&>` redirects in bash and zsh, but a POSIX shell reads it as a
            // background job followed by another command.
            '&' => {
                if chars.next_if_eq(&'&').is_none() || !reader.end_command(Link::And) {
                    return None;
                }
            }
            '>' => {
                reader.end_descriptor();
                let append = chars.next_if_eq(&'>').is_some();
                if chars.next_if_eq(&'&').is_some() {
                    // In zsh, `>>&word` appends stdout+stderr to a file named
                    // `word` rather than duplicating a file descriptor.
                    if append {
                        return None;
                    }
                    let mut descriptor = false;
                    while chars.next_if(char::is_ascii_digit).is_some() {
                        descriptor = true;
                    }
                    if !descriptor || !ends_word(chars.peek()) {
                        return None;
                    }
                } else {
                    discarded(&mut chars)?;
                }
            }
            '<' | '$' | '`' | '(' | ')' | '{' | '}' => return None,
            '#' if !reader.started => return None,
            c if c.is_control() => return None,
            c => {
                let wildcard = match c {
                    '~' => false,
                    '^' => reader.word.is_empty() || reader.word.ends_with('/'),
                    _ => WILDCARDS.contains(&c),
                };
                reader.expands |= wildcard;
                reader.word.push(c);
                reader.started = true;
            }
        }
    }
    if !reader.end_command(Link::End) {
        match reader.commands.last_mut() {
            Some(last) if last.next == Link::Then => last.next = Link::End,
            Some(_) => return None,
            None => {}
        }
    }
    Some(reader.commands)
}

/// Skips a redirection's target, which must be `/dev/null`.
fn discarded(chars: &mut Peekable<Chars<'_>>) -> Option<()> {
    while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
    for expected in "/dev/null".chars() {
        if chars.next()? != expected {
            return None;
        }
    }
    ends_word(chars.peek()).then_some(())
}

fn ends_word(next: Option<&char>) -> bool {
    next.is_none_or(|c| matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&'))
}

/// Adds `place` to `places` once.
fn add(places: &mut Vec<PathBuf>, place: PathBuf) {
    if !places.contains(&place) {
        places.push(place);
    }
}

struct Scope {
    workspace: PathBuf,
    home: Option<PathBuf>,
}

impl Scope {
    /// `word` as a path from `dir`, before any link is settled; `None` when
    /// `~user` or a variable hides it.
    fn written(&self, dir: &Path, word: &str) -> Option<PathBuf> {
        if word == "~" || word.starts_with("~/") {
            Some(self.home.as_ref()?.join(word[1..].trim_start_matches('/')))
        } else if word.starts_with('~') || word.contains('$') {
            None
        } else {
            Some(dir.join(word))
        }
    }

    /// `word` as a path from `dir` with symbolic links settled as the kernel
    /// settles them, so a `..` after a link leaves the link's target.
    fn resolve(&self, dir: &Path, word: &str) -> Option<PathBuf> {
        Some(physical(&self.written(dir, word)?))
    }

    /// `word` as an existing directory inside the workspace, in the form
    /// the shell keeps: `cd` folds a `..` on the path as written, `git -C`
    /// and `cd -P` settle it on the link's target, and a word where the two
    /// lead apart is not admitted.
    fn directory(&self, dir: &Path, word: &str) -> Option<PathBuf> {
        let written = self.written(dir, word)?;
        let logical = normalize(&written);
        let path = physical(&written);
        (canonical(logical.clone()) == path && path.starts_with(&self.workspace) && path.is_dir())
            .then_some(logical)
    }

    /// Where `cd target` goes from `dir`: an existing directory inside the
    /// workspace, as [`Self::directory`] settles it. exec's shell clears
    /// `CDPATH`, so a bare name is read from `dir`. An empty word, a word the
    /// shell may expand, an option, `-` (the previous directory), zsh's
    /// directory stack entries (`+1`, `-1`) and zsh's `=name` are not
    /// followed.
    fn enters(&self, dir: &Path, target: &Word) -> Option<PathBuf> {
        if target.is_empty() || target.expands || target.starts_with(['-', '+', '=']) {
            return None;
        }
        self.directory(dir, target)
    }

    /// The directories each of `commands` may run in, from `start`, or `None`
    /// when a `cd` is not followed: one in a pipeline, one without exactly one
    /// operand, one whose operand is not a directory inside the workspace from
    /// every directory it may run in, or one after which the script may be in
    /// more than [`MAX_PLACES`] directories.
    ///
    /// A `cd` may fail and leave the directory as it was, and after `||` it
    /// may be skipped with a status of zero. So a command after `&&` or `|`
    /// runs only where the commands before it may be, while one after `;`, a
    /// newline or `||` may also run where the `&&` chain under way started,
    /// before its `cd`s.
    fn places(&self, start: PathBuf, commands: &[Command]) -> Option<Vec<Vec<PathBuf>>> {
        let (mut dirs, mut before) = (vec![start], Vec::new());
        let mut joined = Link::Then;
        let mut places = Vec::with_capacity(commands.len());
        for command in commands {
            if matches!(joined, Link::Then | Link::Or) {
                for dir in std::mem::take(&mut before) {
                    add(&mut dirs, dir);
                }
            }
            places.push(dirs.clone());
            if let [program, args @ ..] = command.words.as_slice()
                && program.text == "cd"
            {
                // A `cd` in a pipeline runs in a subshell, or, as zsh's last
                // command of one, in this shell.
                let [target] = args else {
                    return None;
                };
                if joined == Link::Pipe || command.next == Link::Pipe {
                    return None;
                }
                let targets = dirs
                    .iter()
                    .map(|dir| self.enters(dir, target))
                    .collect::<Option<Vec<_>>>()?;
                if joined != Link::Or {
                    for dir in std::mem::take(&mut dirs) {
                        add(&mut before, dir);
                    }
                }
                for target in targets {
                    add(&mut dirs, target);
                }
                if dirs.len() + before.len() > MAX_PLACES {
                    return None;
                }
            }
            joined = command.next;
        }
        Some(places)
    }

    /// Whether every file `word` can name from `dir` is inside the workspace.
    /// With `expands` the shell matches its wildcards: one is admitted in the
    /// last component only, and only where no entry of its directory links
    /// out of the workspace.
    fn inside(&self, dir: &Path, word: &str, expands: bool) -> bool {
        if word.is_empty() || word == "-" {
            return true;
        }
        if word.starts_with('=') {
            return false;
        }
        let pattern = word.strip_prefix('~').unwrap_or(word);
        if !expands || !pattern.contains(WILDCARDS) {
            return self
                .resolve(dir, word)
                .is_some_and(|path| path.starts_with(&self.workspace));
        }
        if names_parent(pattern.rsplit('/').next().unwrap_or(pattern)) {
            return false;
        }
        let parent = match word.rsplit_once('/') {
            Some(("", _)) => Some(PathBuf::from("/")),
            Some((parent, _))
                if parent
                    .strip_prefix('~')
                    .unwrap_or(parent)
                    .contains(WILDCARDS) =>
            {
                None
            }
            Some((parent, _)) => self.resolve(dir, parent),
            // `dir` is kept as the shell keeps it, which a link such as
            // macOS's `/tmp` may lead apart from the settled workspace.
            None => Some(physical(dir)),
        };
        let Some(parent) = parent.filter(|parent| parent.starts_with(&self.workspace)) else {
            return false;
        };
        let Ok(mut entries) = std::fs::read_dir(&parent) else {
            return true;
        };
        entries.all(|entry| {
            entry.is_ok_and(|entry| match entry.file_type() {
                Ok(kind) if !kind.is_symlink() => true,
                Ok(_) => std::fs::canonicalize(entry.path())
                    .is_ok_and(|target| target.starts_with(&self.workspace)),
                Err(_) => false,
            })
        })
    }

    /// Whether every file one argument can name is inside the workspace: the
    /// word itself, the value of `--option=value`, and whatever follows a
    /// letter of a short option.
    fn argument(&self, dir: &Path, arg: &Word) -> bool {
        if !self.inside(dir, arg, arg.expands) {
            return false;
        }
        if let Some(long) = arg.strip_prefix("--") {
            return long
                .split_once('=')
                .is_none_or(|(_, value)| self.inside(dir, value, arg.expands));
        }
        arg.strip_prefix('-').is_none_or(|cluster| {
            cluster
                .char_indices()
                .skip(1)
                .all(|(index, _)| self.inside(dir, &cluster[index..], arg.expands))
        })
    }

    fn files(&self, dir: &Path, args: &[Word]) -> bool {
        let mut options = true;
        args.iter().all(|arg| {
            if options && arg.text == "--" {
                options = false;
                true
            } else if options {
                self.argument(dir, arg)
            } else {
                self.inside(dir, arg, arg.expands)
            }
        })
    }

    /// `grep`/`rg` arguments: options are parsed so their non-path values are
    /// skipped, the first positional operand is the pattern unless an option
    /// supplied one, and every other positional is checked as a file path.
    fn searches(&self, dir: &Path, args: &[Word], flags: &str, is_rg: bool) -> bool {
        let mut options = true;
        let mut pattern_supplied = false;
        let mut positional: Vec<&Word> = Vec::new();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            index += 1;
            if options && arg.text == "--" {
                options = false;
                continue;
            }
            if options && arg.text.starts_with("--") && arg.text != "--" {
                let option = &arg.text[2..];
                let (name, value) = match option.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (option, None),
                };
                if name == "file" {
                    pattern_supplied = true;
                    let (value, expands) = match value {
                        Some(value) => (value, arg.expands),
                        None => match args.get(index) {
                            Some(next) => {
                                index += 1;
                                (next.text.as_str(), next.expands)
                            }
                            None => return false,
                        },
                    };
                    if value.is_empty() || value == "-" || !self.inside(dir, value, expands) {
                        return false;
                    }
                    continue;
                }
                if name == "color" || name == "colour" {
                    if arg.expands {
                        return false;
                    }
                    if is_rg
                        && value.is_none()
                        && args.get(index).is_some_and(|next| {
                            !next.expands
                                && matches!(
                                    next.text.as_str(),
                                    "always" | "auto" | "never" | "ansi"
                                )
                        })
                    {
                        index += 1;
                    }
                    continue;
                }
                if matches!(name, "files" | "type-list") {
                    if !is_rg || value.is_some() || arg.expands {
                        return false;
                    }
                    pattern_supplied = true;
                    continue;
                }
                if name == "regexp" {
                    if arg.expands {
                        return false;
                    }
                    pattern_supplied = true;
                    if value.is_none() {
                        if args.get(index).is_none_or(|next| next.expands) {
                            return false;
                        }
                        index += 1;
                    }
                    continue;
                }
                if SEARCH_FLAGS.contains(&name) {
                    if value.is_some() || arg.expands {
                        return false;
                    }
                    continue;
                }
                if SEARCH_VALUE_FLAGS.contains(&name) {
                    if arg.expands {
                        return false;
                    }
                    if value.is_none() {
                        if args.get(index).is_none_or(|next| next.expands) {
                            return false;
                        }
                        index += 1;
                    }
                    continue;
                }
                return false;
            }
            if options && arg.text.starts_with('-') && arg.text != "-" {
                let cluster = &arg.text[1..];
                for (char_index, letter) in cluster.char_indices() {
                    if letter == 'e' {
                        if arg.expands {
                            return false;
                        }
                        pattern_supplied = true;
                        let rest = &cluster[char_index + letter.len_utf8()..];
                        if rest.is_empty() {
                            if args.get(index).is_none_or(|next| next.expands) {
                                return false;
                            }
                            index += 1;
                        }
                        break;
                    }
                    if letter == 'f' {
                        pattern_supplied = true;
                        let rest = &cluster[char_index + letter.len_utf8()..];
                        let (value, expands) = if !rest.is_empty() {
                            (rest, arg.expands)
                        } else {
                            match args.get(index) {
                                Some(next) => {
                                    index += 1;
                                    (next.text.as_str(), next.expands)
                                }
                                None => return false,
                            }
                        };
                        if value.is_empty() || value == "-" || !self.inside(dir, value, expands) {
                            return false;
                        }
                        break;
                    }
                    let value_flags = if is_rg { "gTtABCmMj" } else { "ABCm" };
                    if value_flags.contains(letter) {
                        if arg.expands {
                            return false;
                        }
                        let rest = &cluster[char_index + letter.len_utf8()..];
                        if rest.is_empty() {
                            if args.get(index).is_none_or(|next| next.expands) {
                                return false;
                            }
                            index += 1;
                        }
                        break;
                    }
                    if arg.expands || !flags.contains(letter) {
                        return false;
                    }
                }
                continue;
            }
            positional.push(arg);
        }
        let mut positional = positional.into_iter();
        if !pattern_supplied {
            if positional.next().is_some_and(|pattern| pattern.expands) {
                return false;
            }
        }
        positional.all(|arg| self.inside(dir, arg.text.as_str(), arg.expands))
    }

    /// Whether one command other than `cd` only reads inside the workspace
    /// when it runs in `dir`; [`Self::places`] follows `cd`.
    fn reads(&self, dir: &Path, command: &Command) -> bool {
        let Some((program, args)) = command.words.split_first() else {
            return false;
        };
        match program.text.as_str() {
            "echo" | "which" | "basename" | "dirname" | "tr" | "true" | "false" => args
                .iter()
                .all(|arg| !arg.expands || self.inside(dir, arg, true)),
            "printf" => {
                printf_reads(args)
                    && args
                        .iter()
                        .all(|arg| !arg.expands || self.inside(dir, arg, true))
            }
            "pwd" | "uniq" => args.iter().all(|arg| !arg.expands && arg.starts_with('-')),
            "date" => args.iter().all(|arg| {
                !arg.expands
                    && (arg.starts_with('+')
                        || arg.starts_with("-I")
                        || arg.starts_with("--iso-8601")
                        || arg.starts_with("--rfc-3339=")
                        || matches!(
                            arg.text.as_str(),
                            "-u" | "-R" | "--utc" | "--universal" | "--rfc-email"
                        ))
            }),
            "uname" => args.iter().all(|arg| !arg.expands) && uname_flags(args),
            "whoami" | "hostname" | "nproc" | "arch" => args.is_empty(),
            "id" => args.iter().all(|arg| !arg.expands) && id_flags(args),
            "ls" => {
                !short(args, &['L', 'H'])
                    && !long(
                        args,
                        &[
                            "dereference",
                            "dereference-command-line",
                            "dereference-command-line-symlink-to-dir",
                        ],
                    )
                    && self.files(dir, args)
            }
            "cat" | "head" | "tail" | "stat" | "nl" | "cut" | "test" | "[" => self.files(dir, args),
            "wc" => !long(args, &["files0-from"]) && self.files(dir, args),
            "tree" => {
                !short(args, &['o', 'l', 'R'])
                    && !long(args, &["fromfile"])
                    && self.files(dir, args)
            }
            "sort" => {
                !short(args, &['o', 'T'])
                    && !long(
                        args,
                        &[
                            "output",
                            "compress-program",
                            "files0-from",
                            "random-source",
                            "temporary-directory",
                        ],
                    )
                    && self.files(dir, args)
            }
            "grep" | "egrep" | "fgrep" => {
                !short(args, &['R', 'S'])
                    && !long(args, &["dereference-recursive"])
                    && self.searches(dir, args, GREP_FLAGS, false)
            }
            "rg" => {
                !short(args, &['L'])
                    && !long(args, &["follow", "pre", "pre-glob", "hostname-bin"])
                    && self.searches(dir, args, RG_FLAGS, true)
            }
            "find" => {
                let leading = &args[..args
                    .iter()
                    .position(|arg| !(arg.starts_with('-') && !arg.starts_with("--")))
                    .unwrap_or(args.len())];
                !short(leading, &['L', 'H', 'f'])
                    && !args
                        .iter()
                        .any(|arg| FIND_ACTIONS.contains(&arg.text.as_str()))
                    && self.files(dir, args)
            }
            "fd" | "fdfind" => {
                !short(args, &['x', 'X', 'L'])
                    && !long(args, &["exec", "exec-batch", "follow", "base-directory"])
                    && self.files(dir, args)
            }
            "diff" => {
                !short(args, &['r'])
                    && !long(args, &["recursive", "from-file", "to-file"])
                    && self.files(dir, args)
            }
            "cmp" | "comm" => self.files(dir, args),
            "file" => {
                !short(args, &['C', 'f', 'm', 'M'])
                    && !long(args, &["compile", "files-from", "magic-file"])
                    && self.files(dir, args)
            }
            "du" => {
                !short(args, &['L', 'H'])
                    && !long(args, &["dereference", "dereference-args", "files0-from"])
                    && self.files(dir, args)
            }
            "cargo" | "rustc" | "node" | "pnpm" | "npm" | "python3" | "go" => {
                args.iter().all(|arg| !arg.expands)
                    && (version_query(program, args)
                        || (program.text == "go"
                            && matches!(args, [verb] if verb.text == "version")))
            }
            "sed" => match args {
                [quiet, script, files @ ..]
                    if !quiet.expands
                        && !script.expands
                        && quiet.text == "-n"
                        && prints_lines(script) =>
                {
                    files
                        .iter()
                        .all(|file| !file.starts_with('-') && self.inside(dir, file, file.expands))
                }
                _ => false,
            },
            "git" => self.git(dir, args),
            _ => false,
        }
    }

    /// Whether the repository `git` finds from `dir` starts inside the
    /// workspace; one that starts above it holds files outside it.
    fn repository(&self, dir: &Path) -> bool {
        physical(dir)
            .ancestors()
            .take_while(|ancestor| ancestor.starts_with(&self.workspace))
            .any(|ancestor| ancestor.join(".git").exists())
    }

    /// `git` subcommands that only read the repository. A configured pager,
    /// hook or diff driver is not in the command's text, as §3.2 says of
    /// scripts.
    fn git(&self, dir: &Path, args: &[Word]) -> bool {
        let mut dir = dir.to_path_buf();
        let mut rest = args;
        let (command, args) = loop {
            match rest {
                [flag, path, tail @ ..] if flag.text == "-C" && !path.expands => {
                    match self.directory(&dir, path) {
                        Some(next) => {
                            dir = next;
                            rest = tail;
                        }
                        None => return false,
                    }
                }
                [flag, tail @ ..]
                    if matches!(
                        flag.text.as_str(),
                        "--no-pager" | "-P" | "--no-optional-locks"
                    ) =>
                {
                    rest = tail;
                }
                [flag] if matches!(flag.text.as_str(), "--version" | "-v") => return true,
                [command, args @ ..] if !command.starts_with('-') => {
                    break (command.text.as_str(), args);
                }
                _ => return false,
            }
        };
        if !self.repository(&dir) {
            return false;
        }
        let shows = |args: &[Word]| {
            if long(args, &["output", "ext-diff", "show-signature"]) {
                return false;
            }
            let mut options = true;
            let mut index = 0;
            while index < args.len() {
                let arg = &args[index];
                index += 1;
                if options && arg.text == "--" {
                    options = false;
                    continue;
                }
                if options && arg.text.starts_with("--") && arg.text != "--" {
                    let option = &arg.text[2..];
                    let (name, value) = match option.split_once('=') {
                        Some((name, value)) => (name, Some(value)),
                        None => (option, None),
                    };
                    if name == "pretty" {
                        if arg.expands {
                            return false;
                        }
                        // `--pretty` takes an optional `=<format>` value; bare `--pretty`
                        // uses the default format and never consumes the following argument.
                        continue;
                    }
                    if name == "format" {
                        // `--format=<format>` requires an attached value in Git.
                        if value.is_none() || arg.expands {
                            return false;
                        }
                        continue;
                    }
                    if matches!(
                        name,
                        "grep" | "author" | "committer" | "since" | "until" | "after" | "before"
                    ) {
                        if arg.expands {
                            return false;
                        }
                        if value.is_none() {
                            if args.get(index).is_none_or(|next| next.expands) {
                                return false;
                            }
                            index += 1;
                        }
                        continue;
                    }
                    if !self.argument(&dir, arg) {
                        return false;
                    }
                    continue;
                }
                if options && arg.text.starts_with('-') && arg.text != "-" {
                    let cluster = &arg.text[1..];
                    if cluster.starts_with('S') || cluster.starts_with('G') {
                        if arg.expands {
                            return false;
                        }
                        if cluster.len() == 1 {
                            if args.get(index).is_none_or(|next| next.expands) {
                                return false;
                            }
                            index += 1;
                        }
                        continue;
                    }
                    if !self.argument(&dir, arg) {
                        return false;
                    }
                    continue;
                }
                if !self.inside(&dir, arg.text.as_str(), arg.expands) {
                    return false;
                }
            }
            true
        };
        match command {
            "status" | "rev-parse" | "ls-files" | "ls-tree" | "describe" | "merge-base"
            | "show-ref" | "for-each-ref" | "check-ignore" | "name-rev" | "count-objects" => {
                self.files(&dir, args)
            }
            "blame" | "rev-list" => {
                !long(args, &["output", "ext-diff", "show-signature"]) && self.files(&dir, args)
            }
            "diff" | "log" | "show" | "shortlog" | "diff-tree" | "diff-index" | "diff-files" => {
                shows(args)
            }
            "cat-file" => {
                !short(args, &['w'])
                    && !long(args, &["filters", "textconv", "output"])
                    && self.files(&dir, args)
            }
            "reflog" => match args {
                [verb, rest @ ..] if verb.text == "show" => shows(rest),
                [] => shows(args),
                [flag, ..]
                    if flag.text.starts_with('-')
                        && args
                            .iter()
                            .take_while(|arg| arg.text != "--")
                            .all(|arg| {
                                !matches!(arg.text.as_str(), "expire" | "delete" | "write")
                            }) =>
                {
                    shows(args)
                }
                _ => false,
            },
            "config" => self.git_config(&dir, args),
            "grep" => {
                !short(args, &['O'])
                    && !long(args, &["open-files-in-pager"])
                    && self.files(&dir, args)
            }
            "branch" => {
                args.iter().all(|arg| !arg.expands) && lists(args, &BRANCH_FLAGS, &BRANCH_FILTERS)
            }
            "tag" => args.iter().all(|arg| !arg.expands) && lists(args, &TAG_FLAGS, &TAG_FILTERS),
            "remote" => match args {
                [verb, rest @ ..] if verb.text == "get-url" => rest.iter().all(|arg| {
                    !arg.expands
                        && (!arg.starts_with('-')
                            || matches!(arg.text.as_str(), "--push" | "--all"))
                }),
                flags => flags
                    .iter()
                    .all(|arg| !arg.expands && matches!(arg.text.as_str(), "-v" | "--verbose")),
            },
            "stash" => match args {
                [verb, rest @ ..] if verb.text == "list" || verb.text == "show" => shows(rest),
                _ => false,
            },
            "worktree" => match args {
                [verb, rest @ ..] if verb.text == "list" => rest.iter().all(|arg| {
                    !arg.expands
                        && matches!(arg.text.as_str(), "--porcelain" | "-v" | "--verbose" | "-z")
                }),
                _ => false,
            },
            _ => false,
        }
    }

    fn git_config(&self, dir: &Path, args: &[Word]) -> bool {
        let opts = args.split(|arg| arg.text == "--").next().unwrap_or(args);
        if opts.first().is_some_and(|arg| {
            matches!(
                arg.text.as_str(),
                "set" | "unset" | "rename-section" | "remove-section" | "edit" | "write"
            )
        }) {
            return false;
        }
        if short(opts, &['e'])
            || long(
                opts,
                &[
                    "global",
                    "system",
                    "includes",
                    "add",
                    "replace-all",
                    "unset",
                    "unset-all",
                    "rename-section",
                    "remove-section",
                    "edit",
                    "comment",
                ],
            )
        {
            return false;
        }
        let read = opts.iter().any(|arg| {
            matches!(
                arg.text.as_str(),
                "--get"
                    | "--get-all"
                    | "--get-regexp"
                    | "--get-color"
                    | "--get-colorbool"
                    | "--list"
                    | "-l"
            )
        }) || opts
            .first()
            .is_some_and(|arg| matches!(arg.text.as_str(), "get" | "list"));
        let workspace_scope = exact_long(opts, &["local", "worktree", "blob"])
            || short(opts, &['f'])
            || exact_long(opts, &["file"]);
        read && workspace_scope && exact_long(opts, &["no-includes"]) && self.files(dir, args)
    }
}

/// Whether `printf` only formats its arguments: no option may appear before
/// `--`, and a leading `-...` format string needs that `--`.
fn printf_reads(args: &[Word]) -> bool {
    let args = match args.first() {
        Some(first) if first.text == "--" => &args[1..],
        Some(first) if first.starts_with('-') && first.text != "-" => return false,
        _ => args,
    };
    !args.is_empty()
}

fn uname_flags(args: &[Word]) -> bool {
    const SHORT: &str = "amsrvnpio";
    args.iter().all(|arg| {
        if let Some(long) = arg.strip_prefix("--") {
            matches!(
                long,
                "all"
                    | "machine"
                    | "kernel-name"
                    | "kernel-release"
                    | "nodename"
                    | "kernel-version"
                    | "processor"
                    | "hardware-platform"
                    | "operating-system"
                    | "help"
                    | "version"
            )
        } else if let Some(flags) = arg.strip_prefix('-') {
            !flags.is_empty() && flags.chars().all(|flag| SHORT.contains(flag))
        } else {
            false
        }
    })
}

fn id_flags(args: &[Word]) -> bool {
    const SHORT: &str = "ugGnrZ";
    args.iter().all(|arg| {
        if let Some(long) = arg.strip_prefix("--") {
            matches!(
                long,
                "user" | "group" | "groups" | "name" | "real" | "context"
            )
        } else if let Some(flags) = arg.strip_prefix('-') {
            !flags.is_empty() && flags.chars().all(|flag| SHORT.contains(flag))
        } else {
            false
        }
    })
}

fn version_query(program: &str, args: &[Word]) -> bool {
    let [flag] = args else {
        return false;
    };
    match flag.text.as_str() {
        "--version" | "-V" => true,
        "-v" => matches!(program, "node" | "pnpm" | "npm"),
        _ => false,
    }
}

/// Whether any short option of `args` holds one of `letters`.
fn short(args: &[Word], letters: &[char]) -> bool {
    args.iter()
        .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains(letters))
}

/// Whether any long option of `args` is one of `names` or an abbreviation of
/// one, as `getopt_long` accepts them.
fn long(args: &[Word], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        arg.strip_prefix("--").is_some_and(|option| {
            let name = option.split('=').next().unwrap_or(option);
            !name.is_empty() && names.iter().any(|known| known.starts_with(name))
        })
    })
}

/// Whether any long option of `args` names one of `names` exactly.
fn exact_long(args: &[Word], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        arg.strip_prefix("--").is_some_and(|option| {
            let name = option.split('=').next().unwrap_or(option);
            names.contains(&name)
        })
    })
}

/// Whether `git branch` or `git tag` only lists: every option is one of
/// `flags` or `filters`, and a name follows only a filter, which takes it as
/// a pattern or a commit.
fn lists(args: &[Word], flags: &[&str], filters: &[&str]) -> bool {
    let mut filtered = false;
    args.iter().all(|arg| {
        if !arg.starts_with('-') {
            return filtered;
        }
        let name = arg.split('=').next().unwrap_or(arg);
        if filters.contains(&name) {
            filtered = true;
            return true;
        }
        flags.contains(&name)
    })
}

/// Whether a `sed` script only prints numbered lines: `10p`, `5,20p`, `1,$p`
/// or `3,+4p`, joined by `;`.
fn prints_lines(script: &str) -> bool {
    let line = |text: &str| {
        text == "$" || (!text.is_empty() && text.bytes().all(|digit| digit.is_ascii_digit()))
    };
    script.split(';').all(|part| {
        let Some(range) = part.trim().strip_suffix('p') else {
            return false;
        };
        match range.split_once(',') {
            Some((first, last)) => {
                let last = last.trim();
                line(first.trim()) && line(last.strip_prefix('+').unwrap_or(last)) && last != "+$"
            }
            None => line(range.trim()),
        }
    })
}

/// Links followed for one path before the rest counts as written, as the
/// kernel stops at a loop.
const MAX_LINKS: usize = 40;

/// Whether the last component `pattern` of a word may name `..` when the
/// shell expands it: bash before 5.2 and dash match `.*` and `.?` to it. A
/// leading dot is matched only by a dot.
pub fn names_parent(pattern: &str) -> bool {
    pattern.starts_with('.') && pattern.contains(['*', '?', '[']) && glob_matches(pattern, "..")
}

/// Whether the shell pattern `pattern` matches `name`: `*`, `?` and bracket
/// expressions, as filename expansion reads them.
fn glob_matches(pattern: &str, name: &str) -> bool {
    fn bracket(pattern: &[char], c: char) -> Option<(bool, usize)> {
        let mut index = 1;
        let negated = matches!(pattern.get(index), Some('!' | '^'));
        if negated {
            index += 1;
        }
        let mut matched = false;
        let mut first = true;
        while let Some(&start) = pattern.get(index) {
            if start == ']' && !first {
                return Some((matched != negated, index + 1));
            }
            first = false;
            if pattern.get(index + 1) == Some(&'-')
                && pattern.get(index + 2).is_some_and(|end| *end != ']')
            {
                let end = pattern[index + 2];
                matched |= start <= c && c <= end;
                index += 3;
            } else {
                matched |= start == c;
                index += 1;
            }
        }
        None
    }
    fn matches(pattern: &[char], name: &[char]) -> bool {
        match pattern.first() {
            None => name.is_empty(),
            Some('*') => (0..=name.len()).any(|skip| matches(&pattern[1..], &name[skip..])),
            Some('?') => !name.is_empty() && matches(&pattern[1..], &name[1..]),
            Some('[') => match (
                name.first(),
                bracket(pattern, name.first().copied().unwrap_or('\0')),
            ) {
                (Some(_), Some((true, used))) => matches(&pattern[used..], &name[1..]),
                (_, Some((false, _))) | (None, Some(_)) => false,
                (_, None) => name.first() == Some(&'[') && matches(&pattern[1..], &name[1..]),
            },
            Some(c) => name.first() == Some(c) && matches(&pattern[1..], &name[1..]),
        }
    }
    // A run of `*` matches as one does, so the recursion stays as deep as
    // `name` is long however many a word holds.
    let mut chars: Vec<char> = Vec::new();
    for c in pattern.chars() {
        if c != '*' || chars.last() != Some(&'*') {
            chars.push(c);
        }
    }
    let name: Vec<char> = name.chars().collect();
    matches(&chars, &name)
}

/// `path` with the symbolic links of its longest existing prefix settled.
pub fn canonical(path: PathBuf) -> PathBuf {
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

pub fn normalize(path: &Path) -> PathBuf {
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

/// `path` as the kernel resolves it: a symbolic link is settled where it
/// stands, so a `..` after it leaves the link's target, not the link; a link
/// whose target does not exist yet leads there, as a write through it would.
/// A part that does not exist is kept as written.
pub fn physical(path: &Path) -> PathBuf {
    let mut links = MAX_LINKS;
    settle(path, &mut links)
}

/// `path` settled with at most `links` more links followed, shared by every
/// part of it: a link that leads back through itself would otherwise be
/// followed again from each part.
fn settle(path: &Path, links: &mut usize) -> PathBuf {
    let mut real = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                real.pop();
            }
            Component::CurDir => {}
            Component::Normal(name) => {
                let next = real.join(name);
                real = match std::fs::canonicalize(&next) {
                    Ok(resolved) => resolved,
                    Err(_) => match std::fs::read_link(&next) {
                        Ok(target) if *links > 0 => {
                            *links -= 1;
                            settle(&real.join(target), links)
                        }
                        _ => next,
                    },
                };
            }
            other => real.push(other.as_os_str()),
        }
    }
    real
}
