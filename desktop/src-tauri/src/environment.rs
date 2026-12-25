//! The environment the local service starts with. An app opened from Finder
//! inherits launchd's minimal environment, so Desktop reads the variables the
//! user's login shell sets, keeps a few fixed directories on `PATH`, and names
//! the macOS system proxy when no variable names one.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{CStr, OsStr, OsString},
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Brackets the variables in the probe's output, so whatever rc files print
/// around them is ignored.
const DELIMITER: &str = "_LACUS_SHELL_ENV_DELIMITER_";
/// How long one candidate shell may take to print its variables.
const SHELL_TIMEOUT: Duration = Duration::from_secs(10);
/// The most output a probe shell may print before the read stops.
const MAX_SHELL_OUTPUT: usize = 1024 * 1024;
/// How long reading the macOS system proxy may take.
const PROXY_TIMEOUT: Duration = Duration::from_secs(3);
/// Tried in order after the account's login shell.
const FALLBACK_SHELLS: [&str; 3] = ["/bin/zsh", "/bin/bash", "/bin/sh"];
/// Keeps oh-my-zsh update prompts and tmux autostart from blocking a read that
/// has no terminal.
const PROBE_ENVIRONMENT: [(&str, &str); 3] = [
    ("DISABLE_AUTO_UPDATE", "true"),
    ("ZSH_TMUX_AUTOSTARTED", "true"),
    ("ZSH_TMUX_AUTOSTART", "false"),
];
/// Variables that describe the probe shell rather than the user's setup.
const SESSION_KEYS: [&str; 4] = ["PWD", "OLDPWD", "SHLVL", "_"];
/// Desktop sets these for the service itself.
const LAUNCHER_PREFIX: &str = "LACUS_";
/// An environment that names any of these keeps its own proxy.
const PROXY_NAMES: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

