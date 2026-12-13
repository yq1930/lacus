# Browser

Status: Implemented as a built-in Rust plugin in `lacus-app-server`. Language: Rust. Scope: [ADR 002](../../adr/002-plugin-scope.md) (Session).

Browser is a Session plugin that gives the model one tool, `browser`, which drives a headless Chromium-family browser (Chrome, Chromium, Edge or Brave) over the DevTools protocol. It lets the agent check a page the way a person would: open the app the user is building on a local dev server, read its text and controls, click and type, see console errors and take a screenshot. Its management methods `browser.view` and `browser.input` show the browser live in the Web workspace and pass the user's input to it, so the user can watch the model and take over, to sign in for one, as in Claude Code's browser pane. Browser writes no Timeline event: every call and result is already a tool call fact.

## 1. Structure

| Part | Scope | Depends on | Provides |
| --- | --- | --- | --- |
| `browser` | Process, when a home exists | `partRegistry`, `managementMethods` | Registers the Session part `Browser` and the namespace `browser` (`browser.view`, `browser.input`) |
| `Browser` | Session | `sessionIdentity`, `toolRegistry` | Registers `browser`; owns the Session's browser process; enters it in the process row's list of loaded Sessions' browsers |

Browser is a built-in process row in the App Server, next to [Web](Web.md). It adds no host port and no registry. The process row's list holds weak references by Session id, so it keeps no browser alive and routes the methods to the Session's own.

## 2. Data and state

The Session part holds one browser at most: the child process, a temporary profile directory, one DevTools connection, the page it attached to and the page's console buffer (the last 200 messages, plus the errors not yet reported). All of it is memory and I/O resources; none of it is rebuilt from the Timeline. After a reload or restart the next `open` starts a new browser.

The browser starts on the first `open` and closes when the Session closes, when the part unloads, or after ten minutes without a call. Closing kills the process and deletes the profile directory. The profile is new for each browser, so the page has no cookies, sign-ins or history.

The executable is the one `LACUS_BROWSER` names, else the first installed Chrome, Chromium, Edge or Brave in the platform's usual places or on `PATH`.

For the live view the Session part also holds the page's screen: the newest screencast frame with the viewport it shows, the page's address, a change number, whether the screencast runs, and when a view last ended. All of it is memory; a new page starts it empty.

## 3. Flows

A call is admitted by Approval and Permission like any `network` tool, then:

| Action | What happens | Result |
| --- | --- | --- |
| `open` | Starts the browser if needed, navigates to the `http`/`https` URL (a URL without a scheme gets `http://`), waits for `document.readyState` to be `complete` (at most 15 s) and 400 ms more | The page |
| `read` | — | The page |
| `click` | Finds the element, scrolls it into view, clicks it, waits as after `open` | The page |
| `type` | Finds and focuses the field (or takes the focused element), selects its content, inserts the text; with `submit`, presses Enter and waits | The page |
| `screenshot` | Captures the visible 1280×800 viewport as JPEG (quality 75, else 40 to fit the tool image limit) | One text line and one image block |
| `console` | — | The console buffer, oldest first; clears the unreported errors |

"The page" is its URL and title, its visible text (cut at 20,000 characters), up to 60 visible controls with their labels, and the console errors since the last report (up to 10, with a pointer to `console` for more).

An element is found by `selector` (CSS) or by `target`: the visible control whose label, text, value, placeholder, title or name equals the target, else the one with the shortest text that contains it. A label resolves to its control.

Calls on one Session run one at a time. A call without an open page other than `open` fails and says to open a URL first.

### 3.1 Watching and taking over

| Method | What happens | Reply |
| --- | --- | --- |
| `browser.view {sessionId, after?, waitMs?}` | Starts the page's screencast if it has none (JPEG, quality 60, at most 1280×800); the browser sends a frame when the page paints and the next once the last is acknowledged, and only the newest is kept. Waits up to `waitMs` (at most 25 s) for a change after `after` | `{seq, open, url?, frame?: {data, width, height}}`: `frame` only when it is newer than `after`; `width` and `height` are the viewport in CSS pixels. A Session not loaded answers `open: false` at once to a first view (`after` 0), else once it loads or the wait ends |
| `browser.input {sessionId, event}` | Passes the user's input to the page: `{kind: "click", x, y, count?}` (a move, a press and a release, `count` 1 to 3), `{kind: "wheel", x, y, deltaX, deltaY}`, `{kind: "key", key}` for Enter, Backspace, Escape, Delete, the arrows, Home, End, PageUp and PageDown, `{kind: "text", text}` inserted as typed (1 to 10,000 characters). `x` and `y` are fractions of the frame, scaled to the viewport the last frame showed | `{}`; `browser_closed` when no page is open, `browser_failed` with the browser's reason |

The change number grows across the process, so an `after` from a browser that closed is below every change of the next; a restarted process counts from 0 again, so a client starts its `after` over when the service's `instanceId` changes. The screencast stops when no view has been in progress for 5 s. Input counts as use of the browser: it stays open ten minutes after the last call or input, the input noted at most every 30 s.

## 4. Timing and conflicts

