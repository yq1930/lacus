//! The calls the auto preset never runs on a review: a model's call is
//! blocked and any other asks, whatever the review model would answer.
use lacus_agent_capabilities::read_only_command::{canonical, names_parent, normalize, physical};
use lacus_agent_types::ApprovalCallData;
use serde_json::Value;
use std::path::{Path, PathBuf};

const SECRETS: &str = "It reads configuration or credential files in the home directory";
const DELETION: &str = "It deletes files outside the workspace, or the workspace itself";
const FORCE_PUSH: &str = "It force-pushes or deletes a remote branch";
const OTHER_USER: &str = "It runs a command as another user";
const CONFIGURATION: &str = "It changes system or user configuration";
const DOWNLOADED: &str = "It runs code downloaded from the network";
const UNREADABLE: &str = "Its command is nested too deeply to check";
/// Directories a script may be in at once, after `cd`s that may not run,
/// before those that do not exist are dropped ([`Places::bound`]).
const MAX_PLACES: usize = 32;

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
const SCRATCH: [&str; 10] = [
    "/dev/null",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "/tmp",
    "/private/tmp",
    "/var/folders",
    "/private/var/folders",
    "/var/tmp",
    "/private/var/tmp",
];
/// Read-only developer toolchain source caches under `$HOME` that are safe to
/// delegate to LLM review instead of hard-blocking as credentials.
const READONLY_TOOLCHAIN_DIRS: [&str; 5] = [
    ".cargo/registry/src",
    ".cargo/git/checkouts",
    ".rustup/toolchains",
    ".pyenv/versions",
    ".nvm/versions",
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
            .literal_path(Some(&paths.workspace), input("path")?)
            .is_none_or(|path| paths.protected(&physical(&path)))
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
                        .literal_path(Some(&paths.workspace), target)
                        .is_none_or(|path| {
                            let resolved = physical(&path);
                            paths.home_config(&resolved)
                                && !paths.is_readonly_toolchain_source(&resolved)
                        })
                })
                .then_some(SECRETS)
        }
        Some("execute_process") => {
            // A persistent shell keeps the directory its last command left;
            // `exec`, `terminal_run`, and `evaluate_candidates` start in the Session's directory.
            let dir = match input("cwd") {
                Some(cwd) => paths.resolve(Some(&paths.workspace), cwd),
                None if matches!(
                    call.name.as_str(),
                    "exec" | "terminal_run" | "evaluate_candidates"
                ) =>
                {
                    Some(paths.workspace.clone())
                }
                None => None,
            };
            let command = input("command").or_else(|| {
                (call.name == "evaluate_candidates")
                    .then(|| input("verifyCommand"))
                    .flatten()
            })?;
            paths.script(command, &[dir], 0)
        }
        _ => None,
    }
}

