# Plugin designs

Designs of the new plugins and proposed supplements to existing plugins in the [overall design](../overview.md). Local-execution plugins and their capabilities are documented in [architecture/rust-agent/plugins](../../architecture/rust-agent/plugins/README.md). Rules: [design rules](../../architecture/rust-agent/principles.md) §1 and §4, [ADR 002](../../adr/002-plugin-scope.md), [plugin contract](../plugin-contract.md) ([ADR 006](../../adr/006-plugin-contract.md)). Shared contracts: [session-access](../contracts/session-access.md), [session-boundary](../contracts/session-boundary.md).

A plugin is split by the owner of its state into parts, each placed in its owner's scope: the process, a Session or a branch. Which parts are Capabilities ([design rules §1](../../architecture/rust-agent/principles.md)) is stated in each design's Rule check. The columns below are scopes; they do not say which parts are Capabilities. Each document records its design; delivery status lives in the issue. The Phase / issue column is the plan and its tracking issue, not a delivery record.

## Index

| Plugin | Process part | Session part | Branch part | Phase / issue |
| --- | --- | --- | --- | --- |
| [Provider management](../appserver/provider-management.md) | existing Provider: configuration, catalogs, client preferences and management methods | — | — | #329 |
| [Questions](Questions.md) | — | `ask_user` tool, `session.question.respond`, waiters of running `ask_user` calls; no events | — | M2; #262 |
| [Planning](Planning.md) | — | `todo_write` and `exit_plan_mode` tools, `session.plan.*`, waits of `exit_plan_mode` calls; task list and plan mode as keyed `todo:list` and `plan:mode` blocks | — | App Server product profile |
| [ShellInput](ShellInput.md) | — | `shell.*` methods, command runs | — | P1 |
| [Attachments](Attachments.md) | — | `attachment.put`, Session files | — | P1 |
| [SessionTitle](SessionTitle.md) | — | observes adoption of the first user input, `session.rename` | — | P1 |
| [PromptSuggestion](PromptSuggestion.md) | `PromptSuggestionSettings` in App Server: the `prompt-suggestion` Settings source | observes the completed turn's events, `session.suggestion.request` and `session.suggestion.respond`, the offer in flight and the shown offer; no events | — | P1; #943 |
| [Goal](Goal.md) | — | `goal_update` tool, `session.goal.*` | goal state folded from `goal:objective` and `goal:status` blocks, continuation | P2 |
| [Pursuit](Pursuit.md) (evaluator judge mode of Goal) | — | `judge` on `session.goal.set` | completion requests decided by evaluator branches; conclusion inputs and Goal's outcomes | M2; #422 |
| [Repeat](Repeat.md) (`/loop`) | registers its parts | `schedule_wakeup` tool, `session.repeat.set` and `session.repeat.clear`; none in a member | the loop folded from `<lacus-repeat>` blocks (key `repeat:loop`), each run written once due and idle, the loop's end, the Session hold while a loop runs; `RepeatLoop` | — |
| [Web](Web.md) | — | `web_search`, `web_fetch` tools | — | P2; optional package |
| [Browser](Browser.md) | `browser.view` and `browser.input` methods, the loaded Sessions' browsers by weak reference | `browser` tool, the Session's headless browser and its screen | — | — |
| [AutoReview](AutoReview.md) | registers its parts | `session.auto_review.list`: a line's auto-approval records | the `auto` preset's reviewer: reserved calls ask, read-only commands run, a review model admits other low-risk calls and records them | [ADR 023](../../adr/023-the-auto-preset.md) |
| [Computer](Computer.md) | the `computer` Settings source, `computer.status` and `computer.request`, the asked calls | `computer` tool source: the tool while the source is on, the Session's window lists | advice on `computer` admissions: asks for an app not yet allowed | — |
| [Memory](Memory.md) | the `memory` Settings source, `memory.*` methods, the store of user and project memories; the secret masking rule | `memory` tool source: the tool while the source is on; the `lacus/memory/*` prompt sources | — | — |
| [SideQuestion](SideQuestion.md) | — | `session.btw.ask`: a question beside the work, answered from the main line's newest request; no events | — | — |
| [Lsp](Lsp.md) | the `lsp` Settings source (App Server row) | `lsp` tool, the Session's language-server processes | — | — |
| [Terminals](../web-workspace.md#44-terminals) | `terminal.*` methods, the operator's terminals, `TerminalNames` | `terminal` tool: the model reads its Session's terminals | — | — |
| [SessionHistory](../web-workspace.md#420-past-sessions) | — | `sessions` tool: the model lists, searches and reads the operator's other Sessions | — | — |
| [ShowPane](../web-workspace.md#421-showing-a-pane) | registers its part | `show_pane` tool: the model opens a pane of the Web workspace beside the conversation; none in a member | — | — |
| [Widgets](../web-workspace.md#413-widgets) | registers its part | the `lacus/widget`, `lacus/tasks`, `lacus/choices`, `lacus/images` and `lacus/findings` prompt sources: how the Web workspace draws a reply's `widget` block, a `task` block as a card that starts a suggested task ([§4.14](../web-workspace.md#414-suggested-tasks)), a `choices` block as quick-reply buttons ([§4.16](../web-workspace.md#416-quick-replies)), a Markdown image of a workspace file as the picture ([§4.18](../web-workspace.md#418-images)), and a `findings` block as review findings to fix ([§4.19](../web-workspace.md#419-review-findings)), and the `mark_chapter` tool whose calls the workspace draws as chapters ([§4.17](../web-workspace.md#417-chapters)); none in a member | — | — |
| [ContextCompaction](ContextCompaction.md) (supplements to Loop and ContextPreparation) | — | `ContextModelHost`, summary `CompactionStrategyHost`, `session.context.*` | `context/compact` command and compaction step in Loop; K-turn cut and usage query in ContextPreparation | P2 |
| [Prompt](Prompt.md) | — | `guideEntries`: the input guide's frame, the entries in force and their composition | `Prompt`: the System its publisher adopts carries the composition over the entries in force, and a host-prepared request carries the same composition, placed by Loop | #548 |
| [PromptSources](PromptSources.md) | — | the named sources, their policy texts at the factory configuration, and the state and rule entries | — | #548 |
| [Recall](Recall.md) | — | `recall` tool (tells the model its branch's history: turns, a turn, one thing in full, search) | — | M2; #129 |
| [Hooks](Hooks.md) | `HooksSettings` in App Server: sources `hooks` (user), `hooks-projects` and `hooks-plugins`, the project file `.lacus/hooks.json` read through FileStorage, `hooks.*` methods and plugin registration | hook catalog, runner, a submit check registered with `submitChecks` for the user-input entries (`UserPromptSubmit`) | tool advice, permission requests, post-tool (`PostToolUse`, `PostToolUseFailure`), Stop and Session-start hooks | M1; #755, #756, #757, #758 |
| [Notifications](Notifications.md) | the `notifications` Settings source, `notifications.test`, delivery to WeCom, Feishu and DingTalk group bots, scheduled run results | watches an interactive leader Session: task ended, approval, question or plan review waiting | — | Implemented |
| [Scheduler](Scheduler.md) | triggers, run history (jobs in Settings) | `schedule` tool | — | P2 |
| [Workflow](Workflow.md) | runs (definitions in Settings or project files) | `workflow` tool | — | P2 |
| [Collaboration](Collaboration.md) | member relations and temporary agents | `agent` tool, including the `models` action that lists the models a new member can run; reports and messages; the two markers' guide entries | the delegation's facts, wake inputs and settlement | #551 |
| [ExternalAgent](ExternalAgent.md) | external conversations, Collaboration member kind `external-agent`; bridge row per node | — (delegation and decisions are Collaboration's) | — | P3 |
| [AcpGateway](AcpGateway.md) | client-host plugin: ACP/RPC connections, requests and cleanup; outside the daemon | — | — | #436; PR #441; [acceptance](../acp-gateway-acceptance.md) |
| [TemporaryMcp](TemporaryMcp.md) | registered by the existing MCP feature | temporary bindings, MCP server children and tools; no settings writes | — | #436 |
| [Tui](Tui.md) | — (client tree in the CLI process: `DaemonLink`, `Tui`, `WebHold`; not daemon plugins) | — | — | P1 |
| [RemoteGateway](RemoteGateway.md) | remote entry, devices | — | — | P3 |
| [Modality](Modality.md) | tasks, realtime connections | — | — | P3 |
| [Skills](Skills.md) (installation) | existing SkillsCatalog: preview of a local or Git source, selective installation into the user root, update and confirmed removal of loose Skills | — (discovery, enablement and the `skill` tool already belong to the Skills capability) | — | #740 |
| [PluginManager](PluginManager.md) | plugin configuration (`plugins.json`), install, loader rows of plugin code, content registration | `PluginTools` (`plugin` tool) | — | M1 |
| [RuntimeManager](RuntimeManager.md) | the Node and Python runtimes of plugin code: pinned download, verification, start; `runtime.*` | — | — | M1 (#476) |

## By scope

| Scope | Parts |
| --- | --- |
| Process parts | Provider (management supplement), Scheduler, Workflow, ExternalAgent, Modality, PluginManager, PluginAgents (the `agents-plugins` Settings source and the `agents.plugins` and `agents.files` methods), RuntimeManager, RemoteGateway, Skills (installation), PromptSuggestion (the Settings source), Lsp (the Settings source), Terminals (the terminals and their methods), SessionHistory (registers its part), ShowPane (registers its part), Repeat (registers its parts), Browser (the live view's methods), Widgets (registers its part), Computer (the Settings source and the asked calls), Memory (the Settings source and the store), Notifications (the Settings source and delivery) in the daemon; AcpGateway in its client host process |
| Session parts | Questions, Planning, ShellInput, Attachments, SessionTitle, PromptSuggestion, SideQuestion, Goal, Repeat, Web, Browser, Computer, AutoReview, Memory, Notifications, Lsp, Terminal, SessionHistoryTool, ShowPaneTool, Widget, Recall, Hooks, Scheduler, Workflow, PromptSources, Prompt (the entries table) |
| Branch parts | Goal (with Pursuit), Repeat, Hooks, Prompt, Computer (the advice), AutoReview (the reviewer) |
