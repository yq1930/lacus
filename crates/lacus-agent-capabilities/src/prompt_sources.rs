//! Prompt sources: the system prompt (`lacus/base`, `lacus/session`), the
//! AGENTS.md rules (`lacus/instructions/project`, `lacus/instructions/user`) and
//! the runtime environment and date states. Prompt delivers them; each loaded
//! branch checks the changing ones and has Prompt adopt changes.
use crate::{
    claude_instructions, context_block,
    host::{HostError, HostFuture, LoadPrompt, PromptHost},
    host_platform::{
        ExecShellRuntime, HostPlatform, Os, OutputEncoding, ShellEdition, ShellStatus,
    },
    prompt_registry::{PromptRegistry, PromptRegistryPlugin, targets},
    prompt_state::PromptSnapshot,
};
use lacus_agent_runtime::{
    AgentBuilder, BranchLifecycle, ConfigureControl, ConfigureUpdate, Names, PromptSourceTarget,
    SessionConfig, StateCell,
};
use lacus_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub const BASE: &str = "lacus/base";
pub const PROJECT_INSTRUCTIONS: &str = "lacus/instructions/project";
pub const USER_INSTRUCTIONS: &str = "lacus/instructions/user";
pub const SESSION: &str = "lacus/session";
pub const ENVIRONMENT: &str = "lacus/environment/context";
pub const DATE: &str = "lacus/environment/date";
/// Sources whose content changes while a Session runs, compared by each
/// loaded branch.
const CHECKED: [&str; 4] = [PROJECT_INSTRUCTIONS, USER_INSTRUCTIONS, ENVIRONMENT, DATE];

/// Today's date as `YYYY-MM-DD` in the process-local time zone.
pub type Today = Arc<dyn Fn() -> String + Send + Sync>;

/// How often a loaded branch compares the AGENTS.md files, the runtime
/// environment and the local date with what it adopted. Polling the wall clock, instead of sleeping
/// until midnight on the monotonic clock, follows system sleep and clock or
/// zone changes; polling the files avoids watchers tied to branch lifetimes.
const DATE_CHECK: Duration = Duration::from_secs(60);
/// How long a load of the project instruction sources may lend its result to
/// an immediately following user instruction load.
const INSTRUCTIONS_REUSE_WINDOW: Duration = Duration::from_secs(1);

/// The feature [`install`] adds, which provides the prompt registry.
pub const FEATURE: &str = "PromptSources";

/// Registers PromptSources with the process-local clock.
pub fn install(builder: &mut AgentBuilder) {
    install_with_clock(builder, Arc::new(local_today), DATE_CHECK);
}

/// Registers PromptSources with a replaceable date source, checked every
/// `every`.
pub fn install_with_clock(builder: &mut AgentBuilder, today: Today, every: Duration) {
    builder.require_feature(
        lacus_agent_runtime::Feature::new(FEATURE)
            .session("PromptRegistry", |names| {
                Ok(Box::new(PromptRegistryPlugin::new(names)?))
            })
            .session("PromptSources", move |names| {
                Ok(Box::new(PromptSourcesPlugin::new(names, today.clone())?))
            })
            .branch("PromptSourcesBranch", move |names| {
                Ok(Box::new(PromptSourcesBranchPlugin {
                    branch: names.key()?,
                    host: names.key()?,
                    configure: names.key()?,
                    prompts: names.state_cell()?,
                    every,
                }))
            }),
    );
}

/// Every source this capability provides, in delivery order.
const SOURCES: [&str; 6] = [
    BASE,
    SESSION,
    PROJECT_INSTRUCTIONS,
    USER_INSTRUCTIONS,
    ENVIRONMENT,
    DATE,
];

/// Refreshes dynamic sources without replacing adopted System entries.
pub fn refresh_update() -> ConfigureUpdate {
    ConfigureUpdate {
        sources: targets(CHECKED),
        model: None,
    }
}