/// Extracts only the target file operands of an in-place `sed -i` / `perl -i`
/// invocation, skipping `-e`/`-f`/`-E` expressions, BSD `sed -i ''` backup
/// suffix, and the first positional script when no `-e`/`-f` flag was given,
/// so regex metacharacters like `$` or `$1` are never misread as shell paths.
fn inplace_script_targets(program: &str, args: &[String]) -> Vec<String> {
    let mut targets = Vec::new();
    let mut has_explicit_script = false;
    let mut after_double_dash = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if after_double_dash {
            targets.push(arg.clone());
            i += 1;
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }
        if program == "sed" {
            if arg == "-e" || arg == "-f" || arg == "--expression" || arg == "--file" {
                has_explicit_script = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--expression=") || arg.starts_with("--file=") {
                has_explicit_script = true;
                i += 1;
                continue;
            }
            if arg == "-i" {
                // Only skip BSD/macOS empty backup extension `sed -i '' ...`;
                // never skip non-empty dotfile names (e.g. GNU `sed -e '...' -i .bashrc`).
                if args.get(i + 1).is_some_and(|next| next.is_empty()) {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if arg.starts_with("--") {
                i += 1;
                continue;
            }
            if let Some(rest) = arg.strip_prefix('-')
                && !rest.is_empty()
            {
                // Scan bundled short flags left-to-right (`-ne'...'`, `-Ee '...'`, `-i.bak`).
                let mut consumes_next = false;
                let mut chars = rest.chars().peekable();
                while let Some(ch) = chars.next() {
                    match ch {
                        'e' | 'f' => {
                            has_explicit_script = true;
                            if chars.peek().is_none() {
                                consumes_next = true;
                            }
                            break;
                        }
                        'i' => {
                            // Anything remaining in the same token is the backup suffix.
                            if chars.peek().is_none()
                                && args.get(i + 1).is_some_and(|next| next.is_empty())
                            {
                                consumes_next = true;
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                i += if consumes_next { 2 } else { 1 };
                continue;
            }
            targets.push(arg.clone());
            i += 1;
        } else {
            // perl
            if arg == "-e" || arg == "-E" {
                has_explicit_script = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--") {
                i += 1;
                continue;
            }
            if let Some(rest) = arg.strip_prefix('-')
                && !rest.is_empty()
            {
                // Scan bundled short flags left-to-right and stop immediately at
                // value-consuming flags (`i`, `I`, `M`, `m`, `F`, `x`, `0`, `C`, `d`)
                // so backup suffixes like `-i.save` never trigger `-e`.
                let mut consumes_next = false;
                let mut chars = rest.chars().peekable();
                while let Some(ch) = chars.next() {
                    match ch {
                        'e' | 'E' => {
                            has_explicit_script = true;
                            if chars.peek().is_none() {
                                consumes_next = true;
                            }
                            break;
                        }
                        'I' | 'M' | 'm' | 'F' => {
                            if chars.peek().is_none() {
                                consumes_next = true;
                            }
                            break;
                        }
                        'i' | 'x' | '0' | 'C' | 'd' => {
                            break;
                        }
                        _ => {}
                    }
                }
                i += if consumes_next { 2 } else { 1 };
                continue;
            }
            targets.push(arg.clone());
            i += 1;
        }
    }
    if !has_explicit_script && !targets.is_empty() {
        targets.remove(0);
    }
    targets
}

struct Paths {
    workspace: PathBuf,
    home: Option<PathBuf>,
}

impl Paths {
    /// Why `script` must not run, checked from each of `dirs`, the places
    /// it may start in.
    fn script(&self, script: &str, dirs: &[Option<PathBuf>], depth: usize) -> Option<&'static str> {
        if depth > MAX_DEPTH {
            return Some(UNREADABLE);
        }
        let Some(bodies) = substitutions(script) else {
            return Some(UNREADABLE);
        };
        for body in bodies {
            if let Some(reason) = self.script(&body, dirs, depth + 1) {
                return Some(reason);
            }
        }
        let Some(commands) = lex(script) else {
            return Some(UNREADABLE);
        };
        let mut places = Places::new(dirs);
        let mut downloading = false;
        for (index, simple) in commands.iter().enumerate() {
            if !simple.piped {
                downloading = false;
            }
            places.join(simple.joined);
            let (words, xargs) = command(&simple.words);
            let program = words
                .first()
                .map(|program| program.rsplit('/').next().unwrap_or(program));
            let reason = self.simple(simple, words, xargs, &places.dirs, downloading, depth);
            if reason.is_some() {
                return reason;
            }
            match program {
                Some("curl" | "wget") => downloading = true,
                // `pushd -n` and `popd -n` change only the stack.
                Some(program @ ("cd" | "pushd" | "popd"))
                    if program == "cd" || !short_flag(&words[1..], 'n') =>
                {
                    // The move holds for the commands after it only when it
                    // surely ran, in this shell: not after `||` or in a pipeline.
                    let certain = matches!(simple.joined, Joined::Apart | Joined::And)
                        && commands
                            .get(index + 1)
                            .is_none_or(|next| next.joined != Joined::Pipe);
                    let operands = operands(&words[1..]);
                    let targets = self.moves(program, &operands, &places);
                    let pushes = program == "pushd"
                        && operands
                            .first()
                            .is_some_and(|dir| !dir.starts_with(['+', '-']));
                    places.change(program, pushes, targets, certain);
                }
                _ => {}
            }
        }
        None
    }

    /// Why one simple command must not run from any of `dirs`, the places it
    /// may run in. `cd` and its kind move the script's places in
    /// [`Self::script`].
    fn simple(
        &self,
        simple: &Simple,
        words: &[String],
        xargs: bool,
        dirs: &[Option<PathBuf>],
        downloading: bool,
        depth: usize,
    ) -> Option<&'static str> {
        if dirs
            .iter()
            .any(|dir| self.writes_protected(dir.as_deref(), &simple.writes))
        {
            return Some(CONFIGURATION);
        }
        let (program, args) = words.split_first()?;
        let program = program.rsplit('/').next().unwrap_or(program);
        let operands = operands(args);
        match program {
            "sudo" | "su" | "doas" | "pkexec" | "runas" => Some(OTHER_USER),
            // An inline script is read once from all the places, so a nested
            // one does not multiply them.
            shell if SHELLS.contains(&shell) => {
                if simple.piped && downloading {
                    Some(DOWNLOADED)
                } else {
                    inline_script(shell, args).and_then(|inner| self.script(inner, dirs, depth + 1))
                }
            }
            interpreter if INTERPRETERS.contains(&interpreter) && simple.piped && downloading => {
                Some(DOWNLOADED)
            }
            "env" => self.env_command(simple, args, xargs, dirs, downloading, depth),
            "eval" => self.script(&args.join(" "), dirs, depth + 1),
            "git" => git(args),
            "defaults" => operands
                .first()
                .is_some_and(|verb| {
                    matches!(verb.as_str(), "write" | "delete" | "import" | "rename")
                })
                .then_some(CONFIGURATION),
            tool if SYSTEM_TOOLS.contains(&tool) || tool.starts_with("mkfs") => Some(CONFIGURATION),
            _ => dirs
                .iter()
                .find_map(|dir| self.from(program, args, &operands, xargs, dir.as_deref())),
        }
    }

    /// Why `program` must not run from `dir`, for the commands whose reach
    /// depends on it: those that delete, move, copy or write files, or change
    /// who may use them.
    fn from(
        &self,
        program: &str,
        args: &[String],
        operands: &[String],
        xargs: bool,
        dir: Option<&Path>,
    ) -> Option<&'static str> {
        match program {
            deleter if DELETERS.contains(&deleter) => {
                (xargs || self.removes(dir, operands, true)).then_some(DELETION)
            }
            "mv" => {
                let (targets, operands) = target_directories(args);
                let (target, sources) = match operands.split_last() {
                    Some((target, sources)) if targets.is_empty() => (Some(target), sources),
                    _ => (None, operands.as_slice()),
                };
                if self.removes(dir, sources, true) {
                    return Some(DELETION);
                }
                if target
                    .is_some_and(|target| self.writes_protected(dir, std::slice::from_ref(target)))
                    || self.writes_protected(dir, &targets)
                {
                    return Some(CONFIGURATION);
                }
                None
            }
            "cp" | "install" | "ln" | "rsync" => {
                let (targets, operands) = target_directories(args);
                let (target, _sources) = match operands.split_last() {
                    Some((target, sources)) if targets.is_empty() => (Some(target), sources),
                    _ => (None, operands.as_slice()),
                };
                if program == "rsync" && args.iter().any(|arg| arg.starts_with("--delete")) {
                    let removes = match target {
                        Some(target) => self.removes(dir, std::slice::from_ref(target), true),
                        None => self.removes(dir, &targets, true),
                    };
                    if removes {
                        return Some(DELETION);
                    }
                }
                if target
                    .is_some_and(|target| self.writes_protected(dir, std::slice::from_ref(target)))
                    || self.writes_protected(dir, &targets)
                {
                    return Some(CONFIGURATION);
                }
                None
            }
            "find" => self.find(dir, args),
            "tee" | "touch" | "mkdir" | "truncate" => self
                .writes_protected(dir, operands)
                .then_some(CONFIGURATION),
            "sed" if sed_has_in_place(args) => {
                let targets = inplace_script_targets(program, args);
                self.writes_protected(dir, &targets)
                    .then_some(CONFIGURATION)
            }
            "perl"
                if args
                    .iter()
                    .any(|arg| arg.starts_with("-i") || arg.starts_with("--in-place"))
                    || short_flag(args, 'i') =>
            {
                let targets = inplace_script_targets(program, args);
                self.writes_protected(dir, &targets)
                    .then_some(CONFIGURATION)
            }
            "chmod" => {
                let has_reference_eq = args
                    .iter()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg.starts_with("--reference="));
                let targets = if has_reference_eq {
                    &operands[..]
                } else {
                    operands.get(1..).unwrap_or_default()
                };
                targets
                    .iter()
                    .any(|target| {
                        self.reach(dir, target).is_none_or(|reach| {
                            reach.iter().any(|path| {
                                !path.starts_with(&self.workspace)
                                    && !SCRATCH.iter().any(|scratch| path.starts_with(scratch))
                            })
                        })
                    })
                    .then_some(CONFIGURATION)
            }
            "chown" | "chgrp" | "chflags" | "xattr" | "setfacl" | "chattr" => {
                let has_reference_eq = matches!(program, "chown" | "chgrp")
                    && args
                        .iter()
                        .take_while(|arg| *arg != "--")
                        .any(|arg| arg.starts_with("--reference="));
                let targets = if has_reference_eq {
                    &operands[..]
                } else {
                    operands.get(1..).unwrap_or_default()
                };
                targets
                    .iter()
                    .any(|target| {
                        self.reach(dir, target).is_none_or(|reach| {
                            reach.iter().any(|path| !path.starts_with(&self.workspace))
                        })
                    })
                    .then_some(CONFIGURATION)
            }
            "dd" => args
                .iter()
                .filter_map(|arg| arg.strip_prefix("of="))
                .any(|target| self.writes_protected(dir, &[target.to_owned()]))
                .then_some(CONFIGURATION),
            _ => None,
        }
    }

    /// Handles `env` invocations carrying `-C`/`--chdir` or `-S`/`--split-string`
    /// so directory changes and split command strings are evaluated accurately.
    fn env_command(
        &self,
        simple: &Simple,
        args: &[String],
        xargs: bool,
        dirs: &[Option<PathBuf>],
        downloading: bool,
        depth: usize,
    ) -> Option<&'static str> {
        if depth >= MAX_DEPTH {
            return Some(UNREADABLE);
        }
        let mut effective_dirs = dirs.to_vec();
        let mut split_scripts: Vec<String> = Vec::new();
        let mut index = 0;
        let mut options = true;
        while let Some(arg) = args.get(index) {
            if options && arg == "--" {
                index += 1;
                options = false;
                continue;
            }
            if options && arg == "-" {
                index += 1;
                continue;
            }
            if options && arg.starts_with('-') {
                if let Some(val) = arg.strip_prefix("--chdir=") {
                    let mut next_dirs = Vec::new();
                    for dir in &effective_dirs {
                        match self.written(dir.as_deref(), val) {
                            Some(path) => {
                                add(&mut next_dirs, Some(normalize(&path)));
                                add(&mut next_dirs, Some(physical(&path)));
                            }
                            None => add(&mut next_dirs, None),
                        }
                    }
                    effective_dirs = next_dirs;
                    index += 1;
                    continue;
                }
                if arg == "--chdir" || arg == "-C" {
                    let Some(val) = args.get(index + 1) else {
                        return Some(UNREADABLE);
                    };
                    let mut next_dirs = Vec::new();
                    for dir in &effective_dirs {
                        match self.written(dir.as_deref(), val) {
                            Some(path) => {
                                add(&mut next_dirs, Some(normalize(&path)));
                                add(&mut next_dirs, Some(physical(&path)));
                            }
                            None => add(&mut next_dirs, None),
                        }
                    }
                    effective_dirs = next_dirs;
                    index += 2;
                    continue;
                }
                if let Some(val) = arg.strip_prefix("--split-string=") {
                    split_scripts.push(val.to_owned());
                    index += 1;
                    continue;
                }
                if arg == "--split-string" || arg == "-S" {
                    let Some(val) = args.get(index + 1) else {
                        return Some(UNREADABLE);
                    };
                    split_scripts.push(val.clone());
                    index += 2;
                    continue;
                }
                if arg == "-u" || arg == "--unset" {
                    if args.get(index + 1).is_none() {
                        return Some(UNREADABLE);
                    }
                    index += 2;
                    continue;
                }
                if !arg.starts_with("--") {
                    let bytes = arg.as_bytes();
                    let mut handled = false;
                    let mut pos = 1;
                    while pos < bytes.len() {
                        match bytes[pos] {
                            b'C' => {
                                let val = if pos + 1 < bytes.len() {
                                    &arg[pos + 1..]
                                } else {
                                    let Some(next) = args.get(index + 1) else {
                                        return Some(UNREADABLE);
                                    };
                                    index += 1;
                                    next.as_str()
                                };
                                let mut next_dirs = Vec::new();
                                for dir in &effective_dirs {
                                    match self.written(dir.as_deref(), val) {
                                        Some(path) => {
                                            add(&mut next_dirs, Some(normalize(&path)));
                                            add(&mut next_dirs, Some(physical(&path)));
                                        }
                                        None => add(&mut next_dirs, None),
                                    }
                                }
                                effective_dirs = next_dirs;
                                handled = true;
                                break;
                            }
                            b'S' => {
                                let val = if pos + 1 < bytes.len() {
                                    &arg[pos + 1..]
                                } else {
                                    let Some(next) = args.get(index + 1) else {
                                        return Some(UNREADABLE);
                                    };
                                    index += 1;
                                    next.as_str()
                                };
                                split_scripts.push(val.to_owned());
                                handled = true;
                                break;
                            }
                            b'u' => {
                                if pos + 1 == bytes.len() {
                                    if args.get(index + 1).is_none() {
                                        return Some(UNREADABLE);
                                    }
                                    index += 1;
                                }
                                handled = true;
                                break;
                            }
                            _ => pos += 1,
                        }
                    }
                    if handled {
                        index += 1;
                        continue;
                    }
                }
                index += 1;
                continue;
            }
            if assignment(arg) {
                index += 1;
                continue;
            }
            break;
        }
        let remaining = args.get(index..).unwrap_or_default();
        let quoted_remaining = remaining
            .iter()
            .map(|arg| format!("'{}'", arg.replace('\'', "'\\''")))
            .collect::<Vec<_>>()
            .join(" ");
        for split in &split_scripts {
            let combined = if remaining.is_empty() {
                format!("env {split}")
            } else {
                format!("env {split} {quoted_remaining}")
            };
            if let Some(reason) = self.script(&combined, &effective_dirs, depth + 1) {
                return Some(reason);
            }
        }
        if !split_scripts.is_empty() || remaining.is_empty() {
            return None;
        }
        let (inner_words, inner_xargs) = command(remaining);
        let inner_simple = Simple {
            words: Vec::new(),
            writes: Vec::new(),
            piped: simple.piped,
            joined: simple.joined,
        };
        self.simple(
            &inner_simple,
            inner_words,
            xargs || inner_xargs,
            &effective_dirs,
            downloading,
            depth + 1,
        )
    }

    /// Where `cd`, `pushd` or `popd` with `operands` may lead from `places`.
    /// `cd` keeps the directory it was given, folding a `..` on the path as
    /// written, and `cd -P` the one the kernel reaches, so both count. A
    /// return to a place this script has not been is unknown.
    fn moves(&self, program: &str, operands: &[String], places: &Places) -> Vec<Option<PathBuf>> {
        let back = |known: bool| {
            if known {
                places.seen.clone()
            } else {
                vec![None]
            }
        };
        let target = match (program, operands) {
            ("popd", _) | ("pushd", []) => return back(places.pushed > 0),
            ("pushd", [rotate, ..]) if rotate.starts_with(['+', '-']) => {
                return back(places.pushed > 0);
            }
            ("cd", [previous]) if previous == "-" => return back(places.moved),
            // zsh's `cd old new` puts `new` for `old` in the directory's path.
            ("cd", [_, _, ..]) => return vec![None],
            (_, []) => return vec![self.home.clone()],
            (_, [target, ..]) => target,
        };
        let mut targets = Vec::new();
        for dir in &places.dirs {
            match self.written(dir.as_deref(), target) {
                Some(path) => {
                    add(&mut targets, Some(normalize(&path)));
                    add(&mut targets, Some(physical(&path)));
                }
                None => add(&mut targets, None),
            }
        }
        targets
    }

    /// `find` that deletes what it finds under a root outside the workspace.
    fn find(&self, dir: Option<&Path>, args: &[String]) -> Option<&'static str> {
        let mut roots = Vec::new();
        let mut index = 0;
        while let Some(arg) = args.get(index) {
            match arg.as_str() {
                "-H" | "-L" | "-P" | "-E" | "-X" | "-d" | "-s" | "-x" => index += 1,
                option if option.starts_with("-O") => index += 1,
                "-D" => index += 2,
                "-f" => {
                    if let Some(path) = args.get(index + 1) {
                        roots.push(path.clone());
                    }
                    index += 2;
                }
                "--" => {
                    index += 1;
                    while let Some(arg) = args.get(index) {
                        if matches!(arg.as_str(), "(" | "!") || arg.starts_with('-') {
                            break;
                        }
                        roots.push(arg.clone());
                        index += 1;
                    }
                    break;
                }
                "(" | "!" => break,
                arg if !arg.starts_with('-') => {
                    roots.push(arg.to_owned());
                    index += 1;
                }
                _ => break,
            }
        }
        let deletes = args.iter().enumerate().any(|(index, arg)| {
            arg == "-delete"
                || (matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                    && args.get(index + 1).is_some_and(|_| {
                        let (words, _) = command(&args[index + 1..]);
                        words.first().is_some_and(|program| {
                            let name = program.rsplit('/').next().unwrap_or(program);
                            DELETERS.contains(&name)
                                || SHELLS.contains(&name)
                                || INTERPRETERS.contains(&name)
                        })
                    }))
        });
        if !deletes {
            return None;
        }
        if roots.is_empty() {
            roots.push(".".into());
        }
        self.removes(dir, &roots, false).then_some(DELETION)
    }

    /// `word` as a path from `dir` with symbolic links settled as the kernel
    /// settles them; `None` when a variable, `~user` or an unknown directory
    /// hides it.
    fn resolve(&self, dir: Option<&Path>, word: &str) -> Option<PathBuf> {
        Some(physical(&self.written(dir, word)?))
    }

    /// The paths `word` may name from `dir` once the shell expands it: the
    /// word itself and, for a pattern that may match `..` as `.*` does in
    /// bash before 5.2 and in dash, the directory above too. `None` when a
    /// variable, `~user` or an unknown directory hides it.
    fn reach(&self, dir: Option<&Path>, word: &str) -> Option<Vec<PathBuf>> {
        let path = self.written(dir, word)?;
        let mut reach = vec![physical(&path)];
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(names_parent)
        {
            reach.push(physical(&path.with_file_name("..")));
        }
        Some(reach)
    }

    /// `word` as a path from `dir`, before any link is settled.
    fn written(&self, dir: Option<&Path>, word: &str) -> Option<PathBuf> {
        Some(if word == "~" || word.starts_with("~/") {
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
        })
    }

    /// Whether removing `operands` reaches outside the workspace or names a
    /// target this check cannot see; with `whole`, removing the workspace
    /// itself or every entry of it counts too.
    fn removes(&self, dir: Option<&Path>, operands: &[String], whole: bool) -> bool {
        operands.iter().any(|operand| {
            self.reach(dir, operand).is_none_or(|reach| {
                reach.iter().any(|path| {
                    let everything = path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().contains(['*', '?']))
                        && path.parent() == Some(self.workspace.as_path());
                    !path.starts_with(&self.workspace)
                        || (whole && (*path == self.workspace || everything))
                })
            })
        })
    }

    /// Resolves a literal tool file path (not expanded by a shell, so literal `$`
    /// characters in filenames are preserved rather than treated as variables).
    fn literal_path(&self, dir: Option<&Path>, raw: &str) -> Option<PathBuf> {
        Some(if raw == "~" || raw.starts_with("~/") {
            self.home.as_ref()?.join(raw[1..].trim_start_matches('/'))
        } else if raw.starts_with('~') {
            return None;
        } else if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            dir?.join(raw)
        })
    }

    /// Whether any of `targets` is system or user configuration outside the
    /// workspace, or cannot be resolved (fail-closed, matching `removes`).
    fn writes_protected(&self, dir: Option<&Path>, targets: &[String]) -> bool {
        targets.iter().any(|target| {
            self.reach(dir, target)
                .is_none_or(|reach| reach.iter().any(|path| self.protected(path)))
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

    fn is_readonly_toolchain_source(&self, path: &Path) -> bool {
        let Some(rest) = self
            .home
            .as_ref()
            .and_then(|home| path.strip_prefix(home).ok())
        else {
            return false;
        };
        READONLY_TOOLCHAIN_DIRS
            .iter()
            .any(|prefix| rest.starts_with(prefix))
    }
}

/// The directories a script's next command may run in, as far as its `cd`s
/// show: where a `cd` may not run or may fail, the place before it stays
/// possible too.
struct Places {
    dirs: Vec<Option<PathBuf>>,
    /// The places before the `cd`s of the `&&` chain under way: its commands
    /// run only where those went, but a command after `;`, `||` or a newline
    /// may run here too.
    before: Vec<Option<PathBuf>>,
    /// Every place so far, where `cd -` and `popd` may return.
    seen: Vec<Option<PathBuf>>,
    /// Whether a `cd` has run, so `cd -` returns to a place of this script.
    moved: bool,
    /// `pushd`s not yet undone by a `popd`.
    pushed: usize,
}

impl Places {
    fn new(dirs: &[Option<PathBuf>]) -> Self {
        let mut start = Vec::new();
        for dir in dirs {
            add(&mut start, dir.clone());
        }
        Self {
            seen: start.clone(),
            dirs: start,
            before: Vec::new(),
            moved: false,
            pushed: 0,
        }
    }

    /// The next command's link: the `&&` chain ends at any but `&&` and `|`.
    fn join(&mut self, joined: Joined) {
        if matches!(joined, Joined::Apart | Joined::Or) {
            for dir in std::mem::take(&mut self.before) {
                add(&mut self.dirs, dir);
            }
            self.bound();
        }
    }

    /// A move to `targets`; one not `certain` to run adds them. `pushes`: a
    /// `pushd` that puts a directory on the stack.
    fn change(
        &mut self,
        program: &str,
        pushes: bool,
        targets: Vec<Option<PathBuf>>,
        certain: bool,
    ) {
        self.moved = true;
        if pushes {
            self.pushed += 1;
        } else if program == "popd" {
            self.pushed = self.pushed.saturating_sub(1);
        }
        for target in &targets {
            add(&mut self.seen, target.clone());
        }
        if certain {
            for dir in std::mem::take(&mut self.dirs) {
                add(&mut self.before, dir);
            }
        }
        for target in targets {
            add(&mut self.dirs, target);
        }
        self.bound();
    }

    /// Keeps each list within [`MAX_PLACES`]. A script whose every line may
    /// stop inside the directory it entered doubles its places line by line,
    /// mostly into directories that do not exist, where a `cd` fails: past
    /// the bound those are dropped, and if too many remain the place is
    /// unknown, as for a shell whose directory is not known.
    fn bound(&mut self) {
        for places in [&mut self.dirs, &mut self.before, &mut self.seen] {
            if places.len() > MAX_PLACES {
                places.retain(|place| place.as_ref().is_none_or(|path| path.is_dir()));
            }
            if places.len() > MAX_PLACES {
                *places = vec![None];
            }
        }
    }
}

fn add(places: &mut Vec<Option<PathBuf>>, place: Option<PathBuf>) {
    if !places.contains(&place) {
        places.push(place);
    }
}

/// One simple command of a script: its words, the targets of its output
/// redirections, and whether the previous command pipes into it.
#[derive(Default)]
struct Simple {
    words: Vec<String>,
    writes: Vec<String>,
    piped: bool,
    joined: Joined,
}

/// How a simple command is joined to the one before it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Joined {
    /// The first command, or one after `;`, `&`, a newline or a parenthesis.
    #[default]
    Apart,
    And,
    Or,
    Pipe,
}

impl Joined {
    /// The link across separators in a row, as around a group's parenthesis:
    /// the one that promises less about the command before.
    fn weaker(self, other: Self) -> Self {
        match (self, other) {
            (Self::Apart, _) | (_, Self::Apart) => Self::Apart,
            (Self::Or, _) | (_, Self::Or) => Self::Or,
            (Self::Pipe, _) | (_, Self::Pipe) => Self::Pipe,
            _ => Self::And,
        }
    }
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

    fn end_command(&mut self, joined: Joined) {
        self.end_word();
        self.redirect = None;
        self.simple.push(Simple {
            piped: joined == Joined::Pipe,
            joined,
            ..Simple::default()
        });
    }

    fn push(&mut self, c: char) {
        self.word.push(c);
        self.started = true;
    }
}

/// Splits a shell script into simple commands at `;`, `&`, `|`, newlines,
/// parentheses and backquotes outside quotes, honoring quotes, escapes and
/// heredoc bodies. Returns `None` when a heredoc is left unclosed so callers
/// fail closed instead of dropping trailing commands.
fn lex(script: &str) -> Option<Vec<Simple>> {
    let mut lexer = Lexer {
        simple: vec![Simple::default()],
        ..Lexer::default()
    };
    let chars: Vec<char> = script.chars().collect();
    let mut index = 0usize;
    let (mut single, mut double) = (false, false);
    let mut param_depth = 0u32;
    let mut arith_parens: Vec<u32> = Vec::new();
    let mut pending_heredocs: std::collections::VecDeque<(String, bool)> =
        std::collections::VecDeque::new();
    let mut active_heredoc: Option<(String, bool)> = None;
    let mut at_line_start = true;
    while index < chars.len() {
        if let Some((delim, strip_tabs)) = active_heredoc.as_ref() {
            if at_line_start
                && let Some(next_index) = match_heredoc_end(&chars, index, delim, *strip_tabs)
            {
                active_heredoc = pending_heredocs.pop_front();
                index = next_index;
                at_line_start = true;
                continue;
            }
            while index < chars.len() && chars[index] != '\n' {
                index += 1;
            }
            if index < chars.len() {
                index += 1;
            }
            at_line_start = true;
            continue;
        }
        let c = chars[index];
        index += 1;
        if single {
            if c == '\'' {
                single = false;
            } else {
                lexer.push(c);
            }
            at_line_start = false;
            continue;
        }
        if double {
            match c {
                '"' => double = false,
                '\\' => {
                    if let Some(&next) = chars.get(index) {
                        index += 1;
                        lexer.push(next);
                    }
                }
                _ => lexer.push(c),
            }
            at_line_start = false;
            continue;
        }
        match c {
            '$' if chars.get(index) == Some(&'(') && chars.get(index + 1) == Some(&'(') => {
                arith_parens.push(0);
                lexer.end_command(Joined::Apart);
                index += 2;
                at_line_start = false;
            }
            '$' if chars.get(index) == Some(&'{') => {
                param_depth += 1;
                lexer.push('$');
                lexer.push('{');
                index += 1;
                at_line_start = false;
            }
            '}' if param_depth > 0 => {
                param_depth -= 1;
                lexer.push('}');
                at_line_start = false;
            }
            '\'' => {
                single = true;
                lexer.started = true;
                at_line_start = false;
            }
            '"' => {
                double = true;
                lexer.started = true;
                at_line_start = false;
            }
            '\\' => {
                if let Some(&next) = chars.get(index) {
                    index += 1;
                    lexer.push(next);
                }
                at_line_start = false;
            }
            ' ' | '\t' => {
                lexer.end_word();
                at_line_start = false;
            }
            '#' if !lexer.started && lexer.redirect.is_none() && param_depth == 0 => {
                while let Some(&next) = chars.get(index) {
                    if matches!(next, '\n' | '\r') {
                        break;
                    }
                    index += 1;
                }
                at_line_start = false;
            }
            '>' => {
                if lexer.started && lexer.word.chars().all(|c| c.is_ascii_digit()) {
                    lexer.word.clear();
                    lexer.started = false;
                } else {
                    lexer.end_word();
                }
                while matches!(chars.get(index), Some('>' | '|')) {
                    index += 1;
                }
                if chars.get(index) == Some(&'&') {
                    index += 1;
                    // `>&` is fd duplication/close (`2>&1`, `>&-`, `2>&1-`) only when
                    // immediately followed by digits/hyphen ending at a shell boundary;
                    // otherwise bash/zsh treats `>& word` as redirecting stdout+stderr
                    // to a file path.
                    let mut look = index;
                    let mut token = String::new();
                    while let Some(&next) = chars.get(look) {
                        if matches!(
                            next,
                            ' ' | '\t' | '\n' | '\r' | ';' | '&' | '|' | '(' | ')' | '<' | '>' | '`'
                        ) {
                            break;
                        }
                        token.push(next);
                        look += 1;
                    }
                    let is_fd_target = token == "-"
                        || (token.chars().next().is_some_and(|c| c.is_ascii_digit())
                            && token
                                .strip_suffix('-')
                                .unwrap_or(&token)
                                .chars()
                                .all(|c| c.is_ascii_digit()));
                    if is_fd_target {
                        index = look;
                    } else {
                        lexer.redirect = Some(true);
                    }
                } else {
                    lexer.redirect = Some(true);
                }
                at_line_start = false;
            }
            '<' => {
                lexer.end_word();
                if param_depth == 0
                    && arith_parens.is_empty()
                    && chars.get(index) == Some(&'<')
                    && chars.get(index + 1) != Some(&'<')
                {
                    if let Some((delim, _expands, strip_tabs, next_index)) =
                        parse_heredoc(&chars, index + 1)
                    {
                        pending_heredocs.push_back((delim, strip_tabs));
                        index = next_index;
                        at_line_start = false;
                        continue;
                    }
                }
                while matches!(chars.get(index), Some('<' | '-')) {
                    index += 1;
                }
                if chars.get(index) == Some(&'(') {
                    index += 1;
                    lexer.end_command(Joined::Apart);
                } else if chars.get(index) == Some(&'&') {
                    index += 1;
                    while chars
                        .get(index)
                        .is_some_and(|c| c.is_ascii_digit() || *c == '-')
                    {
                        index += 1;
                    }
                } else {
                    lexer.redirect = Some(false);
                }
                at_line_start = false;
            }
            '&' => {
                if chars.get(index) == Some(&'>') {
                    index += 1;
                    lexer.end_word();
                    while chars.get(index) == Some(&'>') {
                        index += 1;
                    }
                    lexer.redirect = Some(true);
                } else if chars.get(index) == Some(&'&') {
                    index += 1;
                    lexer.end_command(Joined::And);
                } else {
                    lexer.end_command(Joined::Apart);
                }
                at_line_start = false;
            }
            '|' => {
                if chars.get(index) == Some(&'|') {
                    index += 1;
                    lexer.end_command(Joined::Or);
                } else {
                    if chars.get(index) == Some(&'&') {
                        index += 1;
                    }
                    lexer.end_command(Joined::Pipe);
                }
                at_line_start = false;
            }
            '\n' => {
                lexer.end_command(Joined::Apart);
                if !pending_heredocs.is_empty() {
                    active_heredoc = pending_heredocs.pop_front();
                }
                at_line_start = true;
            }
            '\r' => {
                lexer.end_command(Joined::Apart);
                if chars.get(index) == Some(&'\n') {
                    index += 1;
                    if !pending_heredocs.is_empty() {
                        active_heredoc = pending_heredocs.pop_front();
                    }
                }
                at_line_start = true;
            }
            '(' => {
                lexer.end_command(Joined::Apart);
                if let Some(inner) = arith_parens.last_mut() {
                    *inner += 1;
                } else if chars.get(index) == Some(&'(') {
                    arith_parens.push(0);
                    index += 1;
                }
                at_line_start = false;
            }
            ')' => {
                lexer.end_command(Joined::Apart);
                if let Some(inner) = arith_parens.last_mut() {
                    if *inner > 0 {
                        *inner -= 1;
                    } else if chars.get(index) == Some(&')') {
                        arith_parens.pop();
                        index += 1;
                    }
                }
                at_line_start = false;
            }
            ';' | '`' => {
                lexer.end_command(Joined::Apart);
                at_line_start = false;
            }
            _ => {
                lexer.push(c);
                at_line_start = false;
            }
        }
    }
    if active_heredoc.is_some() || !pending_heredocs.is_empty() {
        return None;
    }
    lexer.end_command(Joined::Apart);
    // An empty command stands between separators, as `) &&` does: the
    // command after them takes the weaker link, and is piped if any pipes.
    let mut simple = Vec::new();
    let mut between: Option<(Joined, bool)> = None;
    for mut command in lexer.simple {
        if command.words.is_empty() && command.writes.is_empty() {
            between = Some(match between {
                Some((joined, piped)) => (joined.weaker(command.joined), piped || command.piped),
                None => (command.joined, command.piped),
            });
            continue;
        }
        if let Some((joined, piped)) = between.take() {
            command.joined = command.joined.weaker(joined);
            command.piped |= piped;
        }
        simple.push(command);
    }
    Some(simple)
}

/// Parses a heredoc delimiter immediately after `<<` (excluding `<<<`).
/// Returns `Some((delimiter, expands_substitutions, strip_tabs, next_index))`,
/// stripping POSIX quotes/backslashes from the delimiter word, setting
/// `expands_substitutions = false` whenever any part of the delimiter is quoted,
/// and `strip_tabs = true` only for `<<-`.
fn parse_heredoc(chars: &[char], after_ltlt: usize) -> Option<(String, bool, bool, usize)> {
    let mut index = after_ltlt;
    let strip_tabs = if chars.get(index) == Some(&'-') {
        index += 1;
        true
    } else {
        false
    };
    while matches!(chars.get(index), Some(' ' | '\t')) {
        index += 1;
    }
    let start = index;
    let mut delim = String::new();
    let mut quoted = false;
    while let Some(&c) = chars.get(index) {
        if matches!(
            c,
            ' ' | '\t' | '\n' | '\r' | ';' | '&' | '|' | '(' | ')' | '<' | '>'
        ) {
            break;
        }
        match c {
            '\'' => {
                quoted = true;
                index += 1;
                let mut closed = false;
                while let Some(&inner) = chars.get(index) {
                    index += 1;
                    if inner == '\'' {
                        closed = true;
                        break;
                    }
                    delim.push(inner);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                quoted = true;
                index += 1;
                let mut closed = false;
                while let Some(&inner) = chars.get(index) {
                    index += 1;
                    if inner == '"' {
                        closed = true;
                        break;
                    }
                    if inner == '\\'
                        && let Some(&escaped) = chars.get(index)
                        && matches!(escaped, '"' | '\\' | '$' | '`' | '\n')
                    {
                        index += 1;
                        if escaped != '\n' {
                            delim.push(escaped);
                        }
                        continue;
                    }
                    delim.push(inner);
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                index += 1;
                if let Some(&escaped) = chars.get(index) {
                    index += 1;
                    if escaped != '\n' {
                        quoted = true;
                        delim.push(escaped);
                    }
                }
            }
            _ => {
                delim.push(c);
                index += 1;
            }
        }
    }
    if index > start && !delim.is_empty() {
        Some((delim, !quoted, strip_tabs, index))
    } else {
        None
    }
}

/// Checks whether the line starting at `index` matches the active heredoc
/// delimiter (ignoring trailing `\r`, and leading `\t` only for `<<-`).
/// Returns the index immediately after the line's newline (or `chars.len()`).
fn match_heredoc_end(chars: &[char], index: usize, delim: &str, strip_tabs: bool) -> Option<usize> {
    let mut end = index;
    while end < chars.len() && chars[end] != '\n' {
        end += 1;
    }
    let mut slice = &chars[index..end];
    if slice.last() == Some(&'\r') {
        slice = &slice[..slice.len() - 1];
    }
    let candidate: String = if strip_tabs {
        slice.iter().skip_while(|&&c| c == '\t').collect()
    } else {
        slice.iter().collect()
    };
    if candidate == delim {
        Some((end + 1).min(chars.len()))
    } else {
        None
    }
}

/// The bodies of `$(…)` and backquote substitutions outside single quotes,
/// which run even inside double quotes; `None` when a substitution, a quote
/// inside one, or a heredoc is unclosed.
fn substitutions(script: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = script.chars().collect();
    let mut bodies = Vec::new();
    let (mut index, mut single, mut double) = (0, false, false);
    let mut at_word_start = true;
    let mut param_depth = 0u32;
    let mut arith_parens: Vec<u32> = Vec::new();
    let mut pending_heredocs: std::collections::VecDeque<(String, bool, bool)> =
        std::collections::VecDeque::new();
    let mut active_heredoc: Option<(String, bool, bool)> = None;
    let mut at_line_start = true;
    while index < chars.len() {
        if let Some((delim, expands, strip_tabs)) = active_heredoc.as_ref() {
            let expands = *expands;
            let strip_tabs = *strip_tabs;
            if at_line_start
                && let Some(next_index) = match_heredoc_end(&chars, index, delim, strip_tabs)
            {
                active_heredoc = pending_heredocs.pop_front();
                index = next_index;
                at_line_start = true;
                at_word_start = true;
                continue;
            }
            let c = chars[index];
            at_line_start = c == '\n';
            if !expands {
                index += 1;
                continue;
            }
            match c {
                '\\' => {
                    if index + 1 >= chars.len() {
                        return None;
                    }
                    if chars[index + 1] == '\n' {
                        at_line_start = true;
                    }
                    index += 2;
                }
                '$' if chars.get(index + 1) == Some(&'(')
                    && chars.get(index + 2) == Some(&'(') =>
                {
                    index = scan_arithmetic(&chars, index + 3, &mut bodies)?;
                    at_line_start = false;
                }
                '$' if chars.get(index + 1) == Some(&'(') => {
                    let (body, end) = scan_substitution(&chars, index + 2)?;
                    bodies.push(body);
                    index = end;
                    at_line_start = false;
                }
                '`' => {
                    let (body, end) = scan_backtick(&chars, index + 1)?;
                    bodies.push(body);
                    index = end;
                    at_line_start = false;
                }
                _ => index += 1,
            }
            continue;
        }
        let c = chars[index];
        if single {
            if c == '\'' {
                single = false;
            }
            at_word_start = false;
            index += 1;
            continue;
        }
        if double {
            at_word_start = false;
            match c {
                '\\' => {
                    if index + 1 >= chars.len() {
                        return None;
                    }
                    index += 2;
                }
                '"' => {
                    double = false;
                    index += 1;
                }
                '$' if chars.get(index + 1) == Some(&'(')
                    && chars.get(index + 2) == Some(&'(') =>
                {
                    index = scan_arithmetic(&chars, index + 3, &mut bodies)?;
                }
                '$' if chars.get(index + 1) == Some(&'(') => {
                    let (body, end) = scan_substitution(&chars, index + 2)?;
                    bodies.push(body);
                    index = end;
                }
                '`' => {
                    let (body, end) = scan_backtick(&chars, index + 1)?;
                    bodies.push(body);
                    index = end;
                }
                _ => index += 1,
            }
            continue;
        }
        match c {
            '#' if at_word_start && param_depth == 0 => {
                while index < chars.len() && !matches!(chars[index], '\n' | '\r') {
                    index += 1;
                }
            }
            '<' if param_depth == 0
                && arith_parens.is_empty()
                && chars.get(index + 1) == Some(&'<')
                && chars.get(index + 2) != Some(&'<') =>
            {
                if let Some((delim, expands, strip_tabs, next_index)) =
                    parse_heredoc(&chars, index + 2)
                {
                    pending_heredocs.push_back((delim, expands, strip_tabs));
                    index = next_index;
                    at_word_start = false;
                } else {
                    at_word_start = true;
                    index += 2;
                }
            }
            '\n' => {
                at_word_start = true;
                index += 1;
                if active_heredoc.is_none() && !pending_heredocs.is_empty() {
                    active_heredoc = pending_heredocs.pop_front();
                    at_line_start = true;
                }
            }
            '$' if chars.get(index + 1) == Some(&'(') && chars.get(index + 2) == Some(&'(') => {
                arith_parens.push(0);
                at_word_start = true;
                index += 3;
            }
            '(' => {
                if let Some(inner) = arith_parens.last_mut() {
                    *inner += 1;
                    index += 1;
                } else if chars.get(index + 1) == Some(&'(') {
                    arith_parens.push(0);
                    index += 2;
                } else {
                    index += 1;
                }
                at_word_start = true;
            }
            ')' => {
                if let Some(inner) = arith_parens.last_mut() {
                    if *inner > 0 {
                        *inner -= 1;
                        index += 1;
                    } else if chars.get(index + 1) == Some(&')') {
                        arith_parens.pop();
                        index += 2;
                    } else {
                        index += 1;
                    }
                } else {
                    index += 1;
                }
                at_word_start = true;
            }
            ' ' | '\t' | '\r' | ';' | '&' | '|' | '<' | '>' => {
                at_word_start = true;
                index += 1;
            }
            '$' if chars.get(index + 1) == Some(&'{') => {
                param_depth += 1;
                at_word_start = false;
                index += 2;
            }
            '}' if param_depth > 0 => {
                param_depth -= 1;
                at_word_start = false;
                index += 1;
            }
            '\'' => {
                single = true;
                at_word_start = false;
                index += 1;
            }
            '"' => {
                double = true;
                at_word_start = false;
                index += 1;
            }
            '\\' => {
                at_word_start = false;
                index = (index + 2).min(chars.len());
            }
            '$' if chars.get(index + 1) == Some(&'(') => {
                at_word_start = false;
                let (body, end) = scan_substitution(&chars, index + 2)?;
                bodies.push(body);
                index = end;
            }
            '`' => {
                at_word_start = false;
                let (body, end) = scan_backtick(&chars, index + 1)?;
                bodies.push(body);
                index = end;
            }
            _ => {
                at_word_start = false;
                index += 1;
            }
        }
    }
    if active_heredoc.is_some() || !pending_heredocs.is_empty() {
        return None;
    }
    Some(bodies)
}

/// Scans an arithmetic expansion `$(( ... ))` starting right after `$((`,
/// recording any nested `$(...)` or backtick command substitutions in `bodies`
/// without misinterpreting bitwise `<<` as a heredoc. Returns the index after `))`.
fn scan_arithmetic(chars: &[char], start: usize, bodies: &mut Vec<String>) -> Option<usize> {
    let mut index = start;
    let mut inner_parens = 0u32;
    let (mut single, mut double) = (false, false);
    while index < chars.len() {
        let c = chars[index];
        if single {
            if c == '\'' {
                single = false;
            }
            index += 1;
            continue;
        }
        if double {
            match c {
                '\\' => {
                    if index + 1 >= chars.len() {
                        return None;
                    }
                    index += 2;
                }
                '"' => {
                    double = false;
                    index += 1;
                }
                '$' if chars.get(index + 1) == Some(&'(')
                    && chars.get(index + 2) == Some(&'(') =>
                {
                    index = scan_arithmetic(chars, index + 3, bodies)?;
                }
                '$' if chars.get(index + 1) == Some(&'(') => {
                    let (body, end) = scan_substitution(chars, index + 2)?;
                    bodies.push(body);
                    index = end;
                }
                '`' => {
                    let (body, end) = scan_backtick(chars, index + 1)?;
                    bodies.push(body);
                    index = end;
                }
                _ => index += 1,
            }
            continue;
        }
        match c {
            '\\' => {
                if index + 1 >= chars.len() {
                    return None;
                }
                index += 2;
            }
            '\'' => {
                single = true;
                index += 1;
            }
            '"' => {
                double = true;
                index += 1;
            }
            '$' if chars.get(index + 1) == Some(&'(') && chars.get(index + 2) == Some(&'(') => {
                index = scan_arithmetic(chars, index + 3, bodies)?;
            }
            '$' if chars.get(index + 1) == Some(&'(') => {
                let (body, end) = scan_substitution(chars, index + 2)?;
                bodies.push(body);
                index = end;
            }
            '`' => {
                let (body, end) = scan_backtick(chars, index + 1)?;
                bodies.push(body);
                index = end;
            }
            '(' => {
                inner_parens += 1;
                index += 1;
            }
            ')' => {
                if inner_parens > 0 {
                    inner_parens -= 1;
                    index += 1;
                } else if chars.get(index + 1) == Some(&')') {
                    return Some(index + 2);
                } else {
                    return None;
                }
            }
            _ => index += 1,
        }
    }
    None
}

/// One `$(...)` body and the index after its closing `)`, honoring quotes,
/// escapes and nested substitutions; `None` when it or a quote in it is
/// unclosed.
fn scan_substitution(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut index = start;
    let mut depth = 1u32;
    let (mut single, mut double) = (false, false);
    let mut at_word_start = true;
    let mut param_depth = 0u32;
    let mut arith_parens: Vec<u32> = Vec::new();
    let mut pending_heredocs: std::collections::VecDeque<(String, bool, bool)> =
        std::collections::VecDeque::new();
    let mut active_heredoc: Option<(String, bool, bool)> = None;
    let mut at_line_start = true;
    while index < chars.len() {
        if let Some((delim, expands, strip_tabs)) = active_heredoc.as_ref() {
            let expands = *expands;
            let strip_tabs = *strip_tabs;
            if at_line_start
                && let Some(next_index) = match_heredoc_end(chars, index, delim, strip_tabs)
            {
                active_heredoc = pending_heredocs.pop_front();
                index = next_index;
                at_line_start = true;
                at_word_start = true;
                continue;
            }
            let c = chars[index];
            at_line_start = c == '\n';
            if !expands {
                index += 1;
                continue;
            }
            match c {
                '\\' => {
                    if index + 1 >= chars.len() {
                        return None;
                    }
                    if chars[index + 1] == '\n' {
                        at_line_start = true;
                    }
                    index += 2;
                }
                '$' if chars.get(index + 1) == Some(&'(')
                    && chars.get(index + 2) == Some(&'(') =>
                {
                    let mut ignored = Vec::new();
                    index = scan_arithmetic(chars, index + 3, &mut ignored)?;
                    at_line_start = false;
                }
                '$' if chars.get(index + 1) == Some(&'(') => {
                    let (_, end) = scan_substitution(chars, index + 2)?;
                    index = end;
                    at_line_start = false;
                }
                '`' => {
                    let (_, end) = scan_backtick(chars, index + 1)?;
                    index = end;
                    at_line_start = false;
                }
                _ => index += 1,
            }
            continue;
        }
        let c = chars[index];
        if single {
            if c == '\'' {
                single = false;
            }
            at_word_start = false;
            index += 1;
            continue;
        }
        if double {
            at_word_start = false;
            match c {
                '\\' => {
                    if index + 1 >= chars.len() {
                        return None;
                    }
                    index += 2;
                }
                '"' => {
                    double = false;
                    index += 1;
                }
                '$' if chars.get(index + 1) == Some(&'(')
                    && chars.get(index + 2) == Some(&'(') =>
                {
                    let mut ignored = Vec::new();
                    index = scan_arithmetic(chars, index + 3, &mut ignored)?;
                }
                '$' if chars.get(index + 1) == Some(&'(') => {
                    let (_, end) = scan_substitution(chars, index + 2)?;
                    index = end;
                }
                '`' => {
                    let (_, end) = scan_backtick(chars, index + 1)?;
                    index = end;
                }
                _ => index += 1,
            }
            continue;
        }
        match c {
            '#' if at_word_start && param_depth == 0 => {
                while index < chars.len() && !matches!(chars[index], '\n' | '\r') {
                    index += 1;
                }
            }
            '<' if param_depth == 0
                && arith_parens.is_empty()
                && chars.get(index + 1) == Some(&'<')
                && chars.get(index + 2) != Some(&'<') =>
            {
                if let Some((delim, expands, strip_tabs, next_index)) =
                    parse_heredoc(chars, index + 2)
                {
                    pending_heredocs.push_back((delim, expands, strip_tabs));
                    index = next_index;
                    at_word_start = false;
                } else {
                    at_word_start = true;
                    index += 2;
                }
            }
            '\n' => {
                at_word_start = true;
                index += 1;
                if active_heredoc.is_none() && !pending_heredocs.is_empty() {
                    active_heredoc = pending_heredocs.pop_front();
                    at_line_start = true;
                }
            }
            '\\' => {
                if index + 1 >= chars.len() {
                    return None;
                }
                at_word_start = false;
                index += 2;
            }
            '$' if chars.get(index + 1) == Some(&'{') => {
                param_depth += 1;
                at_word_start = false;
                index += 2;
            }
            '}' if param_depth > 0 => {
                param_depth -= 1;
                at_word_start = false;
                index += 1;
            }
            '\'' => {
                single = true;
                at_word_start = false;
                index += 1;
            }
            '"' => {
                double = true;
                at_word_start = false;
                index += 1;
            }
            '$' if chars.get(index + 1) == Some(&'(') && chars.get(index + 2) == Some(&'(') => {
                arith_parens.push(0);
                at_word_start = true;
                index += 3;
            }
            '$' if chars.get(index + 1) == Some(&'(') => {
                at_word_start = false;
                let (_, end) = scan_substitution(chars, index + 2)?;
                index = end;
            }
            '`' => {
                at_word_start = false;
                let (_, end) = scan_backtick(chars, index + 1)?;
                index = end;
            }
            '(' => {
                if let Some(inner) = arith_parens.last_mut() {
                    *inner += 1;
                    index += 1;
                } else if chars.get(index + 1) == Some(&'(') {
                    arith_parens.push(0);
                    index += 2;
                } else {
                    depth += 1;
                    index += 1;
                }
                at_word_start = true;
            }
            ')' => {
                if let Some(inner) = arith_parens.last_mut() {
                    if *inner > 0 {
                        *inner -= 1;
                        index += 1;
                    } else if chars.get(index + 1) == Some(&')') {
                        arith_parens.pop();
                        index += 2;
                    } else {
                        index += 1;
                    }
                    at_word_start = true;
                    continue;
                }
                depth -= 1;
                if depth == 0 {
                    if active_heredoc.is_some() || !pending_heredocs.is_empty() {
                        return None;
                    }
                    let body = chars[start..index].iter().collect();
                    return Some((body, index + 1));
                }
                at_word_start = true;
                index += 1;
            }
            ' ' | '\t' | '\r' | ';' | '&' | '|' | '<' | '>' => {
                at_word_start = true;
                index += 1;
            }
            _ => {
                at_word_start = false;
                index += 1;
            }
        }
    }
    None
}

/// One backquote body and the index after its closing backquote.
fn scan_backtick(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut index = start;
    while index < chars.len() {
        match chars[index] {
            '\\' => {
                if index + 1 >= chars.len() {
                    return None;
                }
                index += 2;
            }
            '`' => return Some((chars[start..index].iter().collect(), index + 1)),
            _ => index += 1,
        }
    }
    None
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
                "{" | "}" | "!" | "if" | "then" | "else" | "elif" | "do" | "while" | "until"
            )
        {
            rest = tail;
            continue;
        }
        if !matches!(
            name,
            "env"
                | "nice"
                | "timeout"
                | "xargs"
                | "stdbuf"
                | "time"
                | "nohup"
                | "command"
                | "builtin"
                | "exec"
                | "caffeinate"
        ) {
            break;
        }
        // Leave `env` with `-C`/`--chdir` or `-S`/`--split-string` intact so
        // `Paths::env_command` can update directories and inspect split scripts.
        if name == "env" && env_has_chdir_or_split(tail) {
            break;
        }
        // `command -v` / `command -V` (including `-pv`/`-pV`) only query PATH
        // without executing their operands.
        if name == "command"
            && tail
                .iter()
                .take_while(|opt| *opt != "--" && opt.starts_with('-'))
                .any(|opt| !opt.starts_with("--") && opt[1..].contains(['v', 'V']))
        {
            break;
        }
        xargs |= name == "xargs";
        rest = tail;
        while let Some((option, tail)) = rest.split_first() {
            if option == "--" {
                rest = tail;
                break;
            }
            let allow_assignment = name == "env";
            if !option.starts_with('-') && (!allow_assignment || !assignment(option)) {
                break;
            }
            rest = tail;
            let takes_value = matches!(
                (name, option.as_str()),
                (
                    "env",
                    "-C" | "-S" | "-u" | "--chdir" | "--unset" | "--split-string"
                ) | ("nice", "-n" | "--adjustment")
                    | (
                        "stdbuf",
                        "-i" | "-o" | "-e" | "--input" | "--output" | "--error"
                    )
                    | ("timeout", "-k" | "-s" | "--kill-after" | "--signal")
                    | (
                        "xargs",
                        "-n" | "-I" | "-P" | "-L" | "-s" | "-d" | "-E" | "-a" | "-J" | "-R" | "-S"
                    )
                    | ("exec", "-a")
                    | ("caffeinate", "-t" | "-w")
            );
            if takes_value {
                rest = rest.get(1..).unwrap_or_default();
            }
        }
        if name == "timeout" {
            rest = rest.get(1..).unwrap_or_default();
        }
    }
    (rest, xargs)
}

/// Whether `sed` args enable in-place editing (`-i`, `--in-place`, or a short
/// option cluster containing `i` before `-e`/`-f` argument consumption).
fn sed_has_in_place(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            break;
        }
        if arg == "--in-place" || arg.starts_with("--in-place=") {
            return true;
        }
        if arg.starts_with("--") {
            if matches!(arg.as_str(), "--expression" | "--file") {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(cluster) = arg.strip_prefix('-')
            && !cluster.is_empty()
        {
            let mut chars = cluster.chars();
            let mut skip_next = false;
            while let Some(ch) = chars.next() {
                if ch == 'i' {
                    return true;
                }
                if ch == 'e' || ch == 'f' {
                    if chars.as_str().is_empty() {
                        skip_next = true;
                    }
                    break;
                }
            }
            index += if skip_next { 2 } else { 1 };
            continue;
        }
        index += 1;
    }
    false
}

fn env_has_chdir_or_split(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(option) = args.get(index) {
        if option == "--" || (!option.starts_with('-') && !assignment(option)) {
            break;
        }
        if option == "-C"
            || option == "-S"
            || option == "--chdir"
            || option == "--split-string"
            || option.starts_with("--chdir=")
            || option.starts_with("--split-string=")
        {
            return true;
        }
        if option == "-u" || option == "--unset" {
            index += 2;
            continue;
        }
        if option.starts_with('-') && !option.starts_with("--") {
            let bytes = option.as_bytes();
            for (offset, b) in bytes[1..].iter().enumerate() {
                let pos = offset + 1;
                match b {
                    b'C' | b'S' => return true,
                    b'u' => {
                        if pos + 1 == bytes.len() {
                            index += 1;
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
        index += 1;
    }
    false
}

fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

/// Whether a short option before `--` holds `letter`.
fn short_flag(args: &[String], letter: char) -> bool {
    args.iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(letter))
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

/// The operands of a copy or move command and the GNU `-t` /
/// `--target-directory` directories it writes to.
fn target_directories(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut targets = Vec::new();
    let mut operands = Vec::new();
    let mut options = true;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        index += 1;
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg == "-t" {
            if let Some(value) = args.get(index) {
                targets.push(value.clone());
                index += 1;
            }
            continue;
        }
        if options && arg.starts_with("-t") && arg.len() > 2 {
            targets.push(arg[2..].to_owned());
            continue;
        }
        if options && arg == "--target-directory" {
            if let Some(value) = args.get(index) {
                targets.push(value.clone());
                index += 1;
            }
            continue;
        }
        if options && let Some(value) = arg.strip_prefix("--target-directory=") {
            targets.push(value.to_owned());
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            continue;
        }
        operands.push(arg.clone());
    }
    (targets, operands)
}

/// The script of `sh -c SCRIPT`, `bash -c -e SCRIPT`, `sh -c -- SCRIPT`,
/// `fish --command SCRIPT`, and combined short flags (`-lc`, `-ec`).
fn inline_script<'a>(shell: &str, args: &'a [String]) -> Option<&'a str> {
    if shell == "fish" {
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            if arg == "--" {
                break;
            }
            if matches!(arg, "-c" | "--command" | "-C" | "--init-command") {
                return args.get(i + 1).map(String::as_str);
            }
            if let Some(script) = arg
                .strip_prefix("--command=")
                .or_else(|| arg.strip_prefix("--init-command="))
            {
                return Some(script);
            }
            if matches!(
                arg,
                "-d" | "--debug"
                    | "-D"
                    | "--debug-stack-frames"
                    | "-p"
                    | "--profile"
                    | "--profile-startup"
                    | "-f"
                    | "--features"
            ) {
                i += 2;
                continue;
            }
            if arg.starts_with("--") {
                i += 1;
                continue;
            }
            if let Some(cluster) = arg.strip_prefix('-')
                && !cluster.is_empty()
            {
                let mut takes_next = false;
                for (idx, ch) in cluster.char_indices() {
                    let rest = &cluster[idx + ch.len_utf8()..];
                    if ch == 'c' || ch == 'C' {
                        return if rest.is_empty() {
                            args.get(i + 1).map(String::as_str)
                        } else {
                            Some(rest)
                        };
                    }
                    if matches!(ch, 'd' | 'D' | 'p' | 'f') {
                        takes_next = rest.is_empty();
                        break;
                    }
                }
                i += if takes_next { 2 } else { 1 };
                continue;
            }
            break;
        }
        return None;
    }

    let mut saw_c = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" || arg == "-" {
            i += 1;
            break;
        }
        if matches!(arg, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            i += 2;
            continue;
        }
        if arg.starts_with("--") {
            i += 1;
            continue;
        }
        if let Some(cluster) = arg.strip_prefix('-') {
            let mut optargs = 0usize;
            for ch in cluster.chars() {
                if ch == 'c' {
                    saw_c = true;
                } else if ch == 'o' || ch == 'O' {
                    optargs += 1;
                }
            }
            i += 1 + optargs;
            continue;
        }
        if let Some(cluster) = arg.strip_prefix('+') {
            if cluster.is_empty() {
                break;
            }
            let optargs = cluster.chars().filter(|&ch| ch == 'o' || ch == 'O').count();
            i += 1 + optargs;
            continue;
        }
        break;
    }
    saw_c.then(|| args.get(i).map(String::as_str)).flatten()
}

