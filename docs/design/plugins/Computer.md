# Computer

Status: Implemented as a built-in Rust plugin in `lacus-app-server`. Language: Rust. Scope: [ADR 002](../../adr/002-plugin-scope.md) (process, Session and branch). Platform: macOS.

Computer gives the model one tool, `computer`, that operates desktop apps on the user's Mac: list the running apps, open or switch to one, read its front window as a numbered list of controls and texts with a screenshot, press a control by number, click or scroll at a point, type text, press keys and choose menu bar items. It is off until the user turns it on in Settings, and the first action on each app asks the user to allow that app. Computer writes no Timeline event: every call and result is already a tool call fact.

## 1. Structure

| Part | Scope | Depends on | Provides |
| --- | --- | --- | --- |
| `computer` | Process | `settings`, `managementMethods`, `partRegistry` | The `computer` Settings source; the methods `computer.status` and `computer.request`; registers the Session part `Computer` and the branch part `ComputerAdvice` |
| `Computer` | Session | `toolRegistry`, `settings` | The `computer` tool source: the tool while the source enables it |
| `ComputerAdvice` | Branch | `permission`, `settings`, `sessionConfig` | Advice on each admission of a `computer` call |

Computer is a built-in process row in the App Server, next to [Browser](Browser.md). It registers the same parts on every platform; outside macOS the tool source stays empty, the advice gives none and `computer.status` reports the platform as unsupported.

## 2. Data and state

The `computer` Settings source has a user file only, `computer.json`:

| Member | Meaning |
| --- | --- |
| `enabled` (default `false`) | Whether Sessions offer the tool. User-only: only a client write changes it, so only the user turns computer use on. |
| `apps` (default `[]`) | The apps the user allowed, each `{bundleId, name}`. User-only: Computer adds an app after the user allows it on an approval card, through the client path, and the user removes apps in Settings; the plugin tool's owner writes cannot add one. |

Memory, none of it rebuilt from the Timeline:

- The `computer` row keeps the calls it asked about: request id, call id and the app's bundle id, from the advice that asks until that call runs. It keeps the newest 64; a call the user denied leaves its entry until it is pushed out. After a restart the list is empty, and a call admitted before the restart does not run after it.
- The `Computer` part keeps, for each app, the elements of its latest window list (AX handles) and that window's id. After a reload the next action that uses a number says to take a new snapshot.

## 3. Flows

### 3.1 Turning it on

The Settings page writes `enabled`. Each Session's `Computer` part reads the source when it mounts and again on each change of it, and offers a tool set with the tool while `enabled` is true and an empty set otherwise; a change takes effect at the Session's next model request.

### 3.2 Admission

A `computer` call passes Approval and Permission. The tool declares no risk category, so the presets apply as to any unclassified tool: read-only denies, ask and workspace-write ask, FullAccess allows. `ComputerAdvice` then advises, unless Permission already denied:

| Call | Advice |
| --- | --- |
| The source is off, or not macOS | None |
| `list_apps` | Allow |
| The app does not resolve (§3.4) | Deny, saying no such app is running or installed |
| The app runs Lacus: the app of this process or of one of its parent processes, or a running app whose bundle holds this process's executable | Deny |
| The app's bundle id is in `apps` | Allow |
| The Session is a member (its `sessionConfig` role) | Deny, saying only the user can allow a new app and that the leader can ask by using the tool on it |
| Otherwise | Ask, naming the app and that allowing adds it to the allowed apps; the row records the call as asked about the app |

Approval folds the advice as Permission defines: a deny wins, then an ask, then an allow. So an allowed app runs without a card under every preset but read-only, and a new app asks even under FullAccess.

A member is denied a new app rather than asked because its approval requests go to its leader's model, which answers them with `member_approval_allow` ([Collaboration](Collaboration.md)). Under FullAccess that answer shows the user no card, so asking would let the leader's model add an app.

### 3.3 A call

1. If the source is off, the call fails: computer use was turned off.
2. The app resolves again. If it is not in `apps`, the call continues only if the row asked about exactly this call (request id and call id) and the same app: the user allowed it on the card. Computer then adds the app to `apps` and goes on. Otherwise the call fails: the user has not allowed the app.
3. Without the macOS Accessibility permission, the call fails and says to allow it in Settings → Computer use. An app allowed in step 2 stays allowed, so the retry after the user grants the permission asks nothing.
4. The action runs:

