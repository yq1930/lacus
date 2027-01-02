//! The `lsp` tool: read-only language-server queries in the Session's
//! workspace ([design](../../../docs/design/plugins/Lsp.md)).
mod server;

use crate::settings::{
    BusinessDocument, SettingsError, SettingsScope, SettingsService, SourceDeclaration,
};
use lacus_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
    workspace_tools::{PostEditDiagnostics, PostEditDiagnosticsHook},
};
use lacus_agent_runtime::{Names, PartRegistry, PartScope, SessionConfig};
use lacus_agent_types::{ToolCall, ToolContent, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use server::{
    Answer, CallHierarchyEdge, Diagnostic, Launch, Location, Query, Server, Symbol, WorkspaceSymbol,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use url::Url;

const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);
const MAX_LOCATIONS: usize = 100;
const MAX_SYMBOLS: usize = 200;
const MAX_DIAGNOSTICS: usize = 100;
const MAX_RESULT_CHARS: usize = 16_000;
const MAX_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;

const DESCRIPTION: &str = "Ask the workspace's language server about the code: goToDefinition, findReferences (includes the declaration), goToImplementation, hover, incomingCalls (callers), or outgoingCalls (callees) need path plus 1-based line and UTF-16 character; documentSymbol returns a compact outline of a file; diagnostics returns current errors and warnings; workspaceSymbol searches symbols across the workspace by query (path optional to pick a server).";

/// The `lsp` document: language servers by id. An entry replaces the
/// built-in server with its id, and claims its extensions from every
/// built-in server.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LspDocument {
    #[serde(default)]
    servers: BTreeMap<String, ServerConfig>,
}

/// The language servers plugins registered, by plugin id (PluginManager §3.7).
/// PluginManager's owner operations write them and Lsp keeps them here, so a
/// registration survives Lsp's reload; a server's call id is `<plugin>:<server>`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LspPlugins {
    #[serde(default)]
    pub plugins: BTreeMap<String, LspPluginServers>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// One plugin's directory and the servers it registered.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LspPluginServers {
    pub dir: PathBuf,
    pub servers: BTreeMap<String, ServerConfig>,
}
impl BusinessDocument for LspPlugins {
    const NAMESPACE: &'static str = "lsp-plugins";
    const USER_FILE: &'static str = "lsp-plugins.json";

    fn validate(&self) -> crate::settings::Result<()> {
        let invalid = self.extra.contains_key("plugins")
            || self.plugins.iter().any(|(plugin, registration)| {
                plugin.trim().is_empty()
                    || !registration.dir.is_absolute()
                    || registration.servers.is_empty()
                    || registration.servers.iter().any(|(id, server)| {
                        id.trim().is_empty()
                            || id.chars().any(char::is_whitespace)
                            || server.command.is_empty()
                            || server.extension_to_language.is_empty()
                            || server
                                .extension_to_language
                                .iter()
                                .any(|(extension, language)| {
                                    !valid_extension(extension) || language.is_empty()
                                })
                    })
            });
        if invalid {
            return Err(SettingsError::Invalid(
                "invalid language server plugin registration",
            ));
        }
        Ok(())
    }
}

/// `^\.[a-z0-9_+-]+$`: the extension form Lsp selects servers by.
fn valid_extension(extension: &str) -> bool {
    extension.strip_prefix('.').is_some_and(|rest| {
        !rest.is_empty()
            && rest.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'_' | b'+' | b'-')
            })
    })
}

/// One language server's command and the extensions it serves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerConfig {
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub extension_to_language: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initialization_options: Option<Value>,
}

pub fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: "lsp".into(),
        user_file: "lsp.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "servers": {
                    "type": "object",
                    "default": {},
                    "additionalProperties": {
                        "type": "object",
                        "required": ["command", "extensionToLanguage"],
                        "additionalProperties": false,
                        "properties": {
                            "command": { "type": "string", "minLength": 1 },
                            "args": { "type": "array", "items": { "type": "string" } },
                            "env": {
                                "type": "object",
                                "additionalProperties": { "type": "string" }
                            },
                            "extensionToLanguage": {
                                "type": "object",
                                "minProperties": 1,
                                "propertyNames": { "pattern": "^\\.[a-z0-9_+-]+$" },
                                "additionalProperties": { "type": "string", "minLength": 1 }
                            },
                            "initializationOptions": {}
                        }
                    }
                }
            }
        }),
        user_only: vec!["/servers".into()],
    }
}

/// The servers a call uses when they are on PATH, unless `lsp` replaces
/// them. Multiple candidates for the same extension are ordered by preference
/// and resolved by checking PATH availability first.
fn built_in() -> Vec<(&'static str, ServerConfig)> {
    let server = |command: &str,
                  args: &[&str],
                  languages: &[(&str, &str)],
                  initialization_options: Option<Value>| ServerConfig {
        command: command.into(),
        args: args.iter().map(|arg| (*arg).into()).collect(),
        env: BTreeMap::new(),
        extension_to_language: languages
            .iter()
            .map(|(extension, language)| ((*extension).into(), (*language).into()))
            .collect(),
        initialization_options,
    };
    vec![
        (
            "rust-analyzer",
            server(
                "rust-analyzer",
                &[],
                &[(".rs", "rust")],
                Some(json!({
                    "cargo": { "buildScripts": { "enable": false } },
                    "procMacro": { "enable": false },
                    "checkOnSave": false,
                    "files": { "watcher": "server" },
                })),
            ),
        ),
        (
            "typescript-language-server",
            server(
                "typescript-language-server",
                &["--stdio"],
                &[
                    (".ts", "typescript"),
                    (".tsx", "typescriptreact"),
                    (".mts", "typescript"),
                    (".cts", "typescript"),
                    (".js", "javascript"),
                    (".jsx", "javascriptreact"),
                    (".mjs", "javascript"),
                    (".cjs", "javascript"),
                ],
                Some(json!({ "tsserver": { "useSyntaxServer": "never" } })),
            ),
        ),
        (
            "vtsls",
            server(
                "vtsls",
                &["--stdio"],
                &[
                    (".ts", "typescript"),
                    (".tsx", "typescriptreact"),
                    (".mts", "typescript"),
                    (".cts", "typescript"),
                    (".js", "javascript"),
                    (".jsx", "javascriptreact"),
                    (".mjs", "javascript"),
                    (".cjs", "javascript"),
                ],
                None,
            ),
        ),
        (
            "vue-language-server",
            server(
                "vue-language-server",
                &["--stdio"],
                &[(".vue", "vue")],
                None,
            ),
        ),
        ("gopls", server("gopls", &[], &[(".go", "go")], None)),
        (
            "basedpyright",
            server(
                "basedpyright-langserver",
                &["--stdio"],
                &[(".py", "python"), (".pyi", "python")],
                None,
            ),
        ),
        (
            "pyright",
            server(
                "pyright-langserver",
                &["--stdio"],
                &[(".py", "python"), (".pyi", "python")],
                None,
            ),
        ),
        (
            "pylsp",
            server(
                "pylsp",
                &[],
                &[(".py", "python"), (".pyi", "python")],
                None,
            ),
        ),
        (
            "clangd",
            server(
                "clangd",
                &[],
                &[
                    (".c", "c"),
                    (".h", "cpp"),
                    (".cc", "cpp"),
                    (".cpp", "cpp"),
                    (".cxx", "cpp"),
                    (".hpp", "cpp"),
                ],
                None,
            ),
        ),
        ("zls", server("zls", &[], &[(".zig", "zig")], None)),
        (
            "ruby-lsp",
            server("ruby-lsp", &[], &[(".rb", "ruby")], None),
        ),
    ]
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn command_exists_in_dir(dir: &Path, command: &str) -> Option<PathBuf> {
    let direct = dir.join(command);
    if is_executable_file(&direct) {
        return Some(direct);
    }
    #[cfg(windows)]
    for ext in [".exe", ".cmd", ".bat"] {
        let with_ext = dir.join(format!("{command}{ext}"));
        if is_executable_file(&with_ext) {
            return Some(with_ext);
        }
    }
    None
}

fn command_on_path(command: &str) -> bool {
    let candidate = Path::new(command);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| command_exists_in_dir(&dir, command).is_some())
}