/// The Session System entry used by both creation and explicit profile adoption.
pub fn session_entry(body: String, scope: PromptScope) -> Option<PromptEntry> {
    (!body.trim().is_empty()).then(|| PromptEntry {
        source: SESSION.into(),
        version: sha256_version(&body),
        body,
        scope,
        delivery: PromptDelivery::System,
        order: 50,
    })
}

/// Mirrors TS `formatCurrentDate`.
pub fn local_today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub(crate) fn sha256_version(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut version = String::with_capacity(7 + digest.len() * 2);
    version.push_str("sha256:");
    for byte in digest {
        version.push_str(&format!("{byte:02x}"));
    }
    version
}

const IDENTITY: &str = "You are Lacus. You and the user work together in their workspace toward whatever they're trying to get done.";
const DEFAULTS: &str = "Safety:
Never introduce code that exposes, logs, or commits secrets, tokens, or credentials.
Do not weaken existing authentication, authorization, or input validation unless the user explicitly asks.
Refuse work clearly intended to attack or compromise systems the user does not own. For ambiguous security work, proceed only when there is a clear legitimate purpose.

Tone and communication:
Think and respond in the same language as the user unless asked otherwise.
Keep responses concise; add detail only when it materially helps; skip preamble and wrap-up; use emojis only when asked.

Objectivity:
Prioritize technical accuracy over agreeing with the user. Disagree when warranted; correction beats false agreement.
Do not fabricate facts, capabilities, results, or whether tests passed. If unsure, say so and verify.

Engineering:
Follow the user's request and the repository's existing conventions, libraries, and patterns.
Make the smallest change that fully solves the problem; avoid unrelated refactors.
Fail fast on invalid input and surface clear errors.
Run relevant tests or checks after code changes, using repository-documented commands.

Git:
Stage only files you intentionally changed for the current task, using explicit paths.
Protect unrelated user changes when editing, resolving conflicts, staging, or committing.
Avoid `git add -A`, `git add .`, `git stash`, `git reset --hard`, `git checkout .`, `git clean -fd`, `git commit --no-verify`, and force push.
Do not commit unless the user asks you to.

Working method:
If the user only needs information or explanation, answer directly.
Look up only what the request needs before acting; do not survey the workspace first.
On large files, read targeted ranges with offset and limit, and avoid re-reading unchanged files already in context.
When several tool calls do not depend on each other's results, make them all in the same step: they run at the same time. For example, read every file you already know you need with one read call that lists them in paths, search for several names with one grep pattern such as `foo|bar`, and run independent commands such as `git status` and a test as separate exec calls in the same step. Make calls one after another only when a later call needs an earlier result.

Ending a turn:
Finish any independent work that can be done now before ending the turn.
When the remaining work depends on asynchronous background tasks or agent notifications, end the turn or use the wait tool; do not poll or sleep.
Otherwise continue until the task is complete, explicit user input is required, or a real external blocker prevents further progress.

Other:
When referencing specific code, include `file_path:line_number`.
When mentioning a file, especially a local file, render it as a markdown link (e.g. `[name](path)`) so the client can display it. To link to a specific line, append `#L{line}` to the href (e.g. `[name](path/to/file#L42)`). `:{line}` is also supported as a fallback.
When linking to a local file outside the current workspace, preserve the complete absolute path or use an exact workspace-relative path including every required `..` segment (for example, `../Documents/file.md`); never shorten it to a workspace-relative-looking path such as `Documents/file.md`.";

const POSIX_GUIDANCE: &str = "Use POSIX shell syntax. Quote paths with single quotes and escape an embedded single quote as '\\''.";
const FILE_ENCODING_GUIDANCE: &str = "The read, edit, and write tools receive text as Unicode strings and do not pass it through the shell code page. Shell encoding concerns do not change the dedicated file tool selection rules. If read returns text_encoding_required, retry with an explicit read.encoding such as gbk or cp936; do not guess legacy encodings.";