| Scenario | Outcome | Owner |
| --- | --- | --- |
| Call cancelled | The call settles as cancelled; the browser stays for the next call | ToolExecutor, Browser |
| The browser exits or its connection closes | The next `open` starts a new one; other actions say to open a URL first | Browser |
| Session closes or the part unloads | The browser process is killed and its profile deleted | Browser |
| Process restart mid-call | ToolExecutor settles the committed call as not surviving recovery | ToolExecutor |
| The user acts in the page while a call runs | Both act on the one page; the call's result reads the page as it is then | Browser |
| The page closes or the browser exits while viewed | The view answers `open: false`; the next page's frames follow when the model opens one | Browser |
| No one views the page | The screencast stops 5 s after the last view ended; a new view starts it again | Browser |

## 5. Context mapping

| The model sees | Form | Position |
| --- | --- | --- |
| `browser` name, description and input schema | Tool declaration | Adopted `context/configured.tools` when the Session mounts it |
| The page, console text, errors | `ToolResult.content` text | Tool result position of the call |
| The screenshot | `ToolResult.content` image block | Same; a model without vision input gets the usual placeholder from ModelProvider |

### 5.1 Model-facing texts

| Text | Class |
| --- | --- |
| The description's sentences stating what each action does and returns, and that the browser starts with no cookies or sign-ins and keeps its page | Protocol |
| `In the Lacus window the user watches it live in the preview pane and can act in it: when a page needs their own sign-in, ask them to sign in there, then read the page again.` | Guidance: where the user can see and take over the browser, so the model asks for a sign-in there rather than for a password |
| The page format: the `Opened`/`Page`/`Clicked … on`/`Typed into … on` heading, `Title:`, `Controls (n):`, `New console errors (n):` and `[Page text cut at 20000 characters.]` | Protocol: the result format |
| `No page is open. Use action open with a URL first.` and `… use action console for the rest.` | Protocol: the handles the model acts on |
| Page text, control labels and console messages | The page's own content, carried as material |

## 6. Interfaces

| Interface | Kind | Purpose |
| --- | --- | --- |
| `browser` | Tool registered with `toolRegistry` (Session), risk `network` | `{action: "open" \| "read" \| "click" \| "type" \| "screenshot" \| "console", url?, target?, selector?, text?, submit?}` |
| `browser.view`, `browser.input` | Management methods registered with `managementMethods` (process) | The live view and the user's input (§3.1); the Web workspace's use is [web workspace §4.23](../web-workspace.md#423-the-models-browser) |
| `LACUS_BROWSER` | Environment variable of the App Server process | The browser executable to use |

Argument errors, a missing browser, navigation failures and elements not found are `ToolResult`s with `isError: true` and a sentence the model can act on.

## 7. Security

- Admission: `browser` declares `network`; every call passes Approval and Permission (read-only denies, workspace-write asks, FullAccess allows).
- Only `http` and `https` URLs open, so the tool cannot read local files through `file:`.
- No ambient authority: a new, empty profile per browser; no cookies, saved sign-ins, extensions or sync.
- Unlike `web_fetch`, private and loopback addresses are allowed: checking the user's local dev server is the purpose. The reach is the same as a command the agent could run, and admission controls it.
- Page scripts run inside the headless browser's sandbox; the tool itself runs only its own fixed scripts in the page.
- `browser.view` and `browser.input` are management methods: Rpc serves them to the operator's own connections and never to paired remote devices. Input reaches only the Session's page, through the DevTools input and text commands; it opens no address, runs no script and reads no file.
- What the user does in the page is the user's own: signing in there gives the page, and the model's later calls on it, that account on the site until the browser closes, when its profile is deleted. The model is told to ask for a sign-in there, so no password passes through the conversation.

## 8. Rule check

| Rule | How this document complies |
| --- | --- |
| Principles §4 rule 1 (commands for others' state) | Browser changes no other module's state; tool results are written by ToolExecutor. |
| Principles §4 rule 2 (handover) | Not applicable: Browser takes over no object; it only runs calls ToolExecutor hands it. |
| Principles §4 rule 3 (before callbacks only) | No intervention before a write; argument checks are inside the tool handler. |
| Principles §4 rule 4 (no business meaning in core) | No core change; the tool uses the generic tool registration contract. |
| Principles §4 rule 5 (batch) | Not applicable: Browser decides from call arguments, not from events. |
| Principles §4 rule 6 (context from handed-over events) | Results reach the model only as `step/tool-result` facts written by ToolExecutor. |
| Principles §4 rule 7 (public events and services only) | The Session part uses `sessionIdentity` and `toolRegistry`; the process row uses `partRegistry` and `managementMethods`. |
| Principles §4 rule 8 (requirements to mechanism owners) | None raised; §9. |
| Principles §4 rule 9 (only facts later decisions use) | Browser writes no event; its state, the screen included, is memory and I/O resources. |
| Principles §1 (Capability and App Server boundary) | A built-in Session capability: the App Server process row `browser` and the Session part `Browser`, with no host port. |
| ADR 002 D1 (scope follows state) | Session scope: the browser belongs to one Session and nothing is shared across Sessions; the process row only routes the methods to it by weak reference. |
| ADR 002 D2 (no wiring modules) | No wiring module. |
| ADR 002 D3 (dependencies follow scope) | The Session part depends on the Session's `sessionIdentity` and `toolRegistry`; the process row on the process's `partRegistry` and `managementMethods`. |
| ADR 002 D4 (structural vs business configuration) | No business configuration; the executable comes from the environment. |
| ADR 002 D5 (language-neutral contracts) | The tool's contract is its schema and result format above; the methods' are their JSON parameters and replies (§3.1). |

## 9. Requirements raised to mechanism owners

None.
