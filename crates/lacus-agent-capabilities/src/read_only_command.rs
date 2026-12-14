//! The rule for a command that only reads inside the workspace ([ADR
//! 024](../../../docs/adr/024-read-only-commands.md)): an `exec` script of plain
//! commands from a fixed list that only read there. Permission applies it under
//! the `read-only`, `ask` and `workspace-write` presets, which run such a call
//! without asking. Under `auto`, AutoReview applies it after its reserved check
//! ([AutoReview §3.3](../../../docs/design/plugins/AutoReview.md#33-read-only-commands)).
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
/// executor.
pub fn admits(
    call: &ApprovalCallData,
    risk: Option<&str>,
    workspace: &Path,
    home: Option<&Path>,
) -> bool {
    if !cfg!(unix) || risk != Some("execute_process") || call.name != "exec" {
        return false;
    }
    let Some(script) = call.input.get("command").and_then(Value::as_str) else {
        return false;
    };
    if script.len() > SCRIPT_BYTES {
        return false;
    }
    let scope = Scope {
        workspace: canonical(normalize(workspace)),
        home: home.map(|home| canonical(normalize(home))),
    };
    let start = match call.input.get("cwd").and_then(Value::as_str) {
        Some(cwd) => scope.directory(&scope.workspace, cwd),
        None => Some(scope.workspace.clone()),
    };
    let (Some(mut dir), Some(commands)) = (start, plain(script)) else {
        return false;
    };
    // A command runs where a `cd` before it went only when nothing but `&&`
    // and `|` joins them, and when that `cd` could not be skipped: after
    // `||`, or after `;` once the `cd` may have failed, the command may run
    // where the script started.
    let (mut piped, mut moved, mut joined) = (false, false, Link::Then);
    !commands.is_empty()
        && commands.iter().all(|command| {
            let cd = command.words.first().is_some_and(|word| word.text == "cd");
            if (cd && joined == Link::Or) || (moved && matches!(joined, Link::Or | Link::Then)) {
                return false;
            }
            moved |= cd;
            let reads = scope.reads(&mut dir, command, piped);
            piped = command.next == Link::Pipe;
            joined = command.next;
            reads
        })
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
                chars.next_if_eq(&'>');
                if chars.next_if_eq(&'&').is_some() {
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
                reader.expands |= WILDCARDS.contains(&c) && (c != '~' || reader.started);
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

    /// `grep`-style arguments. The pattern is not a file: it is the first
    /// operand when only options from `flags`, which take no value, precede
    /// it and no option gives the pattern, as `-e`, `-f` and `patterned` do.
    fn searches(&self, dir: &Path, args: &[Word], flags: &str, patterned: &[&str]) -> bool {
        let pattern = args
            .iter()
            .position(|arg| !arg.starts_with('-') || arg.text == "-")
            .filter(|&index| {
                !short(args, &['e', 'f'])
                    && !long(args, patterned)
                    && args[..index]
                        .iter()
                        .all(|option| option[1..].chars().all(|letter| flags.contains(letter)))
            });
        match pattern {
            Some(index) => self.files(dir, &args[..index]) && self.files(dir, &args[index + 1..]),
            None => self.files(dir, args),
        }
    }

    /// Whether one command only reads inside the workspace. `cd` moves `dir`
    /// for the commands after it.
    fn reads(&self, dir: &mut PathBuf, command: &Command, piped: bool) -> bool {
        let Some((program, args)) = command.words.split_first() else {
            return false;
        };
        match program.text.as_str() {
            // `cd` must succeed for the paths after it to be read from where
            // this check places them, so only `&&` may follow it. A bare name
            // could come from `CDPATH`.
            "cd" => {
                let [target] = args else {
                    return false;
                };
                if piped
                    || !matches!(command.next, Link::And | Link::End)
                    || !target.starts_with(['/', '.', '~'])
                {
                    return false;
                }
                match self.directory(dir, target) {
                    Some(next) => {
                        *dir = next;
                        true
                    }
                    None => false,
                }
            }
            "echo" | "printf" | "which" | "basename" | "dirname" | "tr" | "true" | "false" => true,
            "pwd" | "uniq" => args.iter().all(|arg| arg.starts_with('-')),
            "date" => args.iter().all(|arg| {
                arg.starts_with('+')
                    || arg.starts_with("-I")
                    || arg.starts_with("--iso-8601")
                    || arg.starts_with("--rfc-3339=")
                    || matches!(
                        arg.text.as_str(),
                        "-u" | "-R" | "--utc" | "--universal" | "--rfc-email"
                    )
            }),
            "ls" | "cat" | "head" | "tail" | "stat" | "nl" | "cut" | "test" | "[" => {
                self.files(dir, args)
            }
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
                    && self.searches(dir, args, GREP_FLAGS, &["regexp", "file"])
            }
            "rg" => {
                !short(args, &['L'])
                    && !long(args, &["follow", "pre", "pre-glob", "hostname-bin"])
                    && self.searches(
                        dir,
                        args,
                        RG_FLAGS,
                        &["regexp", "file", "files", "type-list"],
                    )
            }
            "find" => {
                !args
                    .iter()
                    .any(|arg| FIND_ACTIONS.contains(&arg.text.as_str()))
                    && self.files(dir, args)
            }
            "sed" => match args {
                [quiet, script, files @ ..] if quiet.text == "-n" && prints_lines(script) => files
                    .iter()
                    .all(|file| !file.starts_with('-') && self.inside(dir, file, file.expands)),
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
                [flag, path, tail @ ..] if flag.text == "-C" => match self.directory(&dir, path) {
                    Some(next) => {
                        dir = next;
                        rest = tail;
                    }
                    None => return false,
                },
                [flag, tail @ ..]
                    if matches!(
                        flag.text.as_str(),
                        "--no-pager" | "-P" | "--no-optional-locks"
                    ) =>
                {
                    rest = tail;
                }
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
            !long(args, &["output", "ext-diff", "show-signature"]) && self.files(&dir, args)
        };
        match command {
            "status" | "rev-parse" | "ls-files" | "ls-tree" | "blame" | "describe"
            | "merge-base" | "rev-list" | "show-ref" | "for-each-ref" => self.files(&dir, args),
            "diff" | "log" | "show" => shows(args),
            "grep" => {
                !short(args, &['O'])
                    && !long(args, &["open-files-in-pager"])
                    && self.files(&dir, args)
            }
            "branch" => lists(args, &BRANCH_FLAGS, &BRANCH_FILTERS),
            "tag" => lists(args, &TAG_FLAGS, &TAG_FILTERS),
            "remote" => match args {
                [verb, rest @ ..] if verb.text == "get-url" => rest.iter().all(|arg| {
                    !arg.starts_with('-') || matches!(arg.text.as_str(), "--push" | "--all")
                }),
                flags => flags
                    .iter()
                    .all(|arg| matches!(arg.text.as_str(), "-v" | "--verbose")),
            },
            "stash" => match args {
                [verb, rest @ ..] if verb.text == "list" || verb.text == "show" => shows(rest),
                _ => false,
            },
            "worktree" => match args {
                [verb, rest @ ..] if verb.text == "list" => rest.iter().all(|arg| {
                    matches!(arg.text.as_str(), "--porcelain" | "-v" | "--verbose" | "-z")
                }),
                _ => false,
            },
            _ => false,
        }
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