const CACHE_VERSION: u32 = 2;
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const CACHE_FILE: &str = "shell-env-cache.json";
const USER_RC_FILES: [&str; 8] = [
    ".zshenv",
    ".zprofile",
    ".zshrc",
    ".zlogin",
    ".bash_profile",
    ".bash_login",
    ".profile",
    ".bashrc",
];
const SYSTEM_RC_FILES: [&str; 7] = [
    "/etc/zshenv",
    "/etc/zprofile",
    "/etc/zshrc",
    "/etc/paths",
    "/etc/profile",
    "/etc/bashrc",
    "/etc/paths.d",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RcFileState {
    exists: bool,
    size: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EnvironmentFingerprint {
    version: u32,
    account_shell: Option<String>,
    rc_files: Vec<Option<RcFileState>>,
    cached_at_secs: u64,
}
impl EnvironmentFingerprint {
    fn current(user_home: &Path, cached_at_secs: u64) -> Self {
        let mut rc_files = Vec::with_capacity(USER_RC_FILES.len() + SYSTEM_RC_FILES.len());
        for name in USER_RC_FILES {
            rc_files.push(stat_file(&user_home.join(name)));
        }
        for path in SYSTEM_RC_FILES {
            rc_files.push(stat_file(Path::new(path)));
        }
        Self {
            version: CACHE_VERSION,
            account_shell: account_shell().map(|shell| shell.to_string_lossy().into_owned()),
            rc_files,
            cached_at_secs,
        }
    }
    fn matches(&self, current: &Self, now_secs: u64) -> bool {
        self.version == current.version
            && self.account_shell == current.account_shell
            && self.rc_files == current.rc_files
            && now_secs >= self.cached_at_secs
            && now_secs - self.cached_at_secs <= CACHE_TTL_SECS
    }
}

fn stat_file(path: &Path) -> Option<RcFileState> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(RcFileState {
        exists: true,
        size: metadata.len(),
        mtime_secs: metadata.mtime(),
        mtime_nanos: u32::try_from(metadata.mtime_nsec()).ok()?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EncodedVariable {
    key: String,
    value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EnvironmentCache {
    #[serde(flatten)]
    fingerprint: EnvironmentFingerprint,
    login_shell_variables: Vec<EncodedVariable>,
}

/// The variables to start the service with: the inherited environment with
/// the login shell's variables over it, the fixed directories appended to
/// `PATH`, and the system proxy when no variable names one.
#[allow(dead_code)]
pub fn service_environment(user_home: &Path) -> BTreeMap<OsString, OsString> {
    service_environment_with_cache(user_home, None, false)
}

/// `service_environment`, caching the login shell's variables in `cache_dir`.
pub fn service_environment_cached(
    user_home: &Path,
    cache_dir: &Path,
) -> BTreeMap<OsString, OsString> {
    service_environment_with_cache(user_home, Some(cache_dir), false)
}

/// Probes the login shell and system proxy again, replaces the cached login
/// shell variables, and returns the environment for a restarted service.
pub fn refresh_service_environment_cached(
    user_home: &Path,
    cache_dir: &Path,
) -> BTreeMap<OsString, OsString> {
    service_environment_with_cache(user_home, Some(cache_dir), true)
}

fn service_environment_with_cache(
    user_home: &Path,
    cache_dir: Option<&Path>,
    refresh: bool,
) -> BTreeMap<OsString, OsString> {
    let mut variables: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    let now_secs = now_unix_secs();
    let fingerprint = cache_dir.map(|_| EnvironmentFingerprint::current(user_home, now_secs));
    let cached = if refresh {
        None
    } else {
        match (cache_dir, &fingerprint) {
            (Some(dir), Some(fingerprint)) => {
                read_cache(&dir.join(CACHE_FILE), fingerprint, now_secs)
            }
            _ => None,
        }
    };
    let proxy = if let Some(shell) = cached {
        merge(&mut variables, shell);
        if PROXY_NAMES
            .iter()
            .any(|name| variables.contains_key(OsStr::new(name)))
        {
            Vec::new()
        } else {
            system_proxy()
        }
    } else {
        let (shell, proxy) = std::thread::scope(|scope| {
            let proxy = scope.spawn(system_proxy);
            let shell = login_shell_variables(user_home);
            let proxy = proxy.join().unwrap_or_default();
            (shell, proxy)
        });
        match shell {
            Ok(shell) => {
                if let (Some(dir), Some(fingerprint)) = (cache_dir, &fingerprint)
                    && let Err(error) = write_cache(dir, fingerprint, &shell)
                {
                    eprintln!("Lacus: could not cache the login shell environment: {error}");
                }
                merge(&mut variables, shell);
            }
            Err(failures) => eprintln!(
                "Lacus: the login shell environment is unavailable ({})",
                failures.join("; ")
            ),
        }
        proxy
    };
    let path = with_fallback_paths(variables.get(OsStr::new("PATH")), user_home);
    variables.insert("PATH".into(), path);
    if !PROXY_NAMES
        .iter()
        .any(|name| variables.contains_key(OsStr::new(name)))
    {
        variables.extend(
            proxy
                .into_iter()
                .map(|(name, value)| (name.into(), value.into())),
        );
    }
    variables
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn encode_variables(variables: &[(OsString, OsString)]) -> Vec<EncodedVariable> {
    variables
        .iter()
        .map(|(key, value)| EncodedVariable {
            key: STANDARD.encode(key.as_bytes()),
            value: STANDARD.encode(value.as_bytes()),
        })
        .collect()
}

fn decode_variables(encoded: &[EncodedVariable]) -> Option<Vec<(OsString, OsString)>> {
    encoded
        .iter()
        .map(|variable| {
            let key = STANDARD.decode(&variable.key).ok()?;
            let value = STANDARD.decode(&variable.value).ok()?;
            Some((
                OsStr::from_bytes(&key).to_os_string(),
                OsStr::from_bytes(&value).to_os_string(),
            ))
        })
        .collect()
}

fn read_cache(
    path: &Path,
    fingerprint: &EnvironmentFingerprint,
    now_secs: u64,
) -> Option<Vec<(OsString, OsString)>> {
    let bytes = std::fs::read(path).ok()?;
    let cache: EnvironmentCache = serde_json::from_slice(&bytes).ok()?;
    if !cache.fingerprint.matches(fingerprint, now_secs) {
        return None;
    }
    decode_variables(&cache.login_shell_variables)
}

fn write_cache(
    cache_dir: &Path,
    fingerprint: &EnvironmentFingerprint,
    variables: &[(OsString, OsString)],
) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    let cache = EnvironmentCache {
        fingerprint: fingerprint.clone(),
        login_shell_variables: encode_variables(variables),
    };
    let bytes = serde_json::to_vec(&cache).map_err(std::io::Error::other)?;
    let path = cache_dir.join(CACHE_FILE);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let temporary = cache_dir.join(format!(".{CACHE_FILE}.{}.{nonce}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    if let Err(error) = file.write_all(&bytes) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    drop(file);
    if let Err(error) = std::fs::rename(&temporary, &path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

/// The first candidate shell's variables, or why each candidate failed.
fn login_shell_variables(user_home: &Path) -> Result<Vec<(OsString, OsString)>, Vec<String>> {
    let mut failures = Vec::new();
    for shell in shell_candidates() {
        match read_shell(&shell, user_home) {
            Ok(variables) => return Ok(variables),
            Err(reason) => failures.push(format!("{}: {reason}", shell.display())),
        }
    }
    Err(failures)
}

/// The account record's login shell (not `$SHELL`, which a launch need not
/// carry), then the fixed system shells.
fn shell_candidates() -> Vec<PathBuf> {
    let mut shells: Vec<PathBuf> = account_shell().into_iter().collect();
    for shell in FALLBACK_SHELLS.map(PathBuf::from) {
        if !shells.contains(&shell) {
            shells.push(shell);
        }
    }
    shells
}

fn account_shell() -> Option<PathBuf> {
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found = std::ptr::null_mut();
    // SAFETY: getpwuid_r writes the record into `record` and its strings into
    // `buffer`; both outlive every read of `found` below.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            record.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() {
        return None;
    }
    // SAFETY: a successful call points `found` at the initialized `record`,
    // whose `pw_shell` is null or a NUL-terminated string inside `buffer`.
    let shell = unsafe { (*found).pw_shell };
    if shell.is_null() {
        return None;
    }
    // SAFETY: see above.
    let shell = PathBuf::from(OsStr::from_bytes(
        unsafe { CStr::from_ptr(shell) }.to_bytes(),
    ));
    shell.is_absolute().then_some(shell)
}

/// Runs `shell` as an interactive login shell, so it reads the same startup
/// files as a terminal, and returns the variables it prints.
fn read_shell(shell: &Path, user_home: &Path) -> Result<Vec<(OsString, OsString)>, String> {
    let dump = format!(
        "printf '\\0%s\\0' '{DELIMITER}'; command env -0 || exit; printf '\\0%s\\0' '{DELIMITER}'; exit"
    );
    // stdin is closed, so a prompt in an rc file reads end of file instead of
    // waiting; the shell leads its own process group, so a timeout stops
    // whatever it started too.
    let mut child = Command::new(shell)
        .args(["-ilc", &dump])
        .current_dir(user_home)
        .envs(PROBE_ENVIRONMENT)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| error.to_string())?;
    let group = child.id() as libc::pid_t;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // A background child of an rc file can hold stdout open long after the
        // shell exits, so the read ends at the closing delimiter rather than
        // at end of file.
        let marker = [&[0], DELIMITER.as_bytes(), &[0]].concat();
        let (mut output, mut chunk) = (Vec::new(), [0; 8192]);
        let mut scan_from = 0;
        let mut hits = 0;
        loop {
            let remaining = MAX_SHELL_OUTPUT.saturating_sub(output.len());
            if remaining == 0 {
                break;
            }
            let limit = remaining.min(chunk.len());
            let Ok(read) = stdout.read(&mut chunk[..limit]) else {
                break;
            };
            if read == 0 {
                break;
            }
            output.extend_from_slice(&chunk[..read]);
            while scan_from + marker.len() <= output.len() {
                if output[scan_from..scan_from + marker.len()] == marker[..] {
                    hits += 1;
                }
                scan_from += 1;
            }
            if hits >= 2 {
                break;
            }
        }
        let _ = sender.send(output);
    });
    let output = receiver.recv_timeout(SHELL_TIMEOUT);
    // SAFETY: a negative pid signals the probe's process group; a group that
    // has already exited only makes kill report an error.
    unsafe { libc::kill(-group, libc::SIGKILL) };
    let _ = child.wait();
    let output = output.map_err(|_| "timeout".to_owned())?;
    parse_dump(&output).ok_or_else(|| "unparsed output".to_owned())
}

/// The variables between the dump's two delimiters, or `None` when the
/// output does not hold both.
fn parse_dump(output: &[u8]) -> Option<Vec<(OsString, OsString)>> {
    let parts: Vec<&[u8]> = output.split(|byte| *byte == 0).collect();
    let first = parts
        .iter()
        .position(|part| *part == DELIMITER.as_bytes())?;
    let last = parts
        .iter()
        .rposition(|part| *part == DELIMITER.as_bytes())?;
    (first < last).then(|| {
        parts[first + 1..last]
            .iter()
            .filter_map(|entry| {
                let separator = entry.iter().position(|byte| *byte == b'=')?;
                (separator > 0).then(|| {
                    (
                        OsStr::from_bytes(&entry[..separator]).to_owned(),
                        OsStr::from_bytes(&entry[separator + 1..]).to_owned(),
                    )
                })
            })
            .collect()
    })
}

/// Puts the shell's variables over `variables`, except the probe session's
/// own and the ones Desktop sets for the service.
fn merge(variables: &mut BTreeMap<OsString, OsString>, shell: Vec<(OsString, OsString)>) {
    for (key, value) in shell {
        let name = key.to_string_lossy();
        if SESSION_KEYS.contains(&name.as_ref())
            || PROBE_ENVIRONMENT.iter().any(|(probe, _)| *probe == name)
            || name.starts_with(LAUNCHER_PREFIX)
        {
            continue;
        }
        variables.insert(key, value);
    }
}

/// `path` with the directories a service command commonly needs appended
/// where it lacks them, so a failed shell read still finds Homebrew and
/// user-installed tools.
fn with_fallback_paths(path: Option<&OsString>, user_home: &Path) -> OsString {
    let mut paths: Vec<PathBuf> = path
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    let fallbacks = [
        user_home.join(".local/bin"),
        user_home.join(".cargo/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
        PathBuf::from("/usr/sbin"),
        PathBuf::from("/sbin"),
    ];
    for fallback in fallbacks {
        if !paths.contains(&fallback) {
            paths.push(fallback);
        }
    }
    std::env::join_paths(paths).unwrap_or_else(|_| path.cloned().unwrap_or_default())
}

/// The proxy macOS's network settings name, as environment variables: the
/// service's HTTP clients read the environment rather than the system
/// settings.
fn system_proxy() -> Vec<(&'static str, String)> {
    let Some(output) = scutil_proxy() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    proxy_env_of(&String::from_utf8_lossy(&output.stdout))
}

/// Runs `/usr/sbin/scutil --proxy` with a hard timeout, killing and reaping
/// the child if it does not finish in time.
fn scutil_proxy() -> Option<std::process::Output> {
    let mut child = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    let _reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if output.len() < MAX_SHELL_OUTPUT {
                        let take = (MAX_SHELL_OUTPUT - output.len()).min(read);
                        output.extend_from_slice(&buffer[..take]);
                    }
                }
            }
        }
        let _ = sender.send(output);
    });
    let deadline = Instant::now() + PROXY_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let status = status?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let stdout = receiver.recv_timeout(remaining).ok()?;
    Some(std::process::Output {
        status,
        stdout,
        stderr: Vec::new(),
    })
}

/// `scutil --proxy` is one `Key : Value` per line, with `ExceptionsList` as a
/// nested block of `index : entry` lines.
fn proxy_env_of(settings: &str) -> Vec<(&'static str, String)> {
    let (mut values, mut exceptions, mut in_exceptions) = (Vec::new(), Vec::new(), false);
    for line in settings.lines().map(str::trim) {
        if line.starts_with("ExceptionsList") {
            in_exceptions = true;
        } else if line == "}" {
            in_exceptions = false;
        } else if let Some((key, value)) = line.split_once(" : ") {
            if in_exceptions {
                exceptions.push(value.strip_prefix('*').unwrap_or(value).to_owned());
            } else {
                values.push((key, value));
            }
        }
    }
    let value = |key: String| {
        values
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
    };
    let format_host = |host: &str| {
        if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        }
    };
    let proxy = |scheme: &str, url_scheme: &str| {
        (value(format!("{scheme}Enable")) == Some("1"))
            .then(|| {
                let host = value(format!("{scheme}Proxy"))?;
                let port = value(format!("{scheme}Port"))?;
                Some(format!("{url_scheme}://{}:{port}", format_host(host)))
            })
            .flatten()
    };
    let (http, https, socks) = (
        proxy("HTTP", "http"),
        proxy("HTTPS", "http"),
        proxy("SOCKS", "socks5h"),
    );
    if http.is_none() && https.is_none() && socks.is_none() {
        return Vec::new();
    }
    let mut env = Vec::new();
    if let Some(http) = http {
        env.extend([("HTTP_PROXY", http.clone()), ("http_proxy", http)]);
    }
    if let Some(https) = https {
        env.extend([("HTTPS_PROXY", https.clone()), ("https_proxy", https)]);
    }
    if let Some(socks) = socks {
        env.extend([("ALL_PROXY", socks.clone()), ("all_proxy", socks)]);
    }
    let mut bypass = vec![
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "::1".to_owned(),
    ];
    bypass.append(&mut exceptions);
    let bypass = bypass.join(",");
    env.extend([("NO_PROXY", bypass.clone()), ("no_proxy", bypass)]);
    env
}