/// The server for files with `extension`: the user's `lsp` server that lists
/// it, else the first plugin server that lists it in plugin id then server id
/// order, else the built-in server that lists it and is not replaced by a
/// configured server of its id.
fn select_in_root(
    mut document: LspDocument,
    plugins: &LspPlugins,
    extension: &str,
    _project_root: Option<&Path>,
    _workspace_root: Option<&Path>,
) -> Result<Option<(String, ServerConfig)>, LspError> {
    let claims: Vec<String> = document
        .servers
        .iter()
        .filter(|(_, server)| server.extension_to_language.contains_key(extension))
        .map(|(id, _)| id.clone())
        .collect();
    match claims.as_slice() {
        [] => {}
        [id] => return Ok(document.servers.remove_entry(id)),
        [first, second, ..] => {
            return Err(LspError::settings(format!(
                "{first} and {second} both list {extension} in lsp.json."
            )));
        }
    }
    if let Some((id, server)) = plugins.plugins.iter().find_map(|(plugin, registration)| {
        registration
            .servers
            .iter()
            .find(|(_, server)| server.extension_to_language.contains_key(extension))
            .map(|(server, config)| (format!("{plugin}:{server}"), config.clone()))
    }) {
        return Ok(Some((id, server)));
    }
    let candidates: Vec<(String, ServerConfig)> = built_in()
        .into_iter()
        .filter(|(id, server)| {
            !document.servers.contains_key(*id)
                && server.extension_to_language.contains_key(extension)
        })
        .map(|(id, server)| (id.to_owned(), server))
        .collect();
    // Built-in servers only resolve from trusted PATH so ReadOnly/Plan modes
    // never execute untrusted binaries embedded in a repository's node_modules
    // or virtualenv; users can still configure custom paths via user lsp.json.
    if let Some(installed) = candidates
        .iter()
        .find(|(_, server)| command_on_path(&server.command))
    {
        return Ok(Some(installed.clone()));
    }
    Ok(candidates.into_iter().next())
}

/// Lsp's owner operations (PluginManager §3.7): PluginManager registers and
/// withdraws a plugin's `lspServers` document here, and Lsp keeps it in
/// `lsp-plugins`.
pub struct LspService {
    settings: Arc<SettingsService>,
    /// Why the last registration of a plugin was refused, by plugin id.
    refused: Mutex<BTreeMap<String, String>>,
}
impl LspService {
    /// Adds or replaces the language servers of `plugin` (a plugin id,
    /// PluginManager §3.7), replacing `${CLAUDE_PLUGIN_ROOT}` and
    /// `${LACUS_PLUGIN_ROOT}` in its command, every argument and every
    /// environment value with `dir`. The registration is kept in
    /// `lsp-plugins.json` and survives Lsp's reload. A document that does not
    /// convert or validate is refused: the plugin then has none, and
    /// [`Self::plugin_refusal`] reports why.
    pub async fn register_plugin(
        &self,
        plugin: String,
        dir: PathBuf,
        document: Value,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<()> {
        let registration = plugin_servers(document, &dir).and_then(|servers| {
            let registration = LspPluginServers { dir, servers };
            LspPlugins {
                plugins: BTreeMap::from([(plugin.clone(), registration.clone())]),
                extra: BTreeMap::new(),
            }
            .validate()
            .map(|()| registration)
            .map_err(|error| error.to_string())
        });
        let (result, refusal) = match registration {
            Ok(registration) => {
                let result = self
                    .set_plugin(plugin.clone(), Some(registration), cancel)
                    .await;
                let refusal = result.as_ref().err().map(ToString::to_string);
                (result, refusal)
            }
            Err(reason) => {
                let _ = self.set_plugin(plugin.clone(), None, cancel).await;
                (
                    Err(SettingsError::Invalid("invalid language server document")),
                    Some(reason),
                )
            }
        };
        let mut refused = self.refused.lock().unwrap();
        match refusal {
            Some(reason) => {
                refused.insert(plugin, reason);
            }
            None => {
                refused.remove(&plugin);
            }
        };
        result
    }

    /// Withdraws the language servers of `plugin`; nothing when it registered
    /// none.
    pub async fn withdraw_plugin(
        &self,
        plugin: String,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<()> {
        self.refused.lock().unwrap().remove(&plugin);
        self.set_plugin(plugin, None, cancel).await
    }

    /// Why Lsp refused the last document `plugin` registered.
    pub fn plugin_refusal(&self, plugin: &str) -> Option<String> {
        self.refused.lock().unwrap().get(plugin).cloned()
    }

    /// The plugin ids whose language servers Lsp holds.
    pub async fn plugins(
        &self,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<Vec<String>> {
        Ok(self
            .settings
            .read::<LspPlugins>(SettingsScope::User, cancel)
            .await?
            .document
            .plugins
            .into_keys()
            .collect())
    }

    /// Registers or withdraws one entry. Registrations of different plugins
    /// commute, so a lost race on the shared document is retried rather than
    /// reported as a conflict the caller cannot observe.
    async fn set_plugin(
        &self,
        plugin: String,
        registration: Option<LspPluginServers>,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<()> {
        loop {
            let current = self
                .settings
                .read::<LspPlugins>(SettingsScope::User, cancel)
                .await?;
            let mut document = current.document;
            if document.plugins.get(&plugin) == registration.as_ref() {
                return Ok(());
            }
            match &registration {
                Some(registration) => {
                    document
                        .plugins
                        .insert(plugin.clone(), registration.clone());
                }
                None => {
                    document.plugins.remove(&plugin);
                }
            }
            match self
                .settings
                .update(SettingsScope::User, &current.revision, document, cancel)
                .await
            {
                Ok(_) => return Ok(()),
                Err(SettingsError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

/// A plugin's `lspServers` document as Lsp server configurations. Both
/// `${CLAUDE_PLUGIN_ROOT}` and `${LACUS_PLUGIN_ROOT}` become `dir`, and
/// extensions are lowercased with an already lowercase key winning.
fn plugin_servers(document: Value, dir: &Path) -> Result<BTreeMap<String, ServerConfig>, String> {
    let Value::Object(document) = document else {
        return Err("lspServers must be an object of language servers".into());
    };
    if document.is_empty() {
        return Err("lspServers must be an object of language servers".into());
    }
    let root = dir.to_string_lossy();
    let root = root.as_ref();
    let expand = |value: &str| {
        value
            .replace("${CLAUDE_PLUGIN_ROOT}", root)
            .replace("${LACUS_PLUGIN_ROOT}", root)
    };
    let mut servers = BTreeMap::new();
    for (id, value) in document {
        let Value::Object(fields) = value else {
            return Err(format!("language server {id} must be an object"));
        };
        if let Some(transport) = fields.get("transport")
            && transport.as_str() != Some("stdio")
        {
            let transport = transport
                .as_str()
                .map_or_else(|| transport.to_string(), str::to_owned);
            return Err(format!(
                "language server {id} uses transport {transport}; Lacus runs stdio servers only"
            ));
        }
        let command = fields
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.is_empty())
            .ok_or_else(|| format!("language server {id} needs a non-empty command"))?;
        let args = match fields.get("args") {
            None => Vec::new(),
            Some(Value::Array(args)) => args
                .iter()
                .map(|arg| {
                    arg.as_str()
                        .map(expand)
                        .ok_or_else(|| format!("language server {id}: args must be strings"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => {
                return Err(format!(
                    "language server {id}: args must be an array of strings"
                ));
            }
        };
        let env = match fields.get("env") {
            None => BTreeMap::new(),
            Some(Value::Object(env)) => env
                .iter()
                .map(|(name, value)| {
                    value
                        .as_str()
                        .map(|value| (name.clone(), expand(value)))
                        .ok_or_else(|| {
                            format!("language server {id}: env value for {name} must be a string")
                        })
                })
                .collect::<Result<BTreeMap<_, _>, _>>()?,
            Some(_) => {
                return Err(format!(
                    "language server {id}: env must be an object of strings"
                ));
            }
        };
        let languages = match fields.get("extensionToLanguage") {
            Some(Value::Object(languages)) if !languages.is_empty() => languages,
            _ => {
                return Err(format!(
                    "language server {id} needs a non-empty extensionToLanguage object"
                ));
            }
        };
        let mut extension_to_language = BTreeMap::new();
        let mut extensions: Vec<_> = languages.iter().collect();
        extensions.sort_by(|left, right| left.0.cmp(right.0));
        for (extension, language) in extensions {
            let language = language
                .as_str()
                .filter(|language| !language.is_empty())
                .ok_or_else(|| {
                    format!(
                        "language server {id}: extension {extension} needs a non-empty language"
                    )
                })?;
            let key = extension.to_lowercase();
            if !valid_extension(&key) {
                return Err(format!(
                    "language server {id}: extension {key} is not valid"
                ));
            }
            if extension.as_str() == key.as_str() || !extension_to_language.contains_key(&key) {
                extension_to_language.insert(key, language.to_owned());
            }
        }
        servers.insert(
            id,
            ServerConfig {
                command: expand(command),
                args,
                env,
                extension_to_language,
                initialization_options: fields.get("initializationOptions").cloned(),
            },
        );
    }
    Ok(servers)
}

#[derive(Clone, Debug)]
struct LspError {
    code: &'static str,
    message: String,
}

impl LspError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    fn invalid(message: impl Into<String>) -> Self {
        Self::new("LSP_INVALID_INPUT", message)
    }
    fn unavailable(message: impl Into<String>) -> Self {
        Self::new("LSP_UNAVAILABLE", message)
    }
    fn unsupported(message: impl Into<String>) -> Self {
        Self::new("LSP_UNSUPPORTED_OPERATION", message)
    }
    fn failed(message: impl Into<String>) -> Self {
        Self::new("LSP_SERVER_FAILED", message)
    }
    fn timeout(message: impl Into<String>) -> Self {
        Self::new("LSP_TIMEOUT", message)
    }
    fn settings(message: impl Into<String>) -> Self {
        Self::new("LSP_SETTINGS_INVALID", message)
    }
    fn cancelled() -> Self {
        Self::new("LSP_CANCELLED", "Call cancelled.")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    GoToDefinition,
    FindReferences,
    GoToImplementation,
    Hover,
    DocumentSymbol,
    Diagnostics,
    WorkspaceSymbol,
    IncomingCalls,
    OutgoingCalls,
}

impl Operation {
    const ALL: [Self; 9] = [
        Self::GoToDefinition,
        Self::FindReferences,
        Self::GoToImplementation,
        Self::Hover,
        Self::DocumentSymbol,
        Self::Diagnostics,
        Self::WorkspaceSymbol,
        Self::IncomingCalls,
        Self::OutgoingCalls,
    ];
    fn name(self) -> &'static str {
        match self {
            Self::GoToDefinition => "goToDefinition",
            Self::FindReferences => "findReferences",
            Self::GoToImplementation => "goToImplementation",
            Self::Hover => "hover",
            Self::DocumentSymbol => "documentSymbol",
            Self::Diagnostics => "diagnostics",
            Self::WorkspaceSymbol => "workspaceSymbol",
            Self::IncomingCalls => "incomingCalls",
            Self::OutgoingCalls => "outgoingCalls",
        }
    }
    fn method(self) -> &'static str {
        match self {
            Self::GoToDefinition => "textDocument/definition",
            Self::FindReferences => "textDocument/references",
            Self::GoToImplementation => "textDocument/implementation",
            Self::Hover => "textDocument/hover",
            Self::DocumentSymbol => "textDocument/documentSymbol",
            Self::Diagnostics => "textDocument/diagnostic",
            Self::WorkspaceSymbol => "workspace/symbol",
            Self::IncomingCalls => "callHierarchy/incomingCalls",
            Self::OutgoingCalls => "callHierarchy/outgoingCalls",
        }
    }
    fn capability(self) -> &'static str {
        match self {
            Self::GoToDefinition => "definitionProvider",
            Self::FindReferences => "referencesProvider",
            Self::GoToImplementation => "implementationProvider",
            Self::Hover => "hoverProvider",
            Self::DocumentSymbol => "documentSymbolProvider",
            Self::Diagnostics => "diagnosticProvider",
            Self::WorkspaceSymbol => "workspaceSymbolProvider",
            Self::IncomingCalls | Self::OutgoingCalls => "callHierarchyProvider",
        }
    }
    fn needs_position(self) -> bool {
        !matches!(
            self,
            Self::DocumentSymbol | Self::Diagnostics | Self::WorkspaceSymbol
        )
    }
}

/// The model's arguments with their 1-based coordinates.
struct Request {
    operation: Operation,
    path: Option<String>,
    query: Option<String>,
    line: u64,
    character: u64,
}

impl Request {
    fn parse(input: &Map<String, Value>) -> Result<Self, LspError> {
        if let Some(name) = input.keys().find(|name| {
            !["operation", "path", "line", "character", "query"].contains(&name.as_str())
        }) {
            return Err(LspError::invalid(format!("Unknown parameter {name}.")));
        }
        let operation = input
            .get("operation")
            .and_then(Value::as_str)
            .and_then(|name| Operation::ALL.into_iter().find(|op| op.name() == name))
            .ok_or_else(|| {
                LspError::invalid(
                    "operation must be goToDefinition, findReferences, goToImplementation, hover, documentSymbol, diagnostics, workspaceSymbol, incomingCalls or outgoingCalls.",
                )
            })?;
        let path = match input.get("path") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|path| !path.trim().is_empty())
                    .ok_or_else(|| LspError::invalid("path must be a non-empty string."))?
                    .to_owned(),
            ),
        };
        let query = match input.get("query") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| LspError::invalid("query must be a string."))?
                    .to_owned(),
            ),
        };
        if operation == Operation::WorkspaceSymbol {
            if query.as_deref().is_none_or(|q| q.trim().is_empty()) {
                return Err(LspError::invalid(
                    "query must be a non-empty string for workspaceSymbol.",
                ));
            }
        } else if path.is_none() {
            return Err(LspError::invalid("path must be a non-empty string."));
        }
        let coordinate = |name: &str| -> Result<Option<u64>, LspError> {
            match input.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => one_based(value).map(Some).ok_or_else(|| {
                    LspError::invalid(format!("{name} must be a positive integer."))
                }),
            }
        };
        let (line, character) = if operation.needs_position() {
            (
                coordinate("line")?
                    .ok_or_else(|| LspError::invalid("line must be a positive integer."))?,
                coordinate("character")?
                    .ok_or_else(|| LspError::invalid("character must be a positive integer."))?,
            )
        } else {
            (
                coordinate("line")?.unwrap_or(0),
                coordinate("character")?.unwrap_or(0),
            )
        };
        Ok(Self {
            operation,
            path,
            query,
            line,
            character,
        })
    }
}

fn one_based(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| n.fract() == 0.0 && *n >= 1.0 && *n <= u32::MAX as f64)
                .map(|n| n as u64)
        })
        .filter(|n| *n >= 1)
}

