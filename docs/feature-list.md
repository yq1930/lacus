# CLI feature list

This list describes the target capabilities of the native `lacus` CLI. Lacus.app bundles it as `Contents/MacOS/lacus-cli`.

The CLI owns terminal and command interactions; the App Server owns host configuration, external protocols and persisted Sessions; Agent v4 Capabilities own branch execution. The [architecture](architecture/README.md) and [foundation ADR](adr/001-harness-foundation.md) define the existing contracts. Provider-specific account behavior belongs to separately maintained plugins under the [managed provider boundary](architecture/development.md#managed-provider-boundary).

## Providers and models

- OAuth Providers: sign in, sign out and refresh account state.
- API-key Providers: configure API keys, service URLs and models.
- Provider management: add, edit, test, enable, disable, remove and switch Providers.
- `/connect`: connect and manage Providers; alias `/provider`. Use `/login` for the Lacus account.
- `/login` signs in to the Lacus account with a code sent by email. `/logout` signs out.
- `/models`: view and switch models, and adjust supported reasoning effort.
- `/effort`: adjust the current model's reasoning effort; alias `/reasoning`. Fullscreen TUI has a separate entry; scrollback adjusts effort through `/models`.
- `/fast`: toggle fast mode when supported by the current model.
- Subagent models: inherit the main session's model, use a fixed model or let the Agent choose.
- Auxiliary models: configure models for auxiliary tasks.

## Session management

- `/new`: start over on an empty screen; the first message creates the Session.
- `/resume`: view and resume historical Sessions; alias `/sessions`.
- `/export`: export conversation history as Markdown or JSON.
- `/timeline`: list the shown line's user messages, jump to one, and edit, quote, branch or fork from it.
- Session list: view Sessions for the current project or all projects.
- Session titles: generate titles automatically; support manual renaming through the scrollback panel and CLI commands.
- Session forks: create a new Session from a historical message.
- File rollback: roll back file changes recorded by the Session; fullscreen TUI only.
- File and conversation rollback: rewind files and the conversation to a historical point together; fullscreen TUI only.
- Session deletion and cleanup: delete Sessions through CLI commands; clean up by age or retained count, with a preview.
- Request snapshot export: export model request context through CLI commands, with filters for reasoning, tool records and compressed content.

## In-session interaction

### Sending, queuing and steering

- Send: press Enter while idle to submit input and start the Agent; combine text, file references and images in one message.
- Queue: press Enter during an Agent run to queue the draft without interrupting the current task.
- Automatic sending: after the current run ends, send queued messages in submission order to start subsequent runs.
- Steer: press Ctrl+S during an Agent run to add the draft to the current run's context at a subsequent Agent turn boundary, without stopping the task first. With an empty draft, Ctrl+S or Enter steers the oldest queued message; an empty queue has no effect.
- `/queue`: view messages awaiting submission and messages being incorporated into the current run; select an entry to steer or delete it.
- Retrieve for editing: with an empty draft, press Shift+Left to move the newest queued message back into the input area. Messages with attachments or file references cannot be retrieved this way; use `/queue` to manage them.
- Queue deletion: remove messages that have not been sent; a steering instruction already handed to the current run cannot be deleted as a queued message. The Web workspace's notice of a removal offers to put the message back in the composer.
- Interrupt: press Esc to stop the current Agent run; queued messages return to the input area instead of running; an open dialog or input suggestion takes priority. The Web workspace does the same from anywhere in the Session's pane outside a text field, putting queued messages back in its composer.
- Clear draft and exit: while idle, clear the draft or exit the terminal. During a run, the first `Ctrl+C` interrupts in scrollback; fullscreen TUI clears the draft or enters the exit flow according to the input state.

`send`, `queue` and `steer` name submission behaviors. There are no `/send` or `/steer` commands.

### Input, references and attachments

- Multiline editing: use `Shift+Enter` or `Ctrl+J` for a newline; `Shift+Enter` requires terminal support.
- Input history: use Up/Down to retrieve submitted prompts and `!` / `!!` command history, stored per working directory; availability depends on cursor position and draft state. The Web composer recalls the Session's earlier messages into an empty draft the same way.
- Command completion: use `/` to find commands and Skills; execute a selected command or complete it before entering arguments.
- Skill references: choose a Skill through the `/` command palette, or type `$skill: <name>`; the reference loads that Skill with the message it is submitted with. Inserting a reference does not send the message. `/` is the only trigger, and `@` remains the file picker.
- Skill compatibility: Skills accept Claude Code's optional frontmatter (including `argument-hint`, `arguments`, `allowed-tools` and `when_to_use`, which the model's Skill list adds to the description), take arguments (`$ARGUMENTS`, `$0`, `$1`, … and named arguments) and `${CLAUDE_SESSION_ID}` and `${CLAUDE_PROJECT_DIR}`, and support `disable-model-invocation` and `user-invocable`. The Skill list keeps every name and shortens long descriptions to fit instead of dropping them.
- File references: use `@` to search project paths, browse directories and select files; ordinary files are passed as paths for the Agent to read as needed.
- Pasted and dropped paths: recognize existing paths, including multiple paths, quoted paths and `file://` URLs. Ordinary files become path references; supported images become attachments. Drag-and-drop depends on the terminal passing paths.
- Multiline paste: display long or multiline text as a compact block and restore the full text on submission.
- Large paste: turn very large text into a text attachment; save the full text on submission and provide a reference instead of inserting it directly into the prompt body.
- Image insertion: attach clipboard images, image paths or images selected through `@`. Accept PNG, JPEG, WebP and GIF; image understanding requires model support. The Web workspace takes images and files dropped anywhere on a Session's page, and its timeline shows a sent message's images, each opening large.
- Mixed attachments: combine multiple images, text attachments, file references and explanatory text in one message.
- Remove references and attachments: deleting an input marker excludes it from submission. Removing an image attachment cleans up terminal-created temporary cache files without deleting the user's original file.
- `!command`: execute Shell commands in the Session and include their output in subsequent model context.
- `!!command`: execute Shell commands without adding their output to model context; retain the terminal record.

