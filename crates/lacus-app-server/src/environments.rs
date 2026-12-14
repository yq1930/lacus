//! `environment.*` management methods: the environments the Web workspace
//! starts Sessions in ([environments](../../../docs/design/environments.md)).
//! An environment is a folder, the name it goes by, more folders that are its
//! Sessions' workspace too, and the variables their processes get. They are
//! the user's Settings source `environments`; `session.create` takes a copy
//! of the folders and variables, checked by the same rules.
use crate::methods::ManagementMethods;
use crate::protocol::session_cwd;
use crate::settings::{BusinessDocument, SettingsError, SettingsScope, SettingsService};
use lacus_agent_capabilities::host_platform::{holds_system_root, reserved_env_name};
use lacus_agent_capabilities::methods::{Interruption, MethodDecl, RpcError, params, reply};
use lacus_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

const NAMESPACE: &str = "environment";
const LIST: &str = "environment.list";
const SAVE: &str = "environment.save";
const DELETE: &str = "environment.delete";
const INSPECT: &str = "environment.inspect";
const CREATE_INSTRUCTIONS: &str = "environment.instructions.create";
const MAX_NAME: usize = 80;
const MAX_DIRECTORIES: usize = 16;
const MAX_VARIABLES: usize = 100;
const MAX_VARIABLE_NAME: usize = 128;
const MAX_VARIABLE_VALUE: usize = 32 * 1024;
const MAX_INSPECTED: usize = 32;

/// One environment, keyed by its folder.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Environment {
    folder: String,
    name: String,
    #[serde(default)]
    additional_directories: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// The `environments` Settings source: one environment per folder.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentsDocument {
    #[serde(default)]
    environments: Vec<Environment>,
}

impl BusinessDocument for EnvironmentsDocument {
    const NAMESPACE: &'static str = "environments";
    const USER_FILE: &'static str = "environments.json";