/// The zero-based protocol position of a 1-based line and UTF-16 character.
fn position(text: &str, line: u64, character: u64) -> Result<(u64, u64), LspError> {
    let Some(content) = usize::try_from(line - 1)
        .ok()
        .and_then(|index| text.split('\n').nth(index))
    else {
        return Err(LspError::invalid(format!(
            "line {line} is past the end of the file ({} lines).",
            text.lines().count()
        )));
    };
    let width = content
        .strip_suffix('\r')
        .unwrap_or(content)
        .encode_utf16()
        .count() as u64;
    if character > width + 1 {
        return Err(LspError::invalid(format!(
            "character {character} is past the end of line {line} ({width} UTF-16 code units)."
        )));
    }
    Ok((line - 1, character - 1))
}

pub struct LspPlugin {
    settings: Key<SettingsService>,
    parts: Key<PartRegistry>,
}

impl LspPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for LspPlugin {
    fn name(&self) -> &str {
        "lsp"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let parts = ctx.require_at(&self.parts)?;
            settings.register_declared(ctx, source_declaration())?;
            settings.register::<LspPlugins>(ctx)?;
            ctx.provide_as::<LspService>(Arc::new(LspService {
                settings: settings.clone(),
                refused: Mutex::default(),
            }))?;
            PartRegistry::register(&parts, ctx, PartScope::Session, "Lsp", |mount| {
                Ok(Some(Box::new(LspSessionPlugin::new(mount.names)?)))
            })?;
            Ok(Effect::Done)
        })
    }
}

struct LspSessionPlugin {
    settings: Key<SettingsService>,
    tools: Key<ToolRegistry>,
    config: Key<SessionConfig>,
    post_edit: Key<PostEditDiagnosticsHook>,
}

impl LspSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            tools: names.key()?,
            config: names.key()?,
            post_edit: names.key()?,
        })
    }
}