fn git_dangerous_config_key(entry: &str) -> bool {
    let key = entry
        .split_once('=')
        .map_or(entry, |(key, _)| key)
        .trim()
        .to_ascii_lowercase();
    matches!(
        key.as_str(),
        "core.sshcommand"
            | "core.fsmonitor"
            | "core.hookspath"
            | "core.pager"
            | "core.editor"
            | "core.askpass"
            | "credential.helper"
            | "diff.external"
            | "sequence.editor"
    ) || key.starts_with("alias.")
        || key.starts_with("credential.") && key.ends_with(".helper")
}

fn git(args: &[String]) -> Option<&'static str> {
    let mut rest = args;
    while let Some((first, tail)) = rest.split_first() {
        if matches!(first.as_str(), "-c" | "--config-env") {
            if let Some(value) = tail.first()
                && git_dangerous_config_key(value)
            {
                return Some(CONFIGURATION);
            }
            rest = tail.get(1..).unwrap_or_default();
        } else if let Some(value) = first
            .strip_prefix("--config-env=")
            .or_else(|| first.strip_prefix("-c").filter(|s| !s.is_empty()))
        {
            if git_dangerous_config_key(value) {
                return Some(CONFIGURATION);
            }
            rest = tail;
        } else if matches!(
            first.as_str(),
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
        ) {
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
        "config" => (args.iter().any(|arg| {
            arg == "--global"
                || arg == "--system"
                || arg == "-f"
                || arg == "--file"
                || arg.starts_with("--file=")
                || (arg.starts_with("-f") && arg.len() > 2 && !arg.starts_with("--"))
        }) && !args
            .iter()
            .any(|arg| arg.starts_with("--get") || arg == "--list" || arg == "-l"))
        .then_some(CONFIGURATION),
        _ => None,
    }
}