    fn validate(&self) -> crate::settings::Result<()> {
        let mut folders = BTreeSet::new();
        for environment in &self.environments {
            let valid = Path::new(&environment.folder).is_absolute()
                && folders.insert(environment.folder.as_str())
                && valid_name(&environment.name)
                && environment.additional_directories.len() <= MAX_DIRECTORIES
                && environment
                    .additional_directories
                    .iter()
                    .all(|directory| Path::new(directory).is_absolute())
                && checked_env(environment.env.clone()).is_ok();
            if !valid {
                return Err(SettingsError::Invalid("invalid environment"));
            }
        }
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= MAX_NAME
        && !name.chars().any(char::is_control)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FolderRequest {
    folder: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InspectRequest {
    paths: Vec<String>,
}

/// The variables a Session's processes may get: names a shell can export,
/// none Lacus sets itself, values without NUL.
pub(crate) fn checked_env(
    env: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, RpcError> {
    if env.len() > MAX_VARIABLES {
        return Err(RpcError::invalid(format!(
            "An environment has at most {MAX_VARIABLES} variables"
        )));
    }
    for (name, value) in &env {
        let exportable = name.len() <= MAX_VARIABLE_NAME
            && name
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && name
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_');
        if !exportable {
            return Err(RpcError::invalid(format!(
                "{name:?} is not a variable name: use letters, digits and _, not starting with a digit"
            )));
        }
        if reserved_env_name(name) {
            return Err(RpcError::invalid(format!(
                "{name} is set by Lacus for every process and cannot be changed"
            )));
        }
        if value.contains('\0') || value.len() > MAX_VARIABLE_VALUE {
            return Err(RpcError::invalid(format!(
                "The value of {name} holds a NUL or is longer than 32 KiB"
            )));
        }
    }
    Ok(env)
}

/// A folder as `session.create` takes `cwd`: accessible, absolute and canonical.
async fn checked_folder(folder: &str) -> Result<String, RpcError> {
    session_cwd(folder)
        .await
        .map_err(|_| RpcError::invalid(format!("{folder} is not an accessible absolute directory")))
}

/// The additional directories of a Session in `cwd`: accessible directories,
/// canonical and UTF-8, without repeats or ones inside `cwd`, none holding a
/// system root that process isolation keeps read-only.
pub(crate) async fn checked_directories(
    cwd: &str,
    directories: Vec<String>,
) -> Result<Vec<String>, RpcError> {
    if directories.len() > MAX_DIRECTORIES {
        return Err(RpcError::invalid(format!(
            "An environment has at most {MAX_DIRECTORIES} additional directories"
        )));
    }
    let mut checked: Vec<String> = Vec::new();
    for directory in directories {
        let path = checked_folder(&directory).await?;
        if holds_system_root(Path::new(&path)) {
            return Err(RpcError::invalid(format!(
                "{path} holds system folders and cannot be a workspace"
            )));
        }
        if !Path::new(&path).starts_with(cwd) && !checked.contains(&path) {
            checked.push(path);
        }
    }
    Ok(checked)
}

struct Environments {
    settings: Arc<SettingsService>,
    /// Where the user's own instruction files live; inspection stops below it.
    home: Option<PathBuf>,
}

impl Environments {
    async fn read(&self, cancel: &CancellationToken) -> Result<Vec<Environment>, RpcError> {
        Ok(self
            .settings
            .read::<EnvironmentsDocument>(SettingsScope::User, cancel)
            .await
            .map_err(error)?
            .document
            .environments)
    }

    /// Applies `change` to the stored environments when it changes them, again
    /// after a write that raced it.
    async fn change(
        &self,
        cancel: &CancellationToken,
        change: impl Fn(&mut Vec<Environment>) -> bool,
    ) -> Result<(), RpcError> {
        loop {
            let current = self
                .settings
                .read::<EnvironmentsDocument>(SettingsScope::User, cancel)
                .await
                .map_err(error)?;
            let mut document = current.document;
            if !change(&mut document.environments) {
                return Ok(());
            }
            match self
                .settings
                .update(SettingsScope::User, &current.revision, document, cancel)
                .await
            {
                Ok(_) => return Ok(()),
                Err(SettingsError::Conflict) => continue,
                Err(other) => return Err(error(other)),
            }
        }
    }

    async fn list(&self, cancel: &CancellationToken) -> Result<Value, RpcError> {
        let mut environments = self.read(cancel).await?;
        environments.sort_by_cached_key(|environment| environment.name.to_lowercase());
        reply(json!({ "environments": environments }))
    }

    async fn save(
        &self,
        environment: Environment,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let folder = checked_folder(&environment.folder).await?;
        let name = environment.name.trim().to_owned();
        if !valid_name(&name) {
            return Err(RpcError::invalid(format!(
                "An environment's name has 1 to {MAX_NAME} characters"
            )));
        }
        let saved = Environment {
            additional_directories: checked_directories(
                &folder,
                environment.additional_directories,
            )
            .await?,
            env: checked_env(environment.env)?,
            folder,
            name,
        };
        self.change(cancel, |environments| {
            environments.retain(|other| other.folder != saved.folder);
            environments.push(saved.clone());
            environments.sort_by(|left, right| left.folder.cmp(&right.folder));
            true
        })
        .await?;
        reply(saved)
    }

    async fn delete(
        &self,
        request: FolderRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        self.change(cancel, |environments| {
            let before = environments.len();
            environments.retain(|other| other.folder != request.folder);
            environments.len() != before
        })
        .await?;
        reply(json!({}))
    }

    /// Whether each path is a directory, and the instruction file its Sessions
    /// would read as project instructions: `AGENTS.md`, or without one Claude
    /// Code's `CLAUDE.md`, `.claude/CLAUDE.md` or `CLAUDE.local.md`, short of
    /// the user's own.
    async fn inspect(&self, request: InspectRequest) -> Result<Value, RpcError> {
        if request.paths.len() > MAX_INSPECTED {
            return Err(RpcError::invalid(format!(
                "Inspect at most {MAX_INSPECTED} paths at once"
            )));
        }
        let home = self.home.clone();
        let folders = tokio::task::spawn_blocking(move || {
            request
                .paths
                .into_iter()
                .map(|path| {
                    let directory = Path::new(&path).is_absolute()
                        .then(|| std::fs::canonicalize(&path).ok())
                        .flatten()
                        .filter(|canonical| canonical.is_dir());
                    let instructions = directory.as_deref().and_then(|directory| {
                        let ancestors = directory
                            .ancestors()
                            .take_while(|ancestor| {
                                home.as_deref().is_none_or(|home| !home.starts_with(ancestor))
                            })
                            .collect::<Vec<_>>();
                        ancestors
                            .iter()
                            .map(|ancestor| ancestor.join("AGENTS.md"))
                            .find(|candidate| candidate.is_file())
                            .or_else(|| {
                                ancestors
                                    .iter()
                                    .flat_map(|ancestor| {
                                        [
                                            ancestor.join("CLAUDE.md"),
                                            ancestor.join(".claude").join("CLAUDE.md"),
                                            ancestor.join("CLAUDE.local.md"),
                                        ]
                                    })
                                    .find(|candidate| candidate.is_file())
                            })
                    });
                    json!({
                        "path": path,
                        "directory": directory.is_some(),
                        "instructions": instructions.map(|file| file.to_string_lossy().into_owned()),
                    })
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| RpcError::app(-32000, "environment_failed", error.to_string()))?;
        reply(json!({ "folders": folders }))
    }

    /// Creates an empty `AGENTS.md` in the folder, or names the one there.
    async fn create_instructions(&self, request: FolderRequest) -> Result<Value, RpcError> {
        let folder = checked_folder(&request.folder).await?;
        let path = Path::new(&folder).join("AGENTS.md");
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(failed(&error)),
        }
        reply(json!({ "path": path.to_string_lossy() }))
    }
}

fn failed(error: &std::io::Error) -> RpcError {
    RpcError::app(-32000, "environment_failed", error.to_string())
}

fn error(error: SettingsError) -> RpcError {
    let kind = match &error {
        SettingsError::Closed => return RpcError::reloading(),
        SettingsError::Cancelled => "operation_interrupted",
        SettingsError::Invalid(_) => "environment_store_invalid",
        _ => "environment_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

pub(crate) struct EnvironmentsPlugin {
    settings: Key<SettingsService>,
    methods: Key<ManagementMethods>,
    platform_home: Option<PathBuf>,
}

impl EnvironmentsPlugin {
    pub(crate) fn new(names: &Names<'_>, platform_home: Option<PathBuf>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
            platform_home,
        })
    }
}

impl DynPlugin for EnvironmentsPlugin {
    fn name(&self) -> &str {
        "Environments"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.methods.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            settings.register::<EnvironmentsDocument>(ctx)?;
            let methods = ctx.require_at(&self.methods)?;
            let environments = Arc::new(Environments {
                settings: settings.clone(),
                home: self.platform_home.clone().or_else(std::env::home_dir),
            });
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new(LIST, false, Interruption::Report),
                    MethodDecl::new(SAVE, true, Interruption::Drain),
                    MethodDecl::new(DELETE, true, Interruption::Drain),
                    MethodDecl::new(INSPECT, false, Interruption::Report),
                    MethodDecl::new(CREATE_INSTRUCTIONS, true, Interruption::Drain),
                ],
                Arc::new(move |method, value, stopping, _| {
                    let environments = environments.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            LIST => environments.list(&stopping).await,
                            SAVE => environments.save(params(value)?, &stopping).await,
                            DELETE => environments.delete(params(value)?, &stopping).await,
                            INSPECT => environments.inspect(params(value)?).await,
                            CREATE_INSTRUCTIONS => {
                                environments.create_instructions(params(value)?).await
                            }
                            _ => unreachable!("registered environment method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