impl DynPlugin for LspSessionPlugin {
    fn name(&self) -> &str {
        "Lsp"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.tools.erase(),
            self.config.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let tools = ctx.require_at(&self.tools)?;
            let config = ctx.require_at(&self.config)?;
            let state = Arc::new(SessionState {
                settings,
                cwd: config.cwd.clone(),
                servers: Arc::default(),
                unavailable_warmup: Mutex::new(HashMap::new()),
                closing: CancellationToken::new(),
                inflight: TaskTracker::new(),
            });
            let cleanup = state.clone();
            ctx.effect(move || async move {
                cleanup.close().await;
                Ok(())
            })?;
            ctx.provide_at(
                self.post_edit.clone(),
                Arc::new(PostEditDiagnosticsHook(Arc::new(PostEditLspHook(
                    state.clone(),
                )))),
            )?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: "lsp".into(),
                        description: DESCRIPTION.into(),
                        input_schema: serde_json::from_value(input_schema())
                            .expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: Some("read_filesystem".into()),
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(LspToolHandler(state)),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

struct LspToolHandler(Arc<SessionState>);

impl ToolHandler for LspToolHandler {
    fn is_read_only_hint(&self) -> bool {
        true
    }

    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let state = self.0.clone();
        Box::pin(async move { Ok(state.execute(call, cancel).await) })
    }
}

struct ServerSlot {
    server: Arc<Server>,
    last_used: Instant,
    extensions: std::collections::HashSet<String>,
}

const WARMUP_NEGATIVE_TTL: Duration = Duration::from_secs(300);

/// A Session's servers, keyed by `(server_id, project_root)` so monorepo
/// subprojects coexist without clobbering each other, retired after
/// [`IDLE_CLOSE`] without use, and stopped when this part unloads.
struct SessionState {
    settings: Arc<SettingsService>,
    cwd: String,
    servers: Arc<Mutex<HashMap<(String, PathBuf), ServerSlot>>>,
    /// Negative cache of `(extension, project_root)` pairs whose background
    /// warmup found no usable LSP server, preventing repeated spawn attempts on
    /// every single edit while allowing sibling monorepo packages with local
    /// language servers to warm up independently.
    unavailable_warmup: Mutex<HashMap<(String, PathBuf), Instant>>,
    closing: CancellationToken,
    inflight: TaskTracker,
}

impl SessionState {
    async fn execute(self: &Arc<Self>, call: ToolCall, cancel: CancellationToken) -> ToolResult {
        if self.closing.is_cancelled() || cancel.is_cancelled() {
            return error_result(&LspError::cancelled());
        }
        let owner = self.clone();
        let handle = self
            .inflight
            .spawn(async move { owner.run_call(call, cancel).await });
        handle
            .await
            .unwrap_or_else(|_| error_result(&LspError::cancelled()))
    }

    async fn run_call(&self, call: ToolCall, cancel: CancellationToken) -> ToolResult {
        let stop = self.closing.child_token();
        let answer = self.answer(&call.input, &stop);
        tokio::pin!(answer);
        let outcome = loop {
            tokio::select! {
                outcome = &mut answer => break outcome,
                () = cancel.cancelled(), if !stop.is_cancelled() => stop.cancel(),
            }
        };
        match outcome {
            Ok(text) => ToolResult {
                content: ToolContent::Text(text),
                structured_content: None,
                is_error: None,
                blob_refs: None,
                context_messages: None,
                background_task: None,
                effects: None,
            },
            Err(error) => error_result(&error),
        }
    }