fn shell_guidance(edition: ShellEdition) -> (&'static str, &'static str) {
    match edition {
        ShellEdition::Pwsh => (
            "pwsh",
            "Use PowerShell 7 syntax: $env:NAME; invoke a quoted executable path with & 'C:\\path with spaces\\app.exe'; && is supported.",
        ),
        ShellEdition::WindowsPowershell => (
            "windows-powershell",
            "Use Windows PowerShell 5.1 syntax: $env:NAME; invoke a quoted executable path with & 'C:\\path with spaces\\app.exe'; do not use &&.",
        ),
        ShellEdition::Cmd => (
            "cmd",
            "Use cmd.exe syntax: %NAME%; quote paths with double quotes; escape metacharacters with ^; %NAME% expands even inside quotes; delayed ! expansion is disabled; do not use PowerShell syntax.",
        ),
        ShellEdition::GitBash => (
            "git-bash",
            "Use Git Bash POSIX syntax. Quote paths with single quotes and escape an embedded single quote as '\\''. Shell commands use Git Bash paths such as /c/path; read, write, and edit keep native Windows paths.",
        ),
        ShellEdition::Bash => ("bash", POSIX_GUIDANCE),
        ShellEdition::Zsh => ("zsh", POSIX_GUIDANCE),
        ShellEdition::Sh => ("sh", POSIX_GUIDANCE),
        ShellEdition::Dash => ("dash", POSIX_GUIDANCE),
        ShellEdition::Ksh => ("ksh", POSIX_GUIDANCE),
    }
}

fn xml_tag(name: &str, value: &str) -> String {
    format!("<{name}>{}</{name}>", context_block::text(value))
}

/// The runtime environment (TS `renderRuntimeEnvironment`): one tag per
/// line, values escaped; the date is its own source.
fn environment(
    platform: &HostPlatform,
    shell: &ShellStatus,
    cwd: &str,
    additional_directories: &[String],
    policy: &PromptSourcesConfig,
) -> String {
    let os = match platform.os {
        Os::Macos => "darwin",
        Os::Linux => "linux",
        Os::Windows => "win32",
    };
    let mut entries = vec![xml_tag("cwd", cwd)];
    entries.extend(
        additional_directories
            .iter()
            .map(|directory| xml_tag("additional_directory", directory)),
    );
    entries.push(xml_tag("home", &platform.home.to_string_lossy()));
    match shell {
        ShellStatus::Available(ExecShellRuntime {
            executable_path,
            edition,
            output_encoding,
            ..
        }) => {
            let shell = *edition;
            let (edition, built_in) = shell_guidance(shell);
            let guidance = match &policy.shell_guidance {
                Some(custom) => custom(shell),
                None => built_in.to_owned(),
            };
            entries.push(xml_tag("shell", &executable_path.to_string_lossy()));
            entries.push(xml_tag("shell_edition", edition));
            entries.push(xml_tag("shell_guidance", &guidance));
            entries.push(xml_tag(
                "shell_output_encoding",
                match output_encoding {
                    OutputEncoding::Utf8 => "utf8",
                    OutputEncoding::Unknown => "unknown",
                },
            ));
            if platform.os == Os::Windows {
                let guidance = policy
                    .file_encoding_guidance
                    .as_deref()
                    .unwrap_or(FILE_ENCODING_GUIDANCE);
                entries.push(xml_tag("file_encoding_guidance", guidance));
            }
        }
        ShellStatus::Unavailable { reason, .. } => {
            entries.push(xml_tag("shell", &format!("unavailable: {reason}")));
        }
    }
    entries.push(xml_tag("platform", os));
    if let Some(timezone) = &platform.timezone {
        entries.push(xml_tag("timezone", timezone));
    }
    format!("\n{}\n", entries.join("\n"))
}

fn read_project_instructions(path: &Path) -> Result<String, HostError> {
    let bytes = std::fs::read(path).map_err(|error| {
        HostError::failed(format!(
            "{PROJECT_INSTRUCTIONS}: AGENTS.md not readable: {}",
            error.kind()
        ))
    })?;
    String::from_utf8(bytes).map_err(|_| {
        HostError::failed(format!("{PROJECT_INSTRUCTIONS}: AGENTS.md not valid UTF-8"))
    })
}

