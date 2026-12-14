# Environments

Status: Draft. Delivery status is tracked in the issue, not here.

Scope: process (the `environment.*` methods and their store) and Session (the copy a Session keeps).
Rules: [design rules](../architecture/rust-agent/principles.md), [ADR 002](../adr/002-plugin-scope.md).

An environment is where the Web workspace starts Sessions: a folder, the name it goes by, more
folders that are its Sessions' workspace too, and variables its Sessions' processes get. The
App Server keeps environments in a Settings source of its own; `session.create` takes a copy of
the folders and variables, so a Session keeps what it started with.

## 1. Scope and non-goals

This part owns:

- the Settings source `environments` and the `environment.*` management methods that read and
  change it;
- the `session.create` parameters `env` and `additionalDirectories`, their checks, and the
  `SessionConfig` fields `env` and `additionalDirectories` they set.

Not in scope:

- Remote machines. The desktop shell reaches SSH hosts by running a separate App Server there
  ([desktop shell](../../desktop/README.md#ssh-主机)); an environment is always local to the
  App Server that keeps it.
- Secrets. Values are stored as given in a file only the user can read; a credential belongs in
  the user's own secret store.
- Sessions that do not start from an environment: scheduled runs, workflows and ACP clients
  send only `cwd`, and their Sessions get no variables or additional folders.
- Changing a Session after creation. Editing an environment changes the Sessions started
  after the edit.
- What reads the workspace outside a Session's processes and prompt: the file pane, mention
  search, MCP servers and terminals keep to `cwd` and the App Server's own environment.

## 2. Own contract

### 2.1 Store

Environments are the user-scope document of the Settings source `environments` (user file
`environments.json`): `{environments: [{folder, name, additionalDirectories, env}]}`. `folder`
is canonical and identifies the environment; there is one environment per folder. A missing
document means no environments. The source is not declared, so clients reach it through the
methods below and not through `settings.*`. A change reads the document and updates it at the
revision it read, again after a write that raced it ([Settings contract](appserver/settings-service.md)).
A document that fails validation (a relative folder, a repeated folder, a name or variable
§2.3 refuses) fails every method with `environment_store_invalid` and is left as it is.

### 2.2 Methods

| Method | Request | Reply |
| --- | --- | --- |
| `environment.list` | `{}` | `{environments}`, ordered by name, ignoring case |
| `environment.save` | `{folder, name, additionalDirectories?, env?}` | the environment as stored |
| `environment.delete` | `{folder}` | `{}`; a folder without an environment is not an error |
| `environment.inspect` | `{paths}`, at most 32 | `{folders: [{path, directory, instructions}]}` |
| `environment.instructions.create` | `{folder}` | `{path}` |

`save` canonicalizes `folder`, which must be an accessible absolute directory, trims `name` to 1–80
characters without control characters, checks folders and variables as §2.3 does, and replaces the
environment of the same folder.

`inspect` says whether each path is an absolute directory and, for one that is, the instruction
file a Session there reads as project instructions: the nearest `AGENTS.md` at or above it and
below the user's home, or without one the nearest Claude Code `CLAUDE.md`, `.claude/CLAUDE.md`
or `CLAUDE.local.md` in that range.

`instructions.create` creates an empty `AGENTS.md` in the folder and returns its path; an existing
file is returned as it is.

Errors: a request that breaks a rule is invalid params; a failed read or write is
`environment_failed`.

### 2.3 Session creation

`session.create` takes `env?: {name: value}` and `additionalDirectories?: [path]`. The Web
workspace sends an environment's copy; any client may send its own.

- Variables: at most 100. A name is a letter or `_` followed by letters, digits or `_`, at most
  128 bytes. A name Lacus sets for every process cannot be set, compared without case: `TERM`,
  `NO_COLOR`, `FORCE_COLOR`, `PAGER`, `GIT_PAGER`, `GH_PAGER`, `TMPDIR`, and names starting
  `LACUS_`. A value is at most 32 KiB and holds no NUL.
- Additional folders: at most 16. Each is an accessible absolute directory and is stored
  canonical. One inside `cwd` or already listed is dropped. One that is or holds a system root
  process isolation keeps read-only is refused.

`hello` lists the features `session.create.env` and `session.create.additionalDirectories`. A
client sends a parameter only to a daemon that lists its feature, since `session.create` refuses
unknown parameters.

The Session keeps them in `SessionConfig.env` and `SessionConfig.additionalDirectories`, which
the native store writes only when they are not empty ([storage
format](appserver/native-storage-format.md#目录与内容)). A fork copies them with the rest of its
config, and a Collaboration member gets its leader's.

### 2.4 What a Session does with them

- Processes. Tool commands, shell sessions, `!` shell input and Hook commands get the variables
  over the environment process isolation gives them, each replacing the variable of its name.
  They are set after isolation, so an isolated process still gets nothing else from the host.
- Workspace. The additional folders are workspace roots as `cwd` is: file access counts paths
  under them as in the workspace, and process isolation lets processes write there as it does in
  `cwd` ([host platform isolation](host-platform-isolation.md)).
- Prompt. The environment context lists each folder as `<additional_directory>`, and the nearest
  `AGENTS.md` of each joins the project instructions after the one for `cwd`; a file already read
  and the user's own `AGENTS.md` are not read again ([PromptSources](plugins/PromptSources.md)).
  Additional directories read only `AGENTS.md`, not Claude Code's files.

## 3. Events and state

No Timeline events. The Settings document is process state and the only copy of an environment;
Settings announces its changes as it does for every source. A Session's copy is part of its
config, rebuilt from the native store like the rest of it.

## 4. Dependencies

- `settings`: keeps the `environments` source.
- `managementMethods`: registers the `environment.*` methods with the App Server.
- The user's home, from the App Server's configuration.
- The Session creation path checks `session.create` with this part's rules; the Session parts that
  run processes and build the prompt read the two `SessionConfig` fields.

## 5. Cross-module requirements

None outstanding. Process isolation, file access, the shell parts, Hooks and PromptSources read
the new `SessionConfig` fields and describe them in their own documents.

## 6. Rule check

| Rule | How this document complies |
| --- | --- |
| Principles §4 rule 1 (commands for others' state) | Environments changes only its store; a Session's copy is written once, at creation, by the creation path. |
| Principles §4 rule 2 (handover) | Not applicable: nothing is handed over. |
| Principles §4 rule 3 (before callbacks only) | Not applicable: no intervention before a write. |
| Principles §4 rule 4 (no business meaning in core) | No core change; the fields are plain config read by their consumers. |
| Principles §4 rule 5 (batch) | Not applicable: no events are consumed. |
| Principles §4 rule 6 (context from handed-over events) | The prompt reads the Session's config, not another part's state. |
| Principles §4 rule 7 (public events and services only) | Uses `settings`, `managementMethods` and the Session's config only. |
| Principles §4 rule 8 (requirements to mechanism owners) | §5. |
| Principles §4 rule 9 (only facts later decisions use) | No events are written; the copy in `SessionConfig` is what later decisions use. |
| Principles §1 (Capability and App Server boundary) | Not a Capability: it gives the model no tool. It is an App Server management part. |
| ADR 002 D1 (scope follows state) | The store is process scope; the copy is Session scope. |
| ADR 002 D2 (no wiring modules) | No wiring module. |
| ADR 002 D3 (dependencies follow scope) | Depends on the process services `settings` and `managementMethods` only. |
| ADR 002 D4 (structural vs business configuration) | Environments are business configuration in their own Settings source, read at use time; no structural configuration. |
| ADR 002 D5 (language-neutral contracts) | Methods and fields are JSON. |