    async fn answer(
        &self,
        input: &Map<String, Value>,
        stop: &CancellationToken,
    ) -> Result<String, LspError> {
        let deadline = Instant::now() + CALL_TIMEOUT;
        let request = Request::parse(input)?;
        let snapshot = self
            .settings
            .read_declared("lsp", SettingsScope::User, stop)
            .await
            .map_err(|_| {
                if stop.is_cancelled() {
                    LspError::cancelled()
                } else {
                    LspError::settings("The lsp settings could not be read.")
                }
            })?;
        let plugins = self
            .settings
            .read::<LspPlugins>(SettingsScope::User, stop)
            .await
            .map_err(|_| {
                if stop.is_cancelled() {
                    LspError::cancelled()
                } else {
                    LspError::settings("The language servers plugins registered could not be read.")
                }
            })?;
        let document: LspDocument = serde_json::from_value(snapshot.document)
            .map_err(|_| LspError::settings("The lsp settings are invalid."))?;
        let root = tokio::fs::canonicalize(&self.cwd).await.map_err(|_| {
            LspError::invalid(format!(
                "The Session workspace {} is not accessible.",
                self.cwd
            ))
        })?;
        if request.operation == Operation::WorkspaceSymbol {
            let query_text = request.query.as_deref().unwrap_or_default().trim();
            let server = if let Some(req_path) = request.path.as_deref() {
                let file = tokio::fs::canonicalize(root.join(req_path))
                    .await
                    .map_err(|_| LspError::invalid(format!("{req_path} does not exist.")))?;
                if !file.starts_with(&root) {
                    return Err(LspError::invalid(format!(
                        "{req_path} is outside the Session workspace {}.",
                        root.display()
                    )));
                }
                let extension = file
                    .extension()
                    .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))
                    .unwrap_or_default();
                let project_root = detect_project_root(&file, &root, &extension);
                let Some((id, config)) = select_in_root(
                    document,
                    &plugins.document,
                    &extension,
                    Some(&project_root),
                    Some(&root),
                )?
                else {
                    return Err(LspError::unavailable(format!(
                        "No language server is configured or detected for {req_path}."
                    )));
                };
                let extensions: std::collections::HashSet<String> =
                    config.extension_to_language.keys().cloned().collect();
                self.server(
                    Launch {
                        id,
                        command: config.command,
                        args: config.args,
                        env: config.env,
                        initialization_options: config.initialization_options,
                        root: project_root,
                    },
                    extensions,
                )?
            } else {
                let warm = {
                    let mut servers = self
                        .servers
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    let active = servers
                        .values_mut()
                        .filter(|slot| !slot.server.failed())
                        .max_by_key(|slot| slot.last_used);
                    if let Some(slot) = active {
                        slot.last_used = Instant::now();
                        Some(slot.server.clone())
                    } else {
                        None
                    }
                };
                match warm {
                    Some(server) => server,
                    None => {
                        let detected_ext = detect_workspace_extension(&root);
                        if let Some(ext) = detected_ext
                            && let Some((id, config)) = select_in_root(
                                document,
                                &plugins.document,
                                ext,
                                Some(&root),
                                Some(&root),
                            )?
                        {
                            let extensions: std::collections::HashSet<String> =
                                config.extension_to_language.keys().cloned().collect();
                            self.server(
                                Launch {
                                    id,
                                    command: config.command,
                                    args: config.args,
                                    env: config.env,
                                    initialization_options: config.initialization_options,
                                    root: root.clone(),
                                },
                                extensions,
                            )?
                        } else {
                            return Err(LspError::unavailable(
                                "No running language server yet; pass a representative file path to start the right server for workspaceSymbol.",
                            ));
                        }
                    }
                }
            };
            let answer = server.workspace_symbols(query_text, deadline, stop).await?;
            return Ok(render(answer, &root, server.health()));
        }
        let req_path = request
            .path
            .as_deref()
            .ok_or_else(|| LspError::invalid("path must be a non-empty string."))?;
        let file = tokio::fs::canonicalize(root.join(req_path))
            .await
            .map_err(|_| LspError::invalid(format!("{req_path} does not exist.")))?;
        if !file.starts_with(&root) {
            return Err(LspError::invalid(format!(
                "{req_path} is outside the Session workspace {}.",
                root.display()
            )));
        }
        let extension = file
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        let project_root = detect_project_root(&file, &root, &extension);
        let Some((id, config)) = select_in_root(
            document,
            &plugins.document,
            &extension,
            Some(&project_root),
            Some(&root),
        )?
        else {
            return Err(LspError::unavailable(if extension.is_empty() {
                format!("No language server is configured or detected for {req_path}.")
            } else {
                format!("No language server is configured or detected for {extension} files.")
            }));
        };
        let text = read_text(&file, req_path).await?;
        let position = if request.operation.needs_position() {
            position(&text, request.line, request.character)?
        } else {
            (0, 0)
        };
        let extensions: std::collections::HashSet<String> =
            config.extension_to_language.keys().cloned().collect();
        let server = self.server(
            Launch {
                id,
                command: config.command,
                args: config.args,
                env: config.env,
                initialization_options: config.initialization_options,
                root: project_root,
            },
            extensions,
        )?;
        let uri = Url::from_file_path(&file).expect("a canonical path is absolute");
        let query = Query {
            operation: request.operation,
            uri: uri.as_str(),
            language: &config.extension_to_language[&extension],
            text: &text,
            position,
        };
        let answer = server.query_or_diagnostics(&query, deadline, stop).await?;
        Ok(render(answer, &root, server.health()))
    }

    fn server(
        &self,
        launch: Launch,
        extensions: std::collections::HashSet<String>,
    ) -> Result<Arc<Server>, LspError> {
        let slot_key = (launch.id.clone(), launch.root.clone());
        let mut servers = self
            .servers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(slot) = servers.get_mut(&slot_key)
            && slot.server.launch == launch
            && !slot.server.failed()
        {
            slot.last_used = Instant::now();
            slot.extensions = extensions;
            return Ok(slot.server.clone());
        }
        if let Some(stale) = servers.remove(&slot_key) {
            self.inflight
                .spawn(async move { stale.server.retire().await });
        }
        let server = Server::start(launch)?;
        servers.insert(
            slot_key.clone(),
            ServerSlot {
                server: server.clone(),
                last_used: Instant::now(),
                extensions,
            },
        );
        let watched = server.clone();
        let servers = self.servers.clone();
        let closing = self.closing.clone();
        self.inflight.spawn(async move {
            loop {
                let wait = {
                    let servers = servers.lock().unwrap_or_else(|error| error.into_inner());
                    let Some(slot) = servers.get(&slot_key) else {
                        return;
                    };
                    if !Arc::ptr_eq(&slot.server, &watched) {
                        return;
                    }
                    IDLE_CLOSE.saturating_sub(slot.last_used.elapsed())
                };
                if !wait.is_zero() {
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = closing.cancelled() => return,
                    }
                }
                let stale = {
                    let mut servers = servers.lock().unwrap_or_else(|error| error.into_inner());
                    match servers.get(&slot_key) {
                        Some(slot)
                            if Arc::ptr_eq(&slot.server, &watched)
                                && slot.last_used.elapsed() >= IDLE_CLOSE =>
                        {
                            servers.remove(&slot_key).map(|slot| slot.server)
                        }
                        _ => None,
                    }
                };
                if let Some(stale) = stale {
                    stale.retire().await;
                    return;
                }
            }
        });
        Ok(server)
    }

    async fn warm_post_edit_errors(
        self: &Arc<Self>,
        path: &Path,
        stop: &CancellationToken,
    ) -> Option<String> {
        const POST_EDIT_TIMEOUT: Duration = Duration::from_millis(2_500);
        const MAX_POST_EDIT_ERRORS: usize = 10;
        let extension = path
            .extension()
            .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))?;
        let root = tokio::fs::canonicalize(&self.cwd).await.ok()?;
        let file = tokio::fs::canonicalize(path).await.ok()?;
        if !file.starts_with(&root) {
            return None;
        }
        let text = read_text(&file, &file.to_string_lossy()).await.ok()?;
        let project_root = detect_project_root(&file, &root, &extension);

        let has_matching_warm = self
            .servers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .any(|((_, slot_root), slot)| {
                !slot.server.failed()
                    && slot_root == &project_root
                    && slot.extensions.contains(&extension)
            });

        if !has_matching_warm {
            let warmup_key = (extension.clone(), project_root.clone());
            let recently_unavailable = self
                .unavailable_warmup
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&warmup_key)
                .is_some_and(|at| at.elapsed() < WARMUP_NEGATIVE_TTL);
            if !recently_unavailable {
                // Silently warm up a matching installed LSP server in the background
                // and immediately `didOpen` the edited file so tsserver/rust-analyzer
                // begin project indexing before the next edit.
                let state = Arc::clone(self);
                let ext_bg = extension.clone();
                let root_bg = project_root.clone();
                let workspace_bg = root.clone();
                let file_bg = file.clone();
                let text_bg = text.clone();
                self.inflight.spawn(async move {
                    let bg_stop = state.closing.child_token();
                    state
                        .warmup_for_extension(
                            &ext_bg,
                            &root_bg,
                            &workspace_bg,
                            &file_bg,
                            &text_bg,
                            &bg_stop,
                        )
                        .await;
                });
            }
            return quick_syntax_check(&file, &extension, &text).await;
        }

        let snapshot = match self
            .settings
            .read_declared("lsp", SettingsScope::User, stop)
            .await
        {
            Ok(snapshot) => snapshot,
            Err(_) => return quick_syntax_check(&file, &extension, &text).await,
        };
        let plugins = match self
            .settings
            .read::<LspPlugins>(SettingsScope::User, stop)
            .await
        {
            Ok(plugins) => plugins,
            Err(_) => return quick_syntax_check(&file, &extension, &text).await,
        };
        let Ok(document) = serde_json::from_value::<LspDocument>(snapshot.document) else {
            return quick_syntax_check(&file, &extension, &text).await;
        };
        let (id, config) = match select_in_root(
            document,
            &plugins.document,
            &extension,
            Some(&project_root),
            Some(&root),
        )
        .ok()
        .flatten()
        {
                Some(found) => found,
                None => return quick_syntax_check(&file, &extension, &text).await,
            };
        let server = {
            let mut servers = self
                .servers
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match servers.get_mut(&(id, project_root)) {
                Some(slot) if !slot.server.failed() => {
                    slot.last_used = Instant::now();
                    Some(slot.server.clone())
                }
                _ => None,
            }
        };
        let Some(server) = server else {
            return quick_syntax_check(&file, &extension, &text).await;
        };
        if !server.is_ready() {
            return quick_syntax_check(&file, &extension, &text).await;
        }
        let Ok(uri) = Url::from_file_path(&file) else {
            return quick_syntax_check(&file, &extension, &text).await;
        };
        let Some(language) = config.extension_to_language.get(&extension) else {
            return quick_syntax_check(&file, &extension, &text).await;
        };
        let query = Query {
            operation: Operation::Diagnostics,
            uri: uri.as_str(),
            language,
            text: &text,
            position: (0, 0),
        };
        let deadline = Instant::now() + POST_EDIT_TIMEOUT;
        let diagnostics = match server
            .diagnostics_best_effort(&query, deadline, stop)
            .await
        {
            Ok(Answer::Diagnostics(diagnostics)) => diagnostics,
            Ok(Answer::DiagnosticsPending) => {
                if let Some(syntax) = quick_syntax_check(&file, &extension, &text).await {
                    return Some(syntax);
                }
                return Some(
                    "\n\n[LSP diagnostics are still updating in the background; run lsp diagnostics or a build check to confirm.]"
                        .to_owned(),
                );
            }
            _ => return quick_syntax_check(&file, &extension, &text).await,
        };
        let mut errors: Vec<&Diagnostic> = diagnostics
            .iter()
            .filter(|item| item.severity == "error")
            .collect();
        if errors.is_empty() {
            return None;
        }
        errors.sort_by_key(|item| (item.line, item.character));
        let mut lines: Vec<String> = errors
            .iter()
            .take(MAX_POST_EDIT_ERRORS)
            .map(|item| format_diagnostic_line(item, &root))
            .collect();
        let omitted = errors.len().saturating_sub(MAX_POST_EDIT_ERRORS);
        if omitted > 0 {
            lines.push(format!("… {omitted} more errors omitted."));
        }
        Some(format!("\n\nLSP errors after edit:\n{}", lines.join("\n")))
    }

    async fn warmup_for_extension(
        &self,
        extension: &str,
        root: &Path,
        workspace_root: &Path,
        file: &Path,
        text: &str,
        stop: &CancellationToken,
    ) {
        let Ok(snapshot) = self
            .settings
            .read_declared("lsp", SettingsScope::User, stop)
            .await
        else {
            return;
        };
        let Ok(plugins) = self
            .settings
            .read::<LspPlugins>(SettingsScope::User, stop)
            .await
        else {
            return;
        };
        let Ok(document) = serde_json::from_value::<LspDocument>(snapshot.document) else {
            return;
        };
        let warmup_key = (extension.to_owned(), root.to_path_buf());
        let Ok(Some((id, config))) = select_in_root(
            document,
            &plugins.document,
            extension,
            Some(root),
            Some(workspace_root),
        ) else {
            self.unavailable_warmup
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(warmup_key, Instant::now());
            return;
        };
        let slot_key = (id.clone(), root.to_path_buf());
        {
            let servers = self
                .servers
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if servers
                .get(&slot_key)
                .is_some_and(|slot| !slot.server.failed())
            {
                return;
            }
        }
        let language = config.extension_to_language.get(extension).cloned();
        let launch = Launch {
            id,
            command: config.command,
            args: config.args,
            env: config.env,
            root: root.to_path_buf(),
            initialization_options: config.initialization_options,
        };
        let extensions = config.extension_to_language.into_keys().collect();
        match self.server(launch, extensions) {
            Ok(server) => {
                if let Some(language) = language
                    && let Ok(uri) = Url::from_file_path(file)
                {
                    let deadline = Instant::now() + Duration::from_secs(12);
                    server
                        .warm_open(uri.as_str(), &language, text, deadline, stop)
                        .await;
                }
                if server.failed() {
                    self.unavailable_warmup
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(warmup_key, Instant::now());
                }
            }
            Err(_) => {
                self.unavailable_warmup
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(warmup_key, Instant::now());
            }
        }
    }

    async fn close(&self) {
        self.closing.cancel();
        self.inflight.close();
        self.inflight.wait().await;
        let servers: Vec<_> = self
            .servers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .drain()
            .map(|(_, slot)| slot.server)
            .collect();
        futures_util::future::join_all(servers.iter().map(|server| server.shutdown())).await;
    }
}