/// The project and user rule bodies, escaped. Mirrors TS `manager.ts`: the nearest
/// `AGENTS.md` from cwd upwards fails the load when unreadable;
/// `~/AGENTS.md` is ignored when unreadable or when it is the project file.
/// The nearest `AGENTS.md` of each additional directory joins the project
/// body the same way, unless it is a file already read or `~/AGENTS.md`.
/// When an `AGENTS.md` is missing, reads Claude Code's instruction files
/// instead; see `claude_instructions`.
#[derive(PartialEq, Clone)]
struct Instructions {
    project: Option<String>,
    user: Option<String>,
}

struct CachedInstructions {
    cwd: String,
    additional_directories: Vec<String>,
    home: PathBuf,
    loaded_at: Instant,
    instructions: Instructions,
}

fn nearest_instructions(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .map(|dir| dir.join("AGENTS.md"))
        .find(|candidate| candidate.exists())
}

fn push_agents_instructions(
    path: &Path,
    read: &mut Vec<Option<PathBuf>>,
    sections: &mut Vec<String>,
) -> Result<(), HostError> {
    let file = path.canonicalize().ok();
    if file.is_some() && read.contains(&file) {
        return Ok(());
    }
    read.push(file);
    let content = read_project_instructions(path)?;
    let content = content.trim();
    if !content.is_empty() {
        sections.push(format!(
            "# Project instructions ({}; applies to this directory and below)\n{}",
            context_block::text(&path.display().to_string()),
            context_block::text(content)
        ));
    }
    Ok(())
}