| Action | What happens | Result |
| --- | --- | --- |
| `list_apps` | Lists the processes that own a normal on-screen window | One line per app: name, bundle id, whether it is in front, whether it is allowed |
| `open` | Launches the app with `/usr/bin/open` or brings it to the front, waits up to 10 s for a window | The window |
| `snapshot` | — | The window, and a screenshot of it when Screen Recording is allowed |
| `press` | Performs `AXPress` on element `element`; the pointer does not move | The window after 0.3 s |
| `click` | Brings the app to the front and clicks at `x`,`y` in window points or at the center of `element`, `count` times; fails when another window covers the point | Same |
| `type` | Focuses `element` if given, brings the app to the front and types `text` as key events to the app | Same |
| `key` | Brings the app to the front and presses `keys` (`return`, `cmd+a`, `shift+tab`, …) as key events to the app | Same |
| `menu` | Finds the menu bar item by `path` (titles, case-insensitive) and performs `AXPress` on it | Same |
| `scroll` | Brings the app to the front and scrolls `amount` lines `direction` at `x`,`y` or at the center of `element`; fails when another window covers the point | Same |

"The window" is the app's focused window (else its first window) as a heading with the app name, the window title and its size in points, then up to 300 elements: buttons, fields, checkboxes, menus, links, tabs, rows and texts, each `[n] role "label" = value (x,y)`, where `(x,y)` is the element's center in window points. Numbers refer to the latest list of that app. The text is cut at 20,000 characters.

The screenshot is the window captured by `/usr/sbin/screencapture`, scaled to window points so that its pixels are the coordinates `click` and `scroll` take, as JPEG within the tool image limit.

### 3.4 Resolving an app

`app` names an app by its name as `list_apps` shows it, its file name in an applications folder, or its bundle id, compared without case. A running app with a window is looked up first, then `/Applications`, `/Applications/Utilities`, `/System/Applications`, `/System/Applications/Utilities` and `~/Applications`. An app is identified by its bundle id.

### 3.5 Permissions

`computer.status` returns `{supported, accessibility, screenRecording, screenRecordingRestartRequired?}`: whether this platform has computer use, whether this process may use the Accessibility API, and whether Screen Recording is allowed now. `CGPreflightScreenCaptureAccess` caches its answer per process, so when it reports false, `screenRecording` asks a fresh child process running the hidden `--probe-screen-recording` flag, which exits `0` when macOS allows screen capture and `1` otherwise. `screenRecordingRestartRequired` is present and true when the live probe allows Screen Recording while this process's own cached preflight still reports false; `/usr/sbin/screencapture` already runs as a fresh child process and works once the live probe is true, while restarting the daemon clears its cached state.

`computer.request {permission: "accessibility" | "screenRecording"}` asks macOS for the permission, which shows the system prompt and adds Lacus to the list in System Settings, and opens that page of System Settings. Nothing else asks: the tool only reports a missing permission.

## 4. Timing and conflicts

| Scenario | Outcome | Owner |
| --- | --- | --- |
| The user turns the source off while a call waits for approval or runs | The admitted call fails at step 1 or finishes its action; the next request has no tool | Computer |
| The user removes an app while a call on it is admitted | The call fails at step 2 | Computer |
| The user denies the card | The call fails as denied; the app stays not allowed | Approval |
| The app quits or its window closes | The next action fails and says to open the app | Computer |
| An element number from an older list | The action fails and says to take a new snapshot | Computer |
| Two writes of `computer.json` race | Computer reads again and retries its write once; a client write gets the Settings conflict | Settings, Computer |
| Call cancelled | Key and mouse events already sent stay sent; the call settles as cancelled | ToolExecutor, Computer |

## 5. Context mapping

| The model sees | Form | Position |
| --- | --- | --- |
| `computer` name, description and input schema | Tool declaration | Adopted `context/configured.tools` while the source is on |
| App lists, window lists, errors | `ToolResult.content` text | Tool result position of the call |
| The screenshot | `ToolResult.content` image block | Same; a model without vision input gets the usual placeholder from ModelProvider |
| A denied admission | The denial reason | Tool result position of the call |

### 5.1 Model-facing texts

| Text | Class |
| --- | --- |
| The description's sentences stating what each action does, that numbers refer to the app's latest list, that `click` and `scroll` move the pointer, and that the first action on an app asks the user | Protocol |
| The window format: heading, `[n] role "label" = value (x,y)` lines and `[Window text cut at 20000 characters.]` | Protocol: the result format |
| `Take a new snapshot of …`, `Open … first`, the permission, not-allowed and member sentences | Protocol: the handles the model acts on |
| App names, window titles, labels and values | The apps' own content, carried as material |

## 6. Interfaces