struct PostEditLspHook(Arc<SessionState>);

impl PostEditDiagnostics for PostEditLspHook {
    fn check<'a>(
        &'a self,
        path: &'a Path,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move { self.0.warm_post_edit_errors(path, &cancel).await })
    }
}

/// Finds the nearest project manifest root strictly inside `workspace_root` so
/// monorepo subprojects (e.g. `web/tsconfig.json`, `backend/Cargo.toml`) boot
/// their language server with the right root instead of the top workspace folder.
fn detect_project_root(file: &Path, workspace_root: &Path, extension: &str) -> PathBuf {
    let mut dir = file.parent();
    let mut best_cargo: Option<PathBuf> = None;
    let mut best_workspace_cargo: Option<PathBuf> = None;
    let mut best_other: Option<PathBuf> = None;
    while let Some(current) = dir {
        if !current.starts_with(workspace_root) {
            break;
        }
        match extension {
            ".rs" => {
                let manifest = current.join("Cargo.toml");
                if manifest.is_file() {
                    if best_cargo.is_none() {
                        best_cargo = Some(current.to_path_buf());
                    }
                    if std::fs::read_to_string(&manifest)
                        .is_ok_and(|content| content.contains("[workspace]"))
                    {
                        best_workspace_cargo = Some(current.to_path_buf());
                    }
                }
            }
            ".go" => {
                if current.join("go.work").is_file() {
                    return current.to_path_buf();
                }
                if best_other.is_none() && current.join("go.mod").is_file() {
                    best_other = Some(current.to_path_buf());
                }
            }
            ".ts" | ".tsx" | ".mts" | ".cts" | ".js" | ".jsx" | ".mjs" | ".cjs" | ".vue" => {
                if best_other.is_none()
                    && (current.join("tsconfig.json").is_file()
                        || current.join("jsconfig.json").is_file()
                        || current.join("package.json").is_file())
                {
                    best_other = Some(current.to_path_buf());
                }
            }
            ".py" | ".pyi" => {
                if best_other.is_none()
                    && (current.join("pyproject.toml").is_file()
                        || current.join("pyrightconfig.json").is_file()
                        || current.join("setup.py").is_file())
                {
                    best_other = Some(current.to_path_buf());
                }
            }
            ".c" | ".cc" | ".cpp" | ".cxx" | ".h" | ".hpp" => {
                if best_other.is_none()
                    && (current.join("compile_commands.json").is_file()
                        || current.join("CMakeLists.txt").is_file())
                {
                    best_other = Some(current.to_path_buf());
                }
            }
            _ => {}
        }
        if current == workspace_root {
            break;
        }
        dir = current.parent();
    }
    best_workspace_cargo
        .or(best_cargo)
        .or(best_other)
        .unwrap_or_else(|| workspace_root.to_path_buf())
}

fn detect_workspace_extension(root: &Path) -> Option<&'static str> {
    if root.join("Cargo.toml").is_file() {
        Some(".rs")
    } else if root.join("tsconfig.json").is_file() || root.join("package.json").is_file() {
        Some(".ts")
    } else if root.join("go.mod").is_file() || root.join("go.work").is_file() {
        Some(".go")
    } else if root.join("pyproject.toml").is_file() || root.join("setup.py").is_file() {
        Some(".py")
    } else {
        None
    }
}

fn is_jsonc_file(file: &Path, extension: &str) -> bool {
    if extension == ".jsonc" {
        return true;
    }
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || matches!(
            name.as_str(),
            "biome.json"
                | ".eslintrc.json"
                | "devcontainer.json"
                | "settings.json"
                | "keybindings.json"
                | "launch.json"
                | "tasks.json"
                | "extensions.json"
        )
    {
        return true;
    }
    file.ancestors().any(|ancestor| {
        ancestor
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(".vscode"))
    })
}

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas
/// before `}` / `]` outside string literals so valid JSONC configs (like
/// `tsconfig.json`) never trigger false syntax errors.
fn strip_jsonc_comments_and_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            let next_char = input[i..].chars().next().unwrap();
            no_comments.push(next_char);
            if ch == b'\\' && i + 1 < bytes.len() {
                i += next_char.len_utf8();
                let escaped = input[i..].chars().next().unwrap();
                no_comments.push(escaped);
                i += escaped.len_utf8();
                continue;
            }
            if ch == b'"' {
                in_string = false;
            }
            i += next_char.len_utf8();
            continue;
        }
        if ch == b'"' {
            in_string = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            continue;
        }
        let next_char = input[i..].chars().next().unwrap();
        no_comments.push(next_char);
        i += next_char.len_utf8();
    }

    // Second pass: drop trailing commas immediately preceding `}` or `]`.
    let nb = no_comments.as_bytes();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    let mut in_str = false;
    while j < nb.len() {
        let ch = nb[j];
        if in_str {
            let next_char = no_comments[j..].chars().next().unwrap();
            out.push(next_char);
            if ch == b'\\' && j + 1 < nb.len() {
                j += next_char.len_utf8();
                let escaped = no_comments[j..].chars().next().unwrap();
                out.push(escaped);
                j += escaped.len_utf8();
                continue;
            }
            if ch == b'"' {
                in_str = false;
            }
            j += next_char.len_utf8();
            continue;
        }
        if ch == b'"' {
            in_str = true;
            out.push('"');
            j += 1;
            continue;
        }
        if ch == b',' {
            let mut k = j + 1;
            while k < nb.len() && nb[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < nb.len() && (nb[k] == b'}' || nb[k] == b']') {
                j += 1;
                continue;
            }
        }
        let next_char = no_comments[j..].chars().next().unwrap();
        out.push(next_char);
        j += next_char.len_utf8();
    }
    out
}

/// Fast, read-only, zero-LSP syntax verification fallback after `edit`/`write`
/// so malformed JSON, JS, Python, Shell, TOML, Go, YAML, Ruby, or PHP edits
/// are caught immediately even before any language server warms up.
async fn quick_syntax_check(file: &Path, extension: &str, text: &str) -> Option<String> {
    const SYNTAX_CHECK_TIMEOUT: Duration = Duration::from_millis(1_200);
    match extension {
        ".json" | ".jsonc" => {
            let normalized = if is_jsonc_file(file, extension) {
                std::borrow::Cow::Owned(strip_jsonc_comments_and_trailing_commas(text))
            } else {
                std::borrow::Cow::Borrowed(text)
            };
            match serde_json::from_str::<serde_json::Value>(&normalized) {
                Ok(_) => None,
                Err(error) => Some(format!(
                    "\n\nSyntax check error after edit:\nL{}:{} [json] {}",
                    error.line(),
                    error.column(),
                    error
                )),
            }
        }
        ".py" => {
            run_quick_checker(
                "python3",
                &[
                    "-I",
                    "-c",
                    "import ast,sys; ast.parse(open(sys.argv[1], encoding='utf-8').read(), filename=sys.argv[1])",
                ],
                file,
                "python",
                SYNTAX_CHECK_TIMEOUT,
            )
            .await
        }
        ".js" | ".mjs" | ".cjs" => {
            run_quick_checker("node", &["--check", "--"], file, "javascript", SYNTAX_CHECK_TIMEOUT).await
        }
        ".sh" | ".bash" => {
            run_quick_checker("bash", &["-n", "--"], file, "shell", SYNTAX_CHECK_TIMEOUT).await
        }
        ".zsh" => run_quick_checker("zsh", &["-n", "--"], file, "shell", SYNTAX_CHECK_TIMEOUT).await,
        ".toml" => {
            run_quick_checker(
                "python3",
                &[
                    "-I",
                    "-c",
                    "import sys\ntry:\n import tomllib\nexcept ImportError:\n sys.exit(0)\ntomllib.load(open(sys.argv[1],'rb'))",
                ],
                file,
                "toml",
                SYNTAX_CHECK_TIMEOUT,
            )
            .await
        }
        ".yaml" | ".yml" => {
            run_quick_checker(
                "python3",
                &[
                    "-I",
                    "-c",
                    "import sys\ntry:\n import yaml\nexcept ImportError:\n sys.exit(0)\nwith open(sys.argv[1], encoding='utf-8') as f:\n list(yaml.safe_load_all(f))",
                ],
                file,
                "yaml",
                SYNTAX_CHECK_TIMEOUT,
            )
            .await
        }
        ".go" => run_quick_checker("gofmt", &["-e", "--"], file, "go", SYNTAX_CHECK_TIMEOUT).await,
        ".rb" => run_quick_checker("ruby", &["-c", "--"], file, "ruby", SYNTAX_CHECK_TIMEOUT).await,
        ".php" => run_quick_checker("php", &["-l", "-f"], file, "php", SYNTAX_CHECK_TIMEOUT).await,
        _ => None,
    }
}