### Clipboard and message viewing

- Text paste: use the terminal's paste shortcut to insert at the cursor; recognize ordinary text, multiline text, large text and file paths.
- Clipboard images: use `Ctrl+V` to read screenshots or images from the system clipboard and insert attachments.
- Clipboard files: use `Ctrl+V` to read files copied in a file manager; images become attachments and other files become path references, including multiple files.
- Message copying: copy message text to the clipboard through message actions.
- Selection copying: fullscreen TUI supports mouse selection and copies selected text on release; scrollback uses the terminal's native selection and copying.
- Clipboard compatibility: copy text through the system clipboard and OSC 52 for local and SSH use. Over SSH, terminals with the kitty clipboard protocol (OSC 5522, e.g. kitty, Ghostty 1.4+) also serve `Ctrl+V` image (PNG, JPEG, WebP, GIF) and text reads from the local clipboard; other terminals keep the native readers. Image/file reads and remote copying depend on platform components and terminal support.
- History browsing and navigation: use `/timeline` to locate messages. Fullscreen TUI loads earlier records from a row at the top of the transcript; in scrollback a `/timeline` jump to an earlier message draws history from it, and the terminal's own scrollback does the rest.
- Open links: click web and local-file links in fullscreen TUI output to open them with the system's default browser or application.
- Tool groups: each group of tool calls is collapsed by default (`▸`); click its header in fullscreen TUI to cycle that group through collapsed, one-row-per-call summary, and expanded forms. `/tools` cycles every group through the same forms; compaction bodies show only in expanded. See [transcript detail settings](design/cli-commands.md#transcript-detail-settings).

### Run feedback and confirmation

- Streaming output: display Agent replies, model-provided reasoning previews and tool results as they arrive. Reasoning has a single-line preview without a separate full-text expansion entry.
- Run status: show the current task, tool status and errors; scrollback also shows elapsed run and tool-wait time, and the Web timeline the run's elapsed time. The Web sidebar marks each Session as waiting for the operator, running or unread.
- Failed runs: in the Web timeline, the notice of a line's latest failed turn offers Retry, which runs the line again from where it stopped without sending the operator's message twice.
- Terminal status: tell the terminal whether Lacus is idle, working, waiting on a permission or a question, done or failed (OSC 7501), in both terminal UI modes, so tabs and inboxes can show it; `LACUS_TERMINAL_STATUS=off` turns it off.
- Terminal progress bar: an indeterminate bar while a run works and a paused one while it waits on a permission or a question (OSC 9;4), in both terminal UI modes, on Windows Terminal, ConEmu, Ghostty, WezTerm and iTerm2 3.6.6+; `LACUS_TERMINAL_PROGRESS=off` turns it off and `on` draws it in any terminal.
- File change feedback: show write/edit results and diff summaries; a write that replaces a file reports its diff too. The Web workspace's Changes panel lists every file a Session's main line changed, with each change's diff and line numbers; comments on its lines go into the composer as one review message.
- Web composer commands: `/review` reviews the workspace's uncommitted changes (optionally with a focus), `/status` shows the session's model, mode, context and workspace, `/copy` copies the last reply and `/diff` opens the Changes panel.
- Tool approvals: allow or deny operations during a run, with one-time authorization and remembered permission decisions. The Web prompt's “Reject and say why” steers the operator's words into the run with the refusal, and keys pressed while it comes up or in a run of typing answer nothing.
- User questions: answer Agent questions with single choice, multiple choice, multiple questions and custom answers. The Web prompt asks a call's questions one at a time, as the terminal does, with Next and Back between them.
- Todo status: show the Agent's task breakdown, current item and completion state; the Agent keeps it with `todo_write` ([Planning](design/plugins/Planning.md)).
- Background tasks: view background processes, subagents and workflows in the Session; open output or conversation details and stop individual or all tasks.

## System management

- `/exit`: exit terminal interaction.
- `/settings`: system and runtime settings.
  - Subagent model and reasoning effort.
  - Auxiliary model and reasoning effort.
  - Default multimodal Provider and model.
  - Execution Shell.
  - Tool approvals.
  - Sandbox.
  - Command execution permissions.
  - Mouse settings; fullscreen TUI only.
  - VS Code focus integration.
  - Resource monitoring.
  - Default terminal mode.
  - Task completion notifications.
  - Plan usage display.
  - ACP Session display.
  - Agent prompt language.
  - Web access settings.
- `/usage`: view context usage; also display plan quota and usage when supplied by an optional account Provider.
- Context use in the composer's bottom border, after the approvals mode (`1.8K / 256K`); refreshed when a run on the main branch ends.
- `/stats`: view Session statistics and activity; fullscreen TUI only; alias `/state`.
- `/language`: switch interface language; aliases `/lang` and `/locale`.
- `/theme`: switch themes.
- `/keys`: keyboard shortcut help; scrollback only.
- `/debug`: model-run diagnostics.
- `/tui`: switch between fullscreen TUI and scrollback while preserving the current Session and running tasks.
- Show the current version with `--version`.
- Debug logs: configure logging and runtime tracing.

## Branch Agent behavior

- `/agent`: switch Agent mode.
- `/goal`: switch Goal mode; set, edit, pause, resume and clear a goal.
- Goal continuation: continue toward an explicit goal and record completion or blockage.
- `/permissions`: select the session's permission preset and manage command rules; `/approvals` and `/approval` are aliases. The preset is remembered for new sessions.
- Permission policies: read-only, ask (every write and every command that is not read-only asks first), workspace-write, auto (a review model admits low-risk calls and blocks the rest, and the model is told to carry routine choices through instead of asking; [ADR 023](adr/023-the-auto-preset.md)) and full access ([ADR 022](adr/022-the-ask-preset.md)). The Web composer offers them with plan mode as one mode menu: Ask, Accept edits, Auto, Plan and Read only; Shift+Tab steps through Ask, Accept edits and Plan. Under read-only, ask and accept edits, a command that only reads inside the workspace (ls, cat, rg, git status, log or diff and the like) runs without asking, as Claude Code's read-only commands do, so plan mode can run them too ([ADR 024](adr/024-read-only-commands.md)). Allow command rules also cover compound commands such as `cd web && npm test` and wrappers such as `timeout 120 cargo test`, and deny rules see through `sudo`, `env`, `sh -c`, environment prefixes and program paths ([ADR 025](adr/025-command-rules-see-compound-commands.md)). "Always allow" on a compound command saves a rule for each command that asked, such as `npm test` and `npm run lint` for `cd web && npm test && npm run lint` ([ADR 026](adr/026-always-allow-saves-a-rule-per-command.md)).
- Sandbox: configure file, network and process access; availability depends on the platform and runtime environment.
- Command rules: configure allowed commands and the execution Shell.
- `/compact`: manually compact the current Session context.
- Automatic compaction: compact long context and continue the task.
- `/scheduled`: view and manage scheduled tasks through the scrollback panel; alias `/schedule`.
- Scheduled tasks: create, edit, pause, resume, delete, run immediately and view execution history.
  - Configure recurrence, prompt, working directory, model and whether to create or reuse a Session.
  - Both fullscreen TUI and scrollback can manage tasks and drive scheduled execution through the `schedule` tool.
  - Automatic triggering requires the interactive terminal process to remain alive; skip missed windows without catch-up runs.

## Extensions

- `/plugins`: manage plugins; alias `/plugin`.
- `/reload-plugins`: reload plugins and plugin-provided Skills.
- Plugin marketplaces: search, view details and install plugins.
- Git plugin marketplaces: add, view, update and remove marketplaces.
- Plugin installation: install from a marketplace, local path or Git URL.
- Plugin commands and Skills: a Claude Code plugin's commands (`commands/` or its manifest's `commands`) and Skills load as Skills named `<plugin>:<name>`, invoked as `/<plugin>:<name>` or by the last part when it is unique; `${CLAUDE_PLUGIN_ROOT}` names the plugin's directory.
- Plugin subagents: a Claude Code plugin's agents (`agents/` or its manifest's `agents`) join the custom subagents as `<plugin>:<name>`, with their tools mapped to Lacus tools; Settings › Subagents lists them read-only.
- Claude Code agent files: the agents in `~/.claude/agents` and a project's `.claude/agents` join the custom subagents under their own names, a project's taking precedence; Settings › Subagents lists the user's read-only.
- `/skills`: view, invoke, install, remove, enable and disable Skills.
- `/reload-skills`: reload Skills.
- Skill sources: user directories, project directories, plugins and configured Skill directories, and Claude Code's `~/.claude/skills`, `~/.claude/commands` and a project's `.claude/skills` and `.claude/commands`, where `commands/frontend/component.md` is `/frontend:component`; copies of a Skill already found are left out.
- Plan mode: the Agent investigates read-only and submits a Markdown plan with `exit_plan_mode`; the user approves it or asks for changes, and approval restores the earlier permission preset ([Planning](design/plugins/Planning.md)). It replaces the `plan` Skill.
- `AGENTS.md`: load project and global working conventions. The default `init` Skill writes or refreshes the project's file from what the repository contains.
- Claude Code instruction files: where a project has no `AGENTS.md`, its `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md` and `.claude/rules` are read top-down as Claude Code reads them, and without `~/AGENTS.md`, `~/.claude/CLAUDE.md` and `~/.claude/rules`; `@path` imports are expanded (a project file only imports from inside its directory), block-level HTML comments are dropped, and rules with `paths` are listed for the model to read before touching matching files. An empty `~/AGENTS.md` turns off the user-level `~/.claude` files.
- `/mcp`: manage MCP services and tools.
- MCP connections: support local processes, HTTP and SSE, including testing, enablement, disablement and OAuth authorization.
- `/workflow`: view workflows, supply parameters and start execution.
- `/workflow:save`: save workflows for reuse.
- Workflow management: view stages, logs, status and results, and stop execution.
- `/external-agents`: manage external Agents; alias `/agents`.
- External Agents: integrate locally available Claude Code, Codex, Cursor, OpenCode, ZCode and similar tools.
- Parallel subagents: delegate tasks, choose models, control concurrency, view results and cancel tasks.
- Hooks: review, enable, disable or globally disable command Hooks.
- Web search and fetching: search information and read webpage text, with the required configuration or account permissions. Configure a DeepSeek, Tavily or Brave Search key in Web workspace Settings.
- Slack and Feishu: send messages and task completion notifications when the corresponding service is enabled and configured.