fn read_instructions(
    cwd: &Path,
    additional_directories: &[PathBuf],
    home: &Path,
) -> Result<Instructions, HostError> {
    let project_path = nearest_instructions(cwd);
    let user_path = home.join("AGENTS.md");
    let user_file = user_path.canonicalize().ok();
    let same = project_path.as_ref().is_some_and(|project| {
        matches!(
            (project.canonicalize(), user_path.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
    });
    let mut read: Vec<Option<PathBuf>> = Vec::new();
    let mut sections = Vec::new();
    if let Some(path) = &project_path {
        push_agents_instructions(path, &mut read, &mut sections)?;
    }
    if project_path.is_none() || same {
        sections.extend(claude_instructions::project_sections(cwd, home, &mut read));
    }
    for path in additional_directories
        .iter()
        .map(PathBuf::as_path)
        .filter_map(nearest_instructions)
        .filter(|path| user_file.is_none() || path.canonicalize().ok() != user_file)
    {
        push_agents_instructions(&path, &mut read, &mut sections)?;
    }
    let project = (!sections.is_empty()).then(|| sections.join("\n\n"));
    let user = if user_path.exists() {
        std::fs::read_to_string(&user_path)
            .ok()
            .filter(|content| !same && !content.trim().is_empty())
            .map(|content| {
                format!(
                    "# User instructions (~/AGENTS.md)\n{}",
                    context_block::text(content.trim())
                )
            })
    } else {
        let parts = claude_instructions::user_sections(home, cwd, &mut read);
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    };
    Ok(Instructions { project, user })
}

async fn load_instructions(
    cwd: &str,
    additional_directories: &[String],
    home: &Path,
) -> Result<Instructions, HostError> {
    let (cwd, home) = (PathBuf::from(cwd), home.to_owned());
    let additional: Vec<PathBuf> = additional_directories.iter().map(PathBuf::from).collect();
    tokio::task::spawn_blocking(move || read_instructions(&cwd, &additional, &home))
        .await
        .map_err(|_| HostError::failed("AGENTS.md read task failed"))?
}

/// Factory configuration of the sources' policy texts ([PromptSources §2]).
/// The product sets none of them, so the built-in texts are in force.
#[derive(Clone, Default)]
pub struct PromptSourcesConfig {
    /// `lacus/base` in place of the built-in identity and rules.
    pub base: Option<Arc<str>>,
    /// The shell guidance the environment source carries, per edition.
    pub shell_guidance: Option<Arc<dyn Fn(ShellEdition) -> String + Send + Sync>>,
    /// The file-encoding guidance the environment source carries.
    pub file_encoding_guidance: Option<Arc<str>>,
}

struct Sources {
    platform: Arc<HostPlatform>,
    config: Arc<SessionConfig>,
    today: Today,
    stopped: CancellationToken,
    policy: PromptSourcesConfig,
    instructions: Mutex<Option<CachedInstructions>>,
}
impl Sources {
    fn cached_instructions(&self) -> Option<Instructions> {
        let mut cache = self.instructions.lock().unwrap();
        let reusable = cache.as_ref().is_some_and(|cached| {
            cached.cwd == self.config.cwd
                && cached.additional_directories == self.config.additional_directories
                && cached.home == self.platform.home
                && cached.loaded_at.elapsed() <= INSTRUCTIONS_REUSE_WINDOW
        });
        if reusable {
            cache.take().map(|cached| cached.instructions)
        } else {
            *cache = None;
            None
        }
    }
}

impl LoadPrompt for Sources {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            if self.stopped.is_cancelled() {
                return Err(HostError::failed("prompt sources reloading"));
            }
            let (body, delivery, order) = match target.source.as_str() {
                BASE => (
                    Some(match &self.policy.base {
                        Some(base) => base.to_string(),
                        None => format!("{IDENTITY}\n{DEFAULTS}"),
                    }),
                    PromptDelivery::System,
                    0,
                ),
                PROJECT_INSTRUCTIONS | USER_INSTRUCTIONS => {
                    let instructions = if target.source == PROJECT_INSTRUCTIONS {
                        match load_instructions(
                            &self.config.cwd,
                            &self.config.additional_directories,
                            &self.platform.home,
                        )
                        .await
                        {
                            Ok(instructions) => {
                                *self.instructions.lock().unwrap() = Some(CachedInstructions {
                                    cwd: self.config.cwd.clone(),
                                    additional_directories: self
                                        .config
                                        .additional_directories
                                        .clone(),
                                    home: self.platform.home.clone(),
                                    loaded_at: Instant::now(),
                                    instructions: instructions.clone(),
                                });
                                instructions
                            }
                            Err(error) => {
                                *self.instructions.lock().unwrap() = None;
                                return Err(error);
                            }
                        }
                    } else if let Some(instructions) = self.cached_instructions() {
                        instructions
                    } else {
                        load_instructions(
                            &self.config.cwd,
                            &self.config.additional_directories,
                            &self.platform.home,
                        )
                        .await?
                    };
                    let body = if target.source == PROJECT_INSTRUCTIONS {
                        instructions.project
                    } else {
                        instructions.user
                    };
                    let order = if target.source == PROJECT_INSTRUCTIONS {
                        100
                    } else {
                        110
                    };
                    (body, PromptDelivery::Context, order)
                }
                ENVIRONMENT => (
                    Some(environment(
                        &self.platform,
                        &self.platform.exec_shell().await,
                        &self.config.cwd,
                        &self.config.additional_directories,
                        &self.policy,
                    )),
                    PromptDelivery::State,
                    200,
                ),
                DATE => (
                    Some(context_block::text(&(self.today)())),
                    PromptDelivery::State,
                    210,
                ),
                SESSION => {
                    return Ok(session_entry(
                        self.config.system_prompt.clone(),
                        target.scope,
                    ));
                }
                other => {
                    return Err(HostError::failed(format!("unknown prompt source: {other}")));
                }
            };
            Ok(body.map(|body| PromptEntry {
                source: target.source,
                version: sha256_version(&body),
                body,
                scope: target.scope,
                delivery,
                order,
            }))
        })
    }
}