async fn read_bounded_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = limit.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                }
                // Keep draining stdout/stderr until EOF so the child never blocks on a full pipe.
            }
        }
    }
    buf
}

async fn run_quick_checker(
    program: &str,
    args: &[&str],
    file: &Path,
    label: &str,
    timeout: Duration,
) -> Option<String> {
    const MAX_CHECKER_OUTPUT_BYTES: usize = 64 * 1024;
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .arg(file)
        .current_dir(std::env::temp_dir())
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONSTARTUP")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (status, stdout_bytes, stderr_bytes) = tokio::time::timeout(timeout, async {
        let stdout_fut = async {
            match stdout_pipe {
                Some(pipe) => read_bounded_stream(pipe, MAX_CHECKER_OUTPUT_BYTES).await,
                None => Vec::new(),
            }
        };
        let stderr_fut = async {
            match stderr_pipe {
                Some(pipe) => read_bounded_stream(pipe, MAX_CHECKER_OUTPUT_BYTES).await,
                None => Vec::new(),
            }
        };
        let (status, stdout_bytes, stderr_bytes) =
            tokio::join!(child.wait(), stdout_fut, stderr_fut);
        (status.ok(), stdout_bytes, stderr_bytes)
    })
    .await
    .ok()?;
    let status = status?;
    if status.success() {
        return None;
    }
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    let mut lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(6)
        .collect();
    let stdout;
    if lines.is_empty() {
        stdout = String::from_utf8_lossy(&stdout_bytes);
        lines = stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(6)
            .collect();
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "\n\nSyntax check error after edit ({label}):\n{}",
        lines.join("\n")
    ))
}

async fn read_text(file: &Path, shown: &str) -> Result<String, LspError> {
    let unreadable = || LspError::invalid(format!("{shown} cannot be read."));
    let metadata = tokio::fs::metadata(file).await.map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(LspError::invalid(format!("{shown} is not a file.")));
    }
    if metadata.len() > MAX_DOCUMENT_BYTES {
        return Err(LspError::invalid(format!(
            "{shown} is larger than {} MiB.",
            MAX_DOCUMENT_BYTES / 1024 / 1024
        )));
    }
    let bytes = tokio::fs::read(file).await.map_err(|_| unreadable())?;
    String::from_utf8(bytes).map_err(|_| LspError::invalid(format!("{shown} is not UTF-8 text.")))
}

fn render(answer: Answer, root: &Path, health: Option<String>) -> String {
    let (text, empty) = match answer {
        Answer::Hover(Some(text)) => (text, false),
        Answer::Hover(None) => ("No hover information.".to_owned(), true),
        Answer::Locations(locations) if locations.is_empty() => ("No results.".to_owned(), true),
        Answer::Locations(locations) => (listing(&locations, root), false),
        Answer::DocumentSymbols(symbols) if symbols.is_empty() => ("No symbols.".to_owned(), true),
        Answer::DocumentSymbols(symbols) => (symbol_listing(&symbols), false),
        Answer::Diagnostics(diagnostics) if diagnostics.is_empty() => {
            ("No diagnostics.".to_owned(), true)
        }
        Answer::Diagnostics(diagnostics) => (diagnostic_listing(&diagnostics, root), false),
        Answer::DiagnosticsPending => (
            "Diagnostics pending — language server is still analyzing the updated file; retry shortly."
                .to_owned(),
            true,
        ),
        Answer::WorkspaceSymbols(symbols) if symbols.is_empty() => {
            ("No matching workspace symbols.".to_owned(), true)
        }
        Answer::WorkspaceSymbols(symbols) => (workspace_symbol_listing(&symbols, root), false),
        Answer::CallHierarchy(edges) if edges.is_empty() => ("No call hierarchy results.".to_owned(), true),
        Answer::CallHierarchy(edges) => (call_hierarchy_listing(&edges, root), false),
    };
    let text = match health {
        Some(health) if empty => format!("{text}\n{health}"),
        _ => text,
    };
    if text.chars().count() <= MAX_RESULT_CHARS {
        return text;
    }
    let notice = format!("\n… truncated (limit {MAX_RESULT_CHARS} characters).");
    let mut kept: String = text
        .chars()
        .take(MAX_RESULT_CHARS - notice.chars().count())
        .collect();
    kept.push_str(&notice);
    kept
}

fn symbol_listing(symbols: &[Symbol]) -> String {
    let mut lines = Vec::new();
    let mut omitted = 0usize;
    collect_symbols(symbols, 0, &mut lines, &mut omitted);
    if omitted > 0 {
        lines.push(format!(
            "… {omitted} more symbols omitted (limit {MAX_SYMBOLS})."
        ));
    }
    lines.join("\n")
}

fn collect_symbols(symbols: &[Symbol], depth: usize, lines: &mut Vec<String>, omitted: &mut usize) {
    for symbol in symbols {
        if lines.len() >= MAX_SYMBOLS {
            *omitted += count_symbols(symbol);
            continue;
        }
        lines.push(format!(
            "{}{} {} (L{}:{}, L{}-{})",
            "  ".repeat(depth),
            symbol_kind(symbol.kind),
            symbol.name,
            symbol.selection_line.saturating_add(1),
            symbol.selection_character.saturating_add(1),
            symbol.start_line.saturating_add(1),
            symbol.end_line.saturating_add(1)
        ));
        collect_symbols(&symbol.children, depth + 1, lines, omitted);
    }
}

fn count_symbols(symbol: &Symbol) -> usize {
    1 + symbol.children.iter().map(count_symbols).sum::<usize>()
}

fn symbol_kind(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "fn",
        13 => "var",
        14 => "const",
        15 => "string",
        16 => "number",
        17 => "bool",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "variant",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type_param",
        _ => "symbol",
    }
}

fn call_hierarchy_listing(edges: &[CallHierarchyEdge], root: &Path) -> String {
    let mut lines: Vec<String> = edges
        .iter()
        .take(MAX_LOCATIONS)
        .map(|edge| {
            let path = shown(&edge.uri, root);
            let detail = edge
                .detail
                .as_deref()
                .map(|d| format!(" [{d}]"))
                .unwrap_or_default();
            let sites = if edge.call_sites.is_empty() {
                String::new()
            } else {
                let formatted: Vec<String> = edge
                    .call_sites
                    .iter()
                    .map(|(line, ch)| format!("L{}:{}", line.saturating_add(1), ch.saturating_add(1)))
                    .collect();
                format!(" (calls at {})", formatted.join(", "))
            };
            format!(
                "{} {}{} — {}:{}:{}{}",
                symbol_kind(edge.kind),
                edge.name,
                detail,
                path,
                edge.line.saturating_add(1),
                edge.character.saturating_add(1),
                sites
            )
        })
        .collect();
    let omitted = edges.len().saturating_sub(MAX_LOCATIONS);
    if omitted > 0 {
        lines.push(format!(
            "… {omitted} more call hierarchy items omitted (limit {MAX_LOCATIONS})."
        ));
    }
    lines.join("\n")
}