## Workspace tools

- `read`: read text files and the text of PDF files; vision models can read supported image formats.
- `write`: create or overwrite files.
- `edit`: make precise file-content changes; recovers from copied line numbers, doubled escaping and differing indentation when the match stays unique.
- `glob`: find files by path pattern.
- `grep`: search file contents.
- `exec`: execute Shell commands, project scripts and tests, with background execution support.
- `wait`: wait for background tasks to complete or for user steering input.

## Remote and external access

- `/web`: open the Web workspace from the terminal.
- Web access: start the service, configure authentication and access permissions, and rotate access tokens.
- `/remote`: manage remote access, including restart.
- Remote service: start in the foreground or background, view status, stop, enable and disable.
- Phone pairing: connect through a QR code or pairing code, and view or revoke authorized devices.
- Remote Sessions: access projects and Sessions from a phone; collaborate with or take over from the terminal.
- ACP: connect editors and other clients through standard input/output.
- JSON-RPC: provide a persistent headless service with multiple Sessions and event subscriptions.
- VS Code: launch the integration and support window-focus behavior.

## CLI commands

- `lacus` / `lacus tui`: start the interactive terminal.
- `lacus tui --fullscreen` / `lacus tui --scrollback`: select the terminal mode.
- `lacus tui --fullscreen default` / `lacus tui --scrollback default`: set the default terminal mode without starting a Session.
- `lacus tui --session <id>`: open a specified Session.
- `lacus exec`: execute a headless task with stdin, images, model selection, permissions and prompt configuration.
- `lacus exec resume`: resume an existing Session and continue execution.
- `lacus exec --json`: emit a JSONL event stream.
- `lacus exec --rpc`: start a persistent JSON-RPC service.
- `lacus exec --verify <command> --repair-attempts <n>`: verify after execution and continue repairing on failure up to the configured attempt count.
- `lacus acp`: start the ACP service.
- `lacus provider`: manage Providers.
- `lacus model`: view and refresh models, and configure subagent model policies.
- `lacus login [PROVIDER]`, `lacus account PROVIDER` and `lacus logout PROVIDER` sign in, show account status and sign out.
- `lacus session`: view, rename, export, delete and clean up Sessions.
- `lacus export`: export a Session's whole Timeline, including every final model request ([ADR 005](adr/005-observability.md) D3).
- `lacus plugin`: manage plugin installations and marketplaces.
- `lacus mcp`: manage MCP servers, their configuration and authorization.
- `lacus hooks`: review and manage command Hooks.
- `lacus web`: start the Web workspace.
- `lacus remote`: manage the Remote service and phone authorization.
- `lacus --version` displays the build version.
- `lacus help`: command help.

## Multimodal

- `lacus image generate`: generate images.
- `lacus image edit`: edit with reference images and masks.
- `lacus image enhance`: upscale, restore, denoise, sharpen, remove backgrounds and colorize.
- `lacus image read`: understand image content.
- `lacus modality`: view capabilities and configure default Providers and models.
- `lacus modality task`: view tasks, query status, wait for completion and cancel; show only capabilities supported by the current build.
- The following are available only in specific Desktop builds and are outside the standalone CLI's default scope:
  - `lacus video`: video generation, editing and enhancement.
  - `lacus speech`: speech synthesis and transcription.
  - `lacus music`: music generation.
  - `lacus audio`: audio generation.
  - `lacus asset`: 3D asset generation.
  - `lacus motion`: motion-data generation.
  - `lacus realtime`: realtime connections.
  - `lacus ocr`: image and PDF text recognition; requires OCR runtime components.