| Interface | Kind | Purpose |
| --- | --- | --- |
| `computer` | Tool in the `computer` tool source (Session), no risk category | `{action: "list_apps" \| "open" \| "snapshot" \| "press" \| "click" \| "type" \| "key" \| "menu" \| "scroll", app?, element?, x?, y?, count?, text?, keys?, path?, direction?, amount?}` |
| `computer` | Settings source, user file `computer.json` | §2 |
| `computer.status` | Management method, read | §3.5 |
| `computer.request` | Management method, write | §3.5 |
| `--probe-screen-recording` | Hidden process flag of `lacus` and `lacus-app-server` | Exits `0` when the fresh process has Screen Recording, `1` otherwise (§3.5) |

Argument errors, missing permissions, apps not found or not allowed, and failed actions are `ToolResult`s with `isError: true` and a sentence the model can act on.

## 7. Security

- Off by default. `enabled` and `apps` are user-only, so the plugin's own writes cannot turn it on or allow an app; only the user's edit in Settings or answer on a card does ([ADR 003](../../adr/003-approval-scope.md)).
- macOS asks the user to grant Accessibility and Screen Recording to Lacus. Only the Settings page's buttons ask; the tool never does.
- Each app needs the user's consent on an approval card the first time. An app is added to `apps` only when the very call the user allowed runs, so an advice that failed or was skipped never grants an app. The allowed apps are listed in Settings, where the user removes them.
- The read-only preset denies the tool. FullAccess still asks for a new app.
- A member Session never gets a new app allowed. Its approval requests go to its leader's model, which FullAccess lets answer without a card, so a member is denied a new app and uses only the apps the user already allowed.
- Computer never controls the app that runs Lacus, so the agent cannot answer its own approval cards in the Lacus window. That app is the app of this process or of one of its parents, or a running app whose bundle holds this process's executable: the desktop app starts its daemon from the bundled `lacus-cli` inside `Lacus.app/Contents/MacOS`, while a CLI daemon may run a hard link to that copy and outlive the process that started it.
- Actions stay on the named app: `press` and `menu` go through that app's accessibility elements, keys and text are sent to that app's process, and `click` and `scroll` first check that the window under the point belongs to it.
- An allowed app can be used for whatever it does. Allowing a terminal, an editor, System Settings or a browser that shows Lacus gives the agent that app's reach; the card names the app so the user decides with that in view.

## 8. Rule check

None of the parts is a Capability: none injects `dispatcher` or `timeline` ([plugin contract §6](../plugin-contract.md#6-capability)).

| Rule | How this document complies |
| --- | --- |
| Principles §4 rule 1 (commands for others' state) | Computer changes no other module's state: tool results are written by ToolExecutor, approval cards by Approval, and `computer.json` through the Settings service as the source's owner. |
| Principles §4 rule 2 (handover) | Not applicable: Computer takes over no object; it runs the calls ToolExecutor hands it and advises the admissions Permission asks about. |
| Principles §4 rule 3 (before callbacks only) | No intervention before a write; the advice is Permission's advisor contract, and argument checks are inside the tool handler. |
| Principles §4 rule 4 (no business meaning in core) | No core change; Computer uses tool registration, the advisor contract and declared Settings sources. |
| Principles §4 rule 5 (batch) | Not applicable: Computer decides from call arguments and its source, not from events. |
| Principles §4 rule 6 (context from handed-over events) | Results reach the model only as `step/tool-result` facts written by ToolExecutor. |
| Principles §4 rule 7 (public events and services only) | Computer uses `toolRegistry`, `permission`, `settings`, `sessionConfig`, `managementMethods`, `partRegistry` and the `SettingsChanged` event. |
| Principles §4 rule 8 (requirements to mechanism owners) | None raised (§9). |
| Principles §4 rule 9 (only facts later decisions use) | Computer writes no event. The asked calls live from an admission to its execution in one process run, and a restart ends both; the element handles are I/O resources. |
| Principles §1 (Capability and App Server boundary) | Not a Capability. A built-in App Server row (`computer`) with a Session part and a branch part, like Lsp's row with its Settings source; it adds no host port. |
| ADR 002 D1 (scope follows state) | The source and the asked calls belong to the process row, the tool and its element handles to the Session, the advice to the branch whose Permission asks. |
| ADR 002 D2 (no wiring modules) | No wiring module. |
| ADR 002 D3 (dependencies follow scope) | Settings and management methods are process services, `toolRegistry` and `sessionConfig` belong to the Session and `permission` to the branch. |
| ADR 002 D4 (structural vs business configuration) | PluginManager owns the row's on/off state; `computer.json` is business configuration read when a Session mounts, on each change and at each advice. |
| ADR 002 D5 (language-neutral contracts) | The tool, its results, the source and the methods are neutral; the Rust form is the implementation. |

## 9. Requirements raised to mechanism owners

None. Tool sources, Permission's advisors, declared Settings sources with user-only members and management methods already have contracts and implementations.