fn workspace_symbol_listing(symbols: &[WorkspaceSymbol], root: &Path) -> String {
    let mut lines: Vec<String> = symbols
        .iter()
        .take(MAX_SYMBOLS)
        .map(|symbol| {
            let path = Url::parse(&symbol.uri)
                .ok()
                .and_then(|url| url.to_file_path().ok())
                .map(|path| {
                    strip_root_prefix(&path, root)
                        .unwrap_or_else(|| strip_verbatim_prefix(&path))
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .unwrap_or_else(|| symbol.uri.clone());
            let container = symbol
                .container_name
                .as_deref()
                .map(|c| format!(" [{c}]"))
                .unwrap_or_default();
            format!(
                "{} {}{} — {}:L{}",
                symbol_kind(symbol.kind),
                symbol.name,
                container,
                path,
                symbol.line.saturating_add(1)
            )
        })
        .collect();
    let omitted = symbols.len().saturating_sub(MAX_SYMBOLS);
    if omitted > 0 {
        lines.push(format!(
            "… {omitted} more symbols omitted (limit {MAX_SYMBOLS})."
        ));
    }
    lines.join("\n")
}

fn diagnostic_severity_rank(severity: &str) -> u8 {
    match severity {
        "error" => 0,
        "warning" => 1,
        "info" | "information" => 2,
        "hint" => 3,
        _ => 4,
    }
}

fn format_diagnostic_message(raw: &str) -> String {
    let joined = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join("; ");
    if joined.chars().count() <= 400 {
        joined
    } else {
        let mut clipped: String = joined.chars().take(397).collect();
        clipped.push_str("...");
        clipped
    }
}

fn format_diagnostic_line(diagnostic: &Diagnostic, root: &Path) -> String {
    let message = format_diagnostic_message(&diagnostic.message);
    let tag = match (&diagnostic.source, &diagnostic.code) {
        (Some(src), Some(code)) => format!("{} {src}/{code}", diagnostic.severity),
        (None, Some(code)) => format!("{} {code}", diagnostic.severity),
        (Some(src), None) => format!("{} {src}", diagnostic.severity),
        (None, None) => diagnostic.severity.to_owned(),
    };
    let mut line = format!(
        "L{}:{} [{tag}] {message}",
        diagnostic.line.saturating_add(1),
        diagnostic.character.saturating_add(1)
    );
    if !diagnostic.related.is_empty() {
        let notes: Vec<String> = diagnostic
            .related
            .iter()
            .take(2)
            .map(|(uri, rel_line, rel_msg)| {
                let rel_path = shown(uri, root);
                let brief: String = rel_msg
                    .lines()
                    .next()
                    .unwrap_or(rel_msg)
                    .trim()
                    .chars()
                    .take(100)
                    .collect();
                format!("{rel_path}:L{} {brief}", rel_line.saturating_add(1))
            })
            .collect();
        line.push_str(&format!(" (related: {})", notes.join("; ")));
    }
    line
}

fn diagnostic_listing(diagnostics: &[Diagnostic], root: &Path) -> String {
    let mut ordered: Vec<&Diagnostic> = diagnostics.iter().collect();
    ordered.sort_by_key(|d| (diagnostic_severity_rank(&d.severity), d.line, d.character));
    let mut lines: Vec<String> = ordered
        .into_iter()
        .take(MAX_DIAGNOSTICS)
        .map(|diagnostic| format_diagnostic_line(diagnostic, root))
        .collect();
    let omitted = diagnostics.len().saturating_sub(MAX_DIAGNOSTICS);
    if omitted > 0 {
        lines.push(format!(
            "… {omitted} more diagnostics omitted (limit {MAX_DIAGNOSTICS})."
        ));
    }
    lines.join("\n")
}

/// `path:line:character` per location, 1-based, grouped by file in the
/// order the server gave them, with trimmed source line previews for the first
/// 30 workspace locations so the model does not need follow-up `read` calls.
fn listing(locations: &[Location], root: &Path) -> String {
    const MAX_PREVIEW_LOCATIONS: usize = 30;
    const MAX_PREVIEW_CHARS: usize = 120;
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut file_cache: HashMap<PathBuf, Option<Vec<String>>> = HashMap::new();
    let mut files: Vec<(String, Vec<String>)> = Vec::new();
    for (idx, location) in locations.iter().take(MAX_LOCATIONS).enumerate() {
        let path = shown(&location.uri, root);
        let preview = if idx < MAX_PREVIEW_LOCATIONS {
            Url::parse(&location.uri)
                .ok()
                .and_then(|u| u.to_file_path().ok())
                .and_then(|p| std::fs::canonicalize(p).ok())
                .filter(|canon| strip_root_prefix(canon, &canon_root).is_some())
                .and_then(|file_path| {
                    let lines_opt = file_cache.entry(file_path.clone()).or_insert_with(|| {
                        let meta = std::fs::metadata(&file_path).ok()?;
                        if meta.len() > 2 * 1024 * 1024 {
                            return None;
                        }
                        let text = std::fs::read_to_string(&file_path).ok()?;
                        Some(text.lines().map(str::to_owned).collect())
                    });
                    let line_text = usize::try_from(location.line)
                        .ok()
                        .and_then(|line| lines_opt.as_ref()?.get(line))?;
                    let trimmed = line_text.trim();
                    if trimmed.is_empty() {
                        return None;
                    }
                    let clipped: String = trimmed.chars().take(MAX_PREVIEW_CHARS).collect();
                    Some(clipped)
                })
        } else {
            None
        };
        let entry = match preview {
            Some(code) => format!(
                "{path}:{}:{}  {code}",
                location.line.saturating_add(1),
                location.character.saturating_add(1)
            ),
            None => format!(
                "{path}:{}:{}",
                location.line.saturating_add(1),
                location.character.saturating_add(1)
            ),
        };
        match files.iter_mut().find(|(file, _)| *file == path) {
            Some((_, entries)) => entries.push(entry),
            None => files.push((path, vec![entry])),
        }
    }
    let mut lines: Vec<String> = files.into_iter().flat_map(|(_, entries)| entries).collect();
    let omitted = locations.len().saturating_sub(MAX_LOCATIONS);
    if omitted > 0 {
        lines.push(format!(
            "… {omitted} more locations omitted (limit {MAX_LOCATIONS})."
        ));
    }
    lines.join("\n")
}

/// Strips the Windows extended-length verbatim prefix (`\\?\` or `\\?\UNC\`)
/// so paths from `fs::canonicalize` compare cleanly against `Url::to_file_path`.
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Strips `root` from `path` even when `root` came from Windows `canonicalize`
/// (`\\?\C:\...`) and `path` came from an LSP URI (`C:\...` or `c:\...`).
fn strip_root_prefix(path: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    let clean_path = strip_verbatim_prefix(path);
    let clean_root = strip_verbatim_prefix(root);
    if let Ok(rel) = clean_path.strip_prefix(&clean_root) {
        return Some(rel.to_path_buf());
    }
    #[cfg(windows)]
    {
        use std::path::Component;
        let path_comps: Vec<Component<'_>> = clean_path.components().collect();
        let root_comps: Vec<Component<'_>> = clean_root.components().collect();
        if path_comps.len() >= root_comps.len()
            && path_comps
                .iter()
                .zip(root_comps.iter())
                .all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
        {
            let mut rel = PathBuf::new();
            for comp in &path_comps[root_comps.len()..] {
                rel.push(comp.as_os_str());
            }
            return Some(rel);
        }
    }
    None
}

/// A `file:` URI as a workspace-relative or absolute path; any other URI
/// as it is.
fn shown(uri: &str, root: &Path) -> String {
    let Some(path) = Url::parse(uri).ok().and_then(|url| url.to_file_path().ok()) else {
        return uri.to_owned();
    };
    match strip_root_prefix(&path, root) {
        Some(relative) => relative.display().to_string(),
        None => strip_verbatim_prefix(&path).display().to_string(),
    }
}

fn error_result(error: &LspError) -> ToolResult {
    let mut structured = Map::new();
    structured.insert("code".into(), Value::String(error.code.into()));
    ToolResult {
        content: ToolContent::Text(format!("lsp failed: {}: {}", error.code, error.message)),
        structured_content: Some(structured),
        is_error: Some(true),
        blob_refs: None,
        context_messages: None,
        background_task: None,
        effects: None,
    }
}

fn input_schema() -> Value {
    json!({
        "type": "object",
        "required": ["operation"],
        "additionalProperties": false,
        "properties": {
            "operation": {
                "type": "string",
                "enum": [
                    "goToDefinition",
                    "findReferences",
                    "goToImplementation",
                    "hover",
                    "documentSymbol",
                    "diagnostics",
                    "workspaceSymbol",
                    "incomingCalls",
                    "outgoingCalls"
                ]
            },
            "path": {
                "type": "string",
                "minLength": 1,
                "description": "File path; required for all operations except workspaceSymbol (optional hint to pick a server)."
            },
            "query": {
                "type": "string",
                "minLength": 1,
                "description": "Symbol search query; required for workspaceSymbol."
            },
            "line": {
                "type": "integer",
                "minimum": 1,
                "description": "1-based line; required for position operations."
            },
            "character": {
                "type": "integer",
                "minimum": 1,
                "description": "1-based UTF-16 character; required for position operations."
            }
        }
    })
}