/// Session part: registers each of its sources with the prompt registry.
pub struct PromptSourcesPlugin {
    platform: Key<HostPlatform>,
    config: Key<SessionConfig>,
    registry: Key<PromptRegistry>,
    pub today: Today,
    policy: PromptSourcesConfig,
}
impl PromptSourcesPlugin {
    pub fn new(names: &Names<'_>, today: Today) -> rutis::Result<Self> {
        Self::with_config(names, today, PromptSourcesConfig::default())
    }
    /// The plugin with a candidate's policy texts at its factory
    /// configuration ([PromptSources §2](../../../docs/design/plugins/PromptSources.md)).
    pub fn with_config(
        names: &Names<'_>,
        today: Today,
        policy: PromptSourcesConfig,
    ) -> rutis::Result<Self> {
        Ok(Self {
            platform: names.key()?,
            config: names.key()?,
            registry: names.key()?,
            today,
            policy,
        })
    }
}
impl DynPlugin for PromptSourcesPlugin {
    fn name(&self) -> &str {
        "PromptSources"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.platform.erase(),
            self.config.erase(),
            self.registry.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let config = ctx.require_at(&self.config)?;
            let registry = ctx.require_at(&self.registry)?;
            let sources: Arc<dyn LoadPrompt> = Arc::new(Sources {
                platform,
                config,
                today: self.today.clone(),
                stopped: ctx.cancellation_token(),
                policy: self.policy.clone(),
                instructions: Mutex::new(None),
            });
            for name in SOURCES {
                registry.register(ctx, name, sources.clone())?;
            }
            Ok(Effect::Done)
        })
    }
}

/// Branch part: while the branch is loaded, compares what the checked
/// sources hold now (AGENTS.md, runtime environment, date) with what Prompt
/// adopted on this branch, and has Prompt adopt any difference. The first
/// check runs when the branch becomes Active, then every `every`. What a new
/// or resumed branch receives first is Prompt's, at `branch/start` and
/// `branch/resume`.
pub struct PromptSourcesBranchPlugin {
    branch: Key<BranchLifecycle>,
    host: Key<PromptHost>,
    configure: Key<dyn ConfigureControl>,
    prompts: Key<StateCell<PromptSnapshot>>,
    every: Duration,
}
impl DynPlugin for PromptSourcesBranchPlugin {
    fn name(&self) -> &str {
        "PromptSourcesBranch"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.branch.erase(),
            self.host.erase(),
            self.configure.erase(),
            self.prompts.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let branch = ctx.require_at(&self.branch)?;
            let host = ctx.require_at(&self.host)?;
            let configure = ctx.require_at(&self.configure)?;
            let prompts = ctx.require_at(&self.prompts)?;
            let (every, lifecycle) = (self.every, ctx.cancellation_token());
            let tasks = TaskTracker::new();
            tasks.spawn(async move {
                tokio::select! {
                    _ = lifecycle.cancelled() => return,
                    active = branch.activated() => if !active { return },
                }
                loop {
                    // Prompt::open already loaded all sources when the branch
                    // opened; wait one interval before the first background poll.
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        _ = branch.closing() => return,
                        _ = tokio::time::sleep(every) => {}
                    }
                    let mut changed = Vec::new();
                    for target in targets(CHECKED) {
                        let key = (target.source.clone(), target.scope.clone());
                        let current = tokio::select! {
                            _ = lifecycle.cancelled() => return,
                            loaded = host.0.load(target, lifecycle.child_token()) => loaded,
                        };
                        match current {
                            Ok(current) if current.as_ref() != prompts.get().entries.get(&key) => {
                                changed.push(key.0);
                            }
                            Ok(_) => {}
                            Err(error) => tracing::warn!(%error, source = key.0, "prompt source was not checked"),
                        }
                    }
                    if !changed.is_empty() {
                        let update = ConfigureUpdate {
                            sources: targets(changed.iter().map(String::as_str)),
                            model: None,
                        };
                        tokio::select! {
                            _ = lifecycle.cancelled() => return,
                            result = configure.clone().configure(update) => if let Err(error) = result {
                                tracing::warn!(%error, "changed prompt sources were not adopted");
                            },
                        }
                    }
                }
            });
            ctx.effect(move || async move {
                tasks.close();
                tasks.wait().await;
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}
