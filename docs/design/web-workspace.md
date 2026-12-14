# Web workspace

Status: Accepted. Related: [RemoteGateway](plugins/RemoteGateway.md) (the target design), [overview §6.3 multiple nodes](overview.md#63-multiple-nodes), [App Server README](../../crates/lacus-app-server/README.md).

The Web workspace is a browser frontend for the App Server, started by `lacus web` or toggled from `/web` in the TUI. It replaces the TypeScript `lacus web` host (Bun server, RCP v2) with the existing App Server protocol v3. Phase 1 ships a **local web entry**: a loopback-only subset of RemoteGateway that does not wait for its prerequisites (PluginManager #3, rutis call-scoped requests #5, extended `pluginFiles`, Settings business sources). When RemoteGateway lands it absorbs this entry; the browser side does not change because it speaks the same Session methods either way.

## 1. Structure

```mermaid
flowchart LR
  CLI["lacus web, /web"] -->|"local socket: web.open/toggle"| WE
  subgraph P["App Server process"]
    WE["WebEntry<br/>loopback listener, bootstrap token,<br/>cookies, static assets"]:::new
    CONN["Connection<br/>entry: web"]
    RPC["Rpc<br/>Session methods + local settings allowlist"]
  end
  B["Browser<br/>web/ (Vue)"] -->|"HTTP, GET /ws"| WE
  WE --> CONN --> RPC
  classDef new fill:#d3f9d8,stroke:#2b8a3e,color:#000
```

| Part | Where | Purpose |
| --- | --- | --- |
| `WebEntry` | `crates/lacus-app-server/src/web_entry.rs`, process scope | Owns the loopback listener, the bootstrap and access tokens (memory only), static assets and the `web.*` management methods |
| `Connection` change | `connection.rs` | A connection accepted by WebEntry carries `entry: Web`; Rpc serves it Session methods (including the execution Session methods, decision E3 of RemoteGateway) and the explicit local settings allowlist (§4.3), never daemon or Web-entry controls |
| `lacus web` | `crates/lacus-cli` | Holder client: calls `web.open` over the local socket and keeps the connection; no HTTP stack in the CLI |
| TUI `/web` | `crates/lacus-cli` | Calls `web.toggle`; the daemon owns the on/off state, so the TUI stays open |
| Frontend | `web/` at the repository root | Vue 3 + Vite app ported from the TypeScript `packages/cli-web`, with its transport rewritten for protocol v3 |

## 2. Local web entry

### 2.1 Lifecycle

The daemon is shared and normally spawned with `--no-ws`, so the entry is opened at runtime by a management method on the local socket rather than by a daemon flag.

The entry has two independent reasons to stay open:

- the daemon-owned `enabled` switch, toggled by the TUI;
- connected holders, such as a foreground `lacus web`.

It is open while either reason exists and closes only when both are gone. The switch is memory-only and starts off after a daemon restart. `lacus web` remains a holder: its exit releases that holder, while the TUI switch survives.

| Method | Params | Result |
| --- | --- | --- |
| `web.open` | `{port?}` | `{url, address}`; adds the calling connection as a holder and is idempotent. `url` is `http://127.0.0.1:<port>/#bootstrap=<token>` |
| `web.toggle` | `{port?}` | `{enabled, open, url?, address?}`; flips the daemon switch. Enabling starts the entry; disabling leaves it open if a holder remains. `url` is present while open |
| `web.disable` | `{}` | `{enabled, open, address?, connections}`; used by `lacus web --off`; it clears the switch but does not disconnect holders |
| `web.status` | `{}` | `{enabled, open, address?, connections}` |

All are management methods (local transport only, protocol v3). Without `port` the entry binds the first free port from 43201 upward; an explicit `port` that is taken fails with `address_in_use`. A local connection that calls `web.open` holds the entry; the TUI switch does not need a holder. When the last reason disappears the listener stops, every token is dropped and web connections detach. Nothing is persisted, so after a daemon restart the entry is off; `lacus web` opens it again or `/web` enables it. `web.open`/`web.toggle` fail with `web_assets_missing` when the binary was built without the frontend or the override directory has no build (§2.4).

### 2.2 Authentication

| Item | Rule |
| --- | --- |
| Bootstrap token | 32 random bytes, base64url, generated when the entry opens, valid until it closes; delivered only in the URL fragment, so it never reaches server logs or `Referer` |
| Exchange | `POST /api/auth/exchange {token}` → 204 and `Set-Cookie: lacus_web=<access>; HttpOnly; SameSite=Strict; Path=/`. The bootstrap token can be exchanged more than once (several tabs) |
| Access token | 32 random bytes per exchange, held as SHA-256 hashes in memory, compared in constant time; dropped when the entry closes |
| Throttle | 5 failed exchanges free, then exponential backoff up to 60 s per entry → 429 with `Retry-After` |
| Origin and Host | Every `POST` and the `/ws` upgrade require `Origin` equal to `http://<Host>`, and `Host` must be the bound address (`127.0.0.1:<port>` or `localhost:<port>`), which blocks DNS rebinding |
| Bind | Loopback only in phase 1. No `Secure` cookie flag because the entry is plaintext loopback |

Tokens never appear in logs, diagnostics, the Timeline or protocol replies other than the `url` returned while opening or toggling the entry.

### 2.3 HTTP surface

| Path | Auth | Behavior |
| --- | --- | --- |
| `GET /api/health` | None | `{ok, serverVersion}` |
| `POST /api/auth/exchange` | Bootstrap token, Origin | §2.2 |
| `GET /api/auth/session` | Cookie | 204 while the cookie is valid, else 401; lets the page tell a revoked sign-in from an entry that is down |
| `POST /api/auth/logout` | Cookie, Origin | 204, clears the cookie and drops that access token |
| `GET /ws` | Cookie, Origin | WebSocket upgrade into an ordinary App Server connection (`entry: Web`), same framing and admission limits as the existing `/ws`; 401 without a valid cookie |
| other `/api/*` | — | 404 `{error:{code,message}}` |
| `GET /assets/*` | None | The frontend directory's files (confined to it; or, with `embedded-web`, the embedded build, gzip when the browser accepts it); `Cache-Control: max-age=31536000, immutable` |
| other `GET` | None | `index.html` (SPA fallback), `Cache-Control: no-store` |

Every response carries `Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; frame-src 'self' http://localhost:* http://127.0.0.1:* https://localhost:* https://127.0.0.1:*; frame-ancestors 'none'` (`frame-src` admits the dev servers on this computer that the preview pane shows, §4.9), except `/artifact.html` and `/widget.html`, whose own sandboxed policies §4.9 and §4.13 give, plus `X-Content-Type-Options: nosniff` and `Referrer-Policy: no-referrer`.

### 2.4 Assets

[`scripts/build-macos-app.mjs`](../../scripts/build-macos-app.mjs) builds `web/`, writes `web/lacus-web.json` with `{version, protocolVersion, sourceCommit}` and packages the result in `Lacus.app/Contents/Resources/web`. The entry serves files only from the directory it is given and canonicalizes request paths before opening them; gzip is not pre-applied to directory files.

The App Server takes the directory with `--web-assets DIR`. The CLI finds it, in this order, and passes it when it starts the daemon:

| Source | Set by |
| --- | --- |
| `LACUS_WEB_ASSETS` | Lacus.app sets this to its bundled `Resources/web` directory. Developers can also use `vite build --watch` output (`./dev` passes the variable through) |
| `<executable directory>/../web` | a local build with `web/` beside `bin/` |
| `<product home>/web` | a frontend placed in the product home |

A directory counts when it holds `index.html`. One carrying `lacus-web.json` with another `protocolVersion` is refused when the entry opens (`web_assets_incompatible`); without any directory, or without `index.html`, `web.open` fails with `web_assets_missing`. A daemon started without `--web-assets` but with `--product-home` looks at `<product home>/web` each time the entry opens, so a frontend installed there while it runs is used without a restart.

For `web_assets_missing` and `web_assets_incompatible`, point `LACUS_WEB_ASSETS` at a frontend built from the same source or use the embedded build. If the CLI finds a directory that the running daemon lacks, stop the daemon with `lacus daemon stop` and restart it. `lacus web` exits 1 after the hint. TUI `/web` shows it as a notice.

For development against the repository checkout, and for a build that must carry the frontend (a single file to copy around), the Cargo feature `embedded-web` of `lacus-app-server` (forwarded by `lacus`) compiles the build in: `build.rs` then runs `npm ci` in `web/` when `package-lock.json` changed and `npm run build` when the frontend sources changed, gzip-compresses the output (fonts and images stay as built) and embeds it, and the entry answers with `Content-Encoding: gzip` or expands the file for a browser that does not accept it. With the feature, a build host without npm fails the build; without it, the build never touches `web/` or npm. A directory, when found, replaces the embedded build either way.

### 2.5 Protocol on the entry

| Item | Rule |
| --- | --- |
| Version | `hello` v3 with `clientKind: "web"`; v1/v2 → `protocol_version` |
| Methods | Rpc Session built-ins and execution Session methods on every Session of the host, plus the explicit settings methods in §4.3, the terminal methods in §4.4, the Git methods in §4.5, the scheduled-task methods in §4.7, the scratch-directory and environment methods in §4.11 and the runtime and workflow methods in §4.12. Other management methods, including `daemon.shutdown` and Web-entry controls, return `-32601 unknown_method` |
| Model list | The read-only management methods `provider.list`, `provider.catalog`, `provider.selection` and `account.providers` are also served (decision Q1); their replies carry no credentials (`provider.list` reports only `credentialConfigured` and header names). Managed Provider discovery follows §4.2. Switching uses the Session method `session.model.update` |

Compatibility: the bare `/ws` keeps today's rules (`hello` and `daemon.ping` only in protected profiles). Execution Session methods become reachable from the web entry; this is the same widening RemoteGateway records as E3, limited here to loopback connections authenticated by the local user's token.

### 2.6 Differences from RemoteGateway

| RemoteGateway | Phase 1 web entry |
| --- | --- |
| `entryHost` on Transport, call-scoped `authenticate`/`handle` | WebEntry owns its own listener and authenticates in process |
| Pairing codes, per-device tokens in `remote-devices.json`, rotation, revocation | One bootstrap token per open entry, access tokens in memory; closing the entry revokes everything |
| The user-only field `open` and the listener settings of the Settings source `remote` | `web.open`, held by the calling connection; no persisted state |
| Loopback by default, TLS or explicit plaintext for other addresses | Loopback only |
| `ConnectionEntry {name, deviceId}` | `entry: Web` on the connection |

The authenticated Web entry exposes `session.search` on the native Session
store. It searches adopted user messages and settled assistant text from the
main lines of visible, unarchived Sessions. The daemon derives an in-memory
full-text index from committed events; a user message is the operator's
own text, without the runtime blocks after its first (a loaded Skill's
block). Each hit carries the Session ID, message sequence and a short
matching excerpt. The model's `sessions` tool searches through the same
index (§4.20).

`session.prompts {sessionId, branchId}` lists the operator messages a line
took at or below its head when the call began, oldest first, with the
chapters its `mark_chapter` calls marked there (§4.17): each message's
`input/message` sequence, creation time and the start of its text (the
operator's own words, without a loaded Skill's block and the `$skill:`
references, as Skills §9 reads them; whitespace runs joined, at most 200
characters). A message still
queued or withdrawn is not one. The daemon offers it with a store, as the
`session.prompts` feature of `hello`. The message rail reads it once a
Session's history loads, so it lists the messages the history window has not
loaded yet, and the chapters with them.

`session.stats` reports model usage across the Sessions in the native store:
`{today, days: [{date, tokens}], longestTurnMs?, requests, hours, models}`. A
model request counts once, since a forked Session's copies of its facts keep
the request's and the facts' ids, on the daemon's local date (`YYYY-MM-DD`) of
its `model/call`, or of its first `model/usage` fact when the call was not
recorded. Each of its `model/usage` facts counts as its total, or its prompt
and completion tokens when the provider reports no total. `days` lists the
dates that had usage, oldest first, and `today` is the local date of the read.
`requests` splits each date's requests by provider and model, `{date,
providerId, modelId, requests, completed, failed, tokens, promptTokens,
completionTokens, cacheReadTokens, cacheWriteTokens, cachePromptTokens,
outputTokens, outputMs}`: `completed` and `failed` count the requests whose
`step/model-output-end` says so, `cachePromptTokens` is the prompt of the
requests that reported cache reads, and `outputTokens` and `outputMs` are the
completion tokens of the completed requests that produced some and the time
from their calls to their output's end. `hours` splits today's requests by
local `hour` the same way. A request whose call was not recorded has empty
`providerId` and `modelId`. `models` names each provider and model of
`requests` as provider management does, or as the bundled catalog does for a
provider that is no longer configured, with its list `price` in US dollars
per million tokens, `{input, output, cacheRead?, cacheWrite?}`, taken from the
model's catalog metadata, the bundled entry of its provider or the bundled
entry its id matches; it is empty without the Provider service.
`longestTurnMs` is the longest time from a `turn/start` to its completed
`turn/end`; a cancelled or failed turn does not count. The daemon offers it
with a store, as the `session.stats` feature of `hello`. The Usage page reads
it for its App usage tab, and `account.usage` for its Plan tab.

## 3. CLI

`lacus web [--port N] [--no-open]` connects to (or spawns) the daemon, calls `web.open`, prints where the workspace is in the welcome panel's box and opens the sign-in URL with `browser::open`. With `--no-open`, `LACUS_OAUTH_MANUAL=1` or no browser, it prints the full sign-in URL under the box instead; it is the local user's own terminal. It then stays in the foreground holding the entry until Ctrl+C or SIGTERM; its exit removes that holder and closes the entry only when the daemon switch is also off (§2.1). If the daemon stops first, it reports that and exits. Piped output is plain lines. `lacus web --off` clears the daemon switch and exits; it does not disconnect a foreground holder.

`/web` in the TUI toggles the daemon switch and stays in the terminal. While the entry is open it opens the browser and reports that it is on; when no browser took the sign-in link, it prints that link instead. The Session keeps running. `/web` again turns the switch off, leaving the entry open if `lacus web` is still holding it. This works in the daemon-owned leaf because the TUI is not the holder and does not hand the terminal to another process.

```
╭──────────────────────────────────────────────────────────────╮
│ ██████╗ ██╗███╗   ███╗                                       │
│ ██╔══██╗██║████╗ ████║  LACUS Web is ready                     │
│ ██║  ██║██║██╔████╔██║  Opened in your browser               │
│ ██████╔╝██║██║╚██╔╝██║                                       │
│ ╚═════╝ ╚═╝╚═╝ ╚═╝ ╚═╝                                       │
│                                                              │
│ Web     http://127.0.0.1:43201/chat/<sessionId>              │
│ Resume  lacus --resume <sessionId>                         │
│                                                              │
│ Press Ctrl+C to stop the Web workspace.                      │
╰──────────────────────────────────────────────────────────────╯
^C
Web workspace stopped.
```

The frontend directory is fixed when the daemon starts (§2.4); a daemon started without `--web-assets` reads `<product home>/web` on each open, so a frontend installed or replaced there is used without a restart, and an embedded build serves only while that directory has no `index.html`.

## 4. Frontend

`web/` is a Vue 3 + Vite + Pinia + vue-router project built with npm (Node from `.node-version`). It is ported from `packages/cli-web` in the TypeScript repository; components, styles and i18n move with minimal change, while the transport and data model are rewritten. `main.ts` creates the Pinia store before mounting the shell, so `stores/ui.ts` applies the color scheme before the first paint; creating it later flashes the wrong theme on load.

The source follows the window's regions, as Claude Code's does: `app/` holds the shell and what spans it (the shortcut table, keep-awake, auto-archive); `features/sidebar/`; `features/session/` with its `header/`, `transcript/` and `composer/`; `features/panes/` with the right panel and a folder per view; `features/settings/` and `features/schedules/`. `components/` holds what several regions share.

The design tokens in `styles/global.css` come from the six colors of the Lacus app icon's design note (`desktop/icon.png`, the design file fitted to the macOS icon grid; `components/BrandMark.vue` draws it on its own 24px pixel grid with the note's gradient, `#0e93e9` into `#0668bf`): lake blue `#0b80d6`, the plate's middle, is the accent for rings, selection and progress; primary buttons carry the plate from its middle down, lake blue into deep lake `#0668bf`, and links and other accent text take the deep lake as `--primary-ink` so they stay readable. Everything else is drawn from the same water: the light theme's surfaces are tinted with the face's ice white `#e3f7ff`, its text is an ink of the eyes' deep blue `#093768`, and the sidebar catches the splash's shallow water `#88dcf9` at its top-left; the dark theme is the deep water, navy surfaces with ice-white text, the bright lake `#0e93e9` as its accent. Tooltips are the eyes and face, ice-white text on the deep blue; shadows and backdrops are cast in the deep blue's ink; the danger, warning and success tones keep their meaning, cooled to a crimson, an amber and a teal green that read at 4.5:1 on every surface. Charts take the `--series-*` tokens, a fixed categorical order checked for color-blind separation with the lake blue first, the usage calendar runs from shallow water to the deep blue, and the terminal's ANSI colors follow the same palette. Answers in Markdown follow it too: markstream's own greys and blue are mapped onto the tokens (`styles/timeline.css`), code blocks sit on the card with Vitesse's syntax colors, Mermaid diagrams are drawn in its base theme on the tokens (`components/markdown-renderer.ts`), and `==marked==` text and search hits sit on `--highlight`, the shallow water. The app icon is the brand mark wherever the window shows one, as the Dock does: the loading screens, where the bar under the figure blinks like a terminal cursor, the new-Session page, the account sign-in, the account's avatar (the sidebar chip, account settings and the usage page) and the favicon. The stencil wordmark (`assets/lacus-wordmark.svg`, the `.wordmark` class in `styles/shell.css`) heads the approval, question and plan prompts, where it is the title's subject ("Lacus wants to: Run"). Text fields take a lake-blue caret. Sizes, spacing, the system fonts, weights, radii and shadows keep Claude Code's design system.

| Layer | Phase 1 |
| --- | --- |
| `rpc/client.ts` | JSON-RPC over `/ws`: `hello` v3 (`clientKind: "web"`), request timeout, heartbeat with `daemon.ping`, reconnect with backoff (at most 5 s) and re-attach. A timeout is `RequestTimeout`, not a lost connection: it fails that call and probes the socket. The page probes on `online`, on focus and when it becomes visible again (after sleep): a closed socket reconnects at once, an open one that does not answer a `daemon.ping` within 5 s (10 s for the heartbeat) is dropped without waiting for its close handshake, which a hung peer can stall for a minute, and a new one opens. A session whose load failed shows the error with Retry; opening it again or a reconnect loads it again. Strict readers at this boundary; the rest of the app uses typed data |
| `rpc/protocol.ts` | Hand-written types for the v3 methods and notifications the UI uses (`session.*`, `approval.*`, `session.event`, `session.state`, `session.model.progress`) |
| `projection.ts` | Folds `session.history` pages, `session.event` and `session.model.progress` into timeline rows (user, assistant text, thinking, tool call and result, approval), following `crates/lacus-cli/src/projection.rs`; also tracks the waiting `ask_user` calls of each branch (`step/tool-call` until its batch's `step/tool-result`) and folds each branch's goal (`goal.ts`, a port of `crates/lacus-cli/src/goal.rs`) |
| Sidebar | Workspaces combine Session summaries grouped by `cwd` with recently opened directories; a folder that only has an environment is not one, so removing it from the recent folders takes it off the sidebar, while the environment menu and the other folder pickers still offer it; a Collaboration member (a summary with `parentSessionId`) is not listed, its leader's Members view shows it; new Session by `session.create {cwd}` with a typed path, native directory picker, known workspace or no folder (§4.11). Session actions offer rename, archive, copy workspace path and confirmed deletion. Each Session row shows its state: waiting (a line holds an approval, a question or a plan review), running, unread (its main line's run ended while another page was shown, or a Session this page has not opened, a scheduled task's say, worked between two reads of the directory, which is read when the window gains focus, at once when another page of the workspace changed it (a window, the quick entry box or a browser tab tells the others over a `BroadcastChannel` when it creates, renames, archives, deletes or forks a Session, has sent a started Session's first message or sees a run end; a read tells no one), and every minute while the page is in view or keeps the computer awake; opening the Session clears it, and a reload forgets it) or idle; a collapsed workspace shows waiting before running. Waiting is known for the Sessions this page has opened, since only they are attached. At its foot, beside the account chip, a usage button opens, as Claude Code's, the signed-in account's plan usage from `account.usage` (each window's share and bar where the plan caps it, else the tokens used, and when it resets), then the model usage of the Session on screen from `session.usage.report`, with that of the team members it handed work to added in (each member Session's own report, read when the panel opens and again when a member joins or finishes, as Claude Code counts its subagents): calls and tokens, the input with what it read from cache, its hit rate over the calls that reported cache reads and what missed, the output with its thinking tokens, a strip of main's latest 40 turns each drawn as the input that missed the cache, its time and figures in the tooltip of hover or of the arrow keys' focus, and each line's tokens and each member's, a member whose report cannot be read showing a dash; View all opens the Usage page, on its Plan tab when signed in |
| Chat | Timeline (markdown, Shiki; earlier history loads by itself as the reader scrolls up toward the top, as Claude Code's does, and while the rows loaded do not fill the view, keeping the reader's row and any scroll made meanwhile; a load that takes more than a moment shows a note over the top of the view and a failed one offers to try again) with a message rail at its left edge, as Claude Code's (one marker per message main took, from two messages on; the messages not loaded yet come from `session.prompts`, and a click on one loads the history back to it first; hover shows the message and its first loaded reply, a click scrolls it into view and marks it for a moment; the marker of the message being read is longer and a pinned message's is colored, and a chapter the model marked has a longer, darker marker of its own, with a contents button over the rail (§4.17); a narrow Timeline widens its left padding so the messages clear the rail; `/timeline` is not offered, lacus-agent has none), composer (submit, stop, model menu and permission preset picker, below; the model menu's submenus, reasoning effort and more models, open beside it in the window, above every pane as Claude Code's do, since the chat page clips its own overflow, and Escape closes an open submenu before the menu; a dial fills with the context window, a wedge in a thin circle so it never reads as a spinner, its numbers in the tooltip (with where automatic compaction starts, the reading's `thresholdTokens`), and opens above it, as Claude Code's, what fills the window: the share used, a bar and list of what fills it from `session.context.usage` `parts`, the autocompact buffer and free space, and the tokens left before auto-compaction, or that it is near, with a button that compacts, and below them, as Claude Code's, the auto-compact threshold: the model's window or a smaller one, from 64K up, that still leaves 32K to fill once a reply's allowance is set aside, sent as `session.model.update` `startup.autoCompactWindow` (`"auto"` for the model's) and shown from the reading's `autoCompactWindow`; opening it reads the window again, and during a run it says the reading comes when the run ends; the stop button stays beside send while a run is under way, a draft then queuing, and while a prompt holds the composer's place the header's running badge carries it; Escape stops a run unless a menu or dialog is open, as the CLI's Esc interrupts, in the composer or anywhere else in the Session's pane outside a text field (an approval prompt keeps it for Reject), and pressed twice within half a second in an empty composer at rest it opens the rewind's list of messages, as Claude Code's Esc Esc; a stop first withdraws the main line's queued messages (`session.input.withdraw`) and puts their words, mentions and images back in the composer ahead of its draft, as Claude Code's Esc does, so none starts once the run has stopped; the processing row shows the elapsed time of the turn under way, with the Escape hint where Escape stops it, counted from its `turn/start` so a reload or a switch of Session keeps it, as a finished turn's row shows its `turn/start` to `turn/end` (an input that opens no turn, such as the client snapshot written on attach, starts none), and while the model request pauses before another attempt (`session.model.progress` `retry`) it names why the attempt failed in place of Processing, the failure's message in its tooltip, and counts down to the next attempt with its number; ↑ on the first line of an empty draft, or of one still holding a recalled message, steps back through the main line's earlier messages and ↓ steps forward to an empty draft, a recalled message's file links becoming `@path` mentions again, and a draft the operator wrote is never replaced), approval prompt (`approval.request` → `approval.respond`; keys pressed in its first 0.6 s, or under 0.4 s after the key before them, as in a run of typing, answer nothing; with several waiting on the line its badge shows 1/N; "Allow for this session" → `session.grants.add` and "Always allow" for a simple `exec` command → `permission.set_rules`, both before the allow; "Reject and say why" sends the operator's words with `session.submit` mode `steer`, then denies, so the model reads them at that tool result with the refusal), question prompt for `ask_user` (`step/tool-call` → `session.question.respond`, closed by `step/tool-result`; it asks a call's questions one at a time, as the TUI does: choosing an option of a one-choice question with the pointer moves on, Next and Back step, and the last question's Send answers the call; when a question's options bring previews, the card shows the preview of the option pointed at, else focused, else chosen, as Markdown beside the options, or under them in a narrow card; the call's row in the Timeline then shows each question with its answer, from the result's `structuredContent`), plan review for `exit_plan_mode` (`session.plan.respond`; feedback typed before approving goes into the line first with `session.submit` mode `steer`, as the approval carries none); the approval and question prompts and the plan review take the composer's place; queued messages of the main line above the composer (`input/message` until `input/applied` or `input/deleted`; Steer and Remove → `session.input.withdraw`, Steer resends the message's content with the withdrawal); a message enters the Timeline at its `input/applied`, where the model reads it, as in the TUI, so a queued one shows only above the composer and a withdrawn one never in the Timeline; composer attachments: pasted or dropped images are sent as image content blocks (`session.submit` with `user.content`), a paste longer than 16 KiB is stored with `attachment.put` when the Session serves it and its path is named in the message, as the TUI does (`crates/lacus-cli/src/attachments.rs`); `@` file mentions: the composer offers the files of the Session's workspace from `session.files.search` (WorkspaceTools; the TUI picker's index and ranking), inserts a file as `@path` and sends it as a Markdown link to its absolute path (`[@path](/abs)`, as the TUI sends it); a directory steps into `@dir/`; a turn whose `write` or `edit` changed files ends with a row that opens its changes (`session.files.changes`: each file's status, and the commands whose changes are not undone) and undoes the restorable ones (`session.files.rewind`), shown where the Session serves both methods, and a rewind's record shows as a notice ([file rewind](file-rewind.md)); a user message of main, except one that came while a turn ran, offers Rewind to here in its actions and on its right click, as Claude Code's rewind: back to before the message, its code, its conversation or both, in a dialog that lists the files changed since and the commands whose changes stay, the conversation part forking the Session at the message (`session.fork {cut}`) with the message back in the new Session's composer and archiving the original, which a toast's Undo brings back ([file rewind](file-rewind.md) §11), and Edit, as Claude Code's: the bubble becomes an editor in place (its file links `@path` mentions again, its pictures removable; Enter sends, Shift+Enter breaks the line, Escape cancels) whose Rewind and send forks the Session before the message, restores the files changed since only when its box is ticked, sends the edit there with `session.submit` and archives the original, with no Undo since a turn has begun; an edit the restore stopped or the send failed goes back in the new Session's composer, and an edit under way outlives its row leaving the virtual list; while the Session works or waits on the operator neither action is offered, and an open editor says why it cannot send; a right click on a message opens its actions at the pointer, as Claude Code's does: copy or quote the text selected in it, copy the whole message (a reply as its Markdown), quote it, branch from a user message, copy the link under the pointer, and copy or save the picture under it (`image-actions.ts`: the copy reaches the clipboard as PNG, the type every clipboard takes, and starts within the click; saving asks with the save panel in the desktop app and downloads in a browser; a picture whose site does not let the page read it fails with a notice, and a page that is not a secure context offers no copy); a turn's summary row carries its footer, as Claude Code's: copy the turn's last reply as its Markdown, fork the Session at the turn's `turn/end` (`session.fork {at}`, without the confirmation `/fork` asks, then open the new Session), pin the turn's message as a chapter (kept per Session in this browser), read the reply aloud with the browser's speech synthesis (offered where the browser has it; a second press stops it), and when the turn ended (now, minutes or hours ago; the full time and the turn's duration in its tooltip, with, below, what the turn's `model/usage` facts reported: its requests, the input with its cache hit rate and the output with its thinking tokens); the reply the footer covers drops its own button, and every other reply ends in a footer, shown while its row is hovered or focused, whose button copies the reply as its Markdown |
| Links | A link to a page on this computer (`http://localhost:…`, `127.0.0.1` or `[::1]`) opens in the Preview tab (§4.9), unless clicked with ⌘ held or in the split pane. A Markdown link to a path in a reply is not a page. A file of the Session's workspace opens in the detail panel's Files tab (§4.6), at the lines the link names (`path:line`, `path:line:column`, `path:line-end`, `#L12` or `#L12-L20`). The macOS desktop app opens any other path, and any path clicked with ⌘ held, through its native `open_workspace_path` command: a file opens in its default application; with ⌘ held, and for a folder or package, an executable, a kind macOS would run or install, or a file no application opens, it is shown in Finder instead. These checks look at the file a symbolic link ends at, and that file is what opens, so a link named like a document cannot open a target that runs. A relative path resolves against the Session's directory, or against the folder of the file a preview shows, and a trailing `:line` or `:line:column` that is not part of the name is dropped. A browser copies a path the Files tab does not show. Links in the split pane skip the Files tab, which belongs to the routed Session |
| Session modes | The composer's mode menu and `/permissions` choose how `main` works, listed as Auto (`auto`), Accept edits (`workspace-write`), Plan (plan mode over the current preset) and, last as Claude Code's bypass mode, Full access (`full-access`), under [ADR 018](../adr/018-permission-is-the-preset.md), [ADR 022](../adr/022-the-ask-preset.md) and the [Permission policy contract](../architecture/rust-agent/plugins/Permission.md#policy-contract). Ask (`ask`) and Read only (`read-only`) remain presets, which schedules and the CLI choose, but the menu does not offer them; a Session already in one shows its name until another mode is chosen. The menu is offered where the connection serves `session.permission.get` and `session.permission.update` (the App Server serves them on the connection, not in a Session's method table), plus Plan where the Session lists `session.plan.set`. The client reads `session.permission.get` and `permission/changed`, displays the mode and tool lists, and preserves both lists in a versioned `session.permission.update`. Choosing a preset while planning first ends plan mode, which restores the preset it replaced, then sets the chosen one. Conflicts refresh without retrying. As in Claude Code, the menu numbers its modes and, while it is open, a number key chooses the mode at that place. Choosing Full access requires confirmation. Shift+Tab in the composer steps through Auto, Accept edits and Plan, as the CLI cycles its permission modes; Full access is chosen in the menu, whose footer names the shortcut. A new Session starts with the preset last chosen on the new-Session page (Accept edits by default, also when an earlier version stored Ask or Read only), set after `session.create` and before plan mode. Process isolation links to its Settings control. |
| Delegation | There is no separate mode: every Session can hand work to Collaboration members, and the leader's `agent` description says when to split a task across new members, how to brief them, and that the Session waits for every report before one combined answer ([Collaboration §1](plugins/Collaboration.md#1-model-facing-texts)). A member is a Session of the default Agent with that Agent's tools and the leader's permission. Delegating itself asks for no approval ([Collaboration §6.2](plugins/Collaboration.md#62-who-may-address-what)). Members appears in the detail panel and the header's menu once the Session has a member. A Session started with the former Coordinate toggle keeps the mount list and prompt it was created with |
| Detail panel | The right panel shows the routed Session in one view at a time: Session details (as Claude Code's session panel: the workspace, branch and model, and the changed files with their added and removed lines; the context window opens from the composer's dial and the model usage from the sidebar's usage button), Changes, Files (§4.6, where the Session serves `session.files.read`), Preview (§4.9), Plan, Background tasks, Members, Terminal (§4.4), Git (§4.5, for a Session in a Git repository) or Lines. Members lists the work the Session's lines handed to Collaboration members (`collaboration/request`, `/delivered`, `/result`), unfinished first, each opening the member's own Session read-only, attached as any Session is, with a stop while it runs and a branch mark, with "Own worktree" in its header, for a member working in a Git worktree of its own ([Collaboration §8](plugins/Collaboration.md#8-a-members-own-worktree)); above the list, while any works, how many and a stop for them all. A stopped member still reports to its leader, which reads the report as its next input, so these stops give `session.stop` a reason the report carries: the user stopped the member and its work is not to be handed out again unless the user asks. Stopping main leaves its members working, as the team runs them in the background; while main is idle and a member still works, a bar above the composer says how many, opens Members and stops them all, as Claude Code's footer counts its background tasks; a member's result also shows in the transcript as a row that opens it, and the work summary counts `agent` calls as delegations. As a Claude Code pane, its header names the view shown, with its count; the name opens a menu of the other views with their shortcuts, beside expand and close. The header's buttons, an icon each as in Claude Code with the view's name and shortcut in the tooltip and a count where it has one (changed files, running commands, lines), open their tab and close the panel when it already shows it; `/diff` and `/tasks` open theirs. As Claude Code remembers each session's panes, every Session keeps its own panel (`stores/panes.ts`): whether it is open, its view and whether it covers the transcript, its file tabs, the dev server its preview shows and its transcript view, for the 200 Sessions last changed in this browser; its line tabs last for the page load. Plan shows the plan of the main line's latest `exit_plan_mode` call with the operator's decision (`structuredContent.approved`) and the main line's task list |
| Shell mode | Where the Session lists `shell.run`, a main composer draft that starts with `!` runs the rest in the Session's directory, as the CLI's does ([ShellInput](plugins/ShellInput.md)): the composer marks the mode; on Enter the draft clears and the run's output streams in a card under the transcript, with a button that stops it (`shell.stop`); the recorded run then shows in the Timeline as its command and output, read from its `<lacus-shell-input>` input, and the model reads it with the next request. `!!` runs a command whose output only this window sees (mode `private`); its card stays until dismissed, as does a card whose record failed. A Session runs one command at a time, so Enter waits while one runs |
| Split view | A Session row's menu opens that Session beside the routed one while the shell is at least 1,100 px wide. The split pane shows its transcript and composer, swaps places with the routed Session or closes; the detail panel keeps following the routed Session. ⌥⌘\ moves the keyboard to the other pane's composer. Only the pane last pressed or focused answers approvals from the keyboard. The split Session is remembered in browser storage |
| Session window | In the macOS desktop app, a Session's menu (its sidebar row or the header's title) opens it in a window of its own through the native `open_session_window` command; asking again brings that window forward. The window shows `/chat/<id>?solo` on the same origin and WebKit store, so it shares the main window's sign-in. It has no sidebar, and notifications, auto-archive, CI auto-fix and keeping the computer awake run only in the main window. A restart of the local service closes Session windows, since the service then has a new address |
| Changes | The Changes tab, whose header button shows once the main line changed a file, lists every file the main line's successful `write` and `edit` calls changed, sorted by path, with its line counts and each call's display diff in order — an edit's, or a write's when it replaced a file ([WorkspaceTools display diff](../architecture/rust-agent/plugins/WorkspaceTools.md#display-diff)), else the written content as added lines, the first 400 shown. Each line shows its number in its file (the old file for a removed line), read from the diff's hunk headers or, for a written file, its position. Picking a line opens a comment on it; comments stay per Session for the page load, mark their lines, and "Add to message" puts them into the main composer as one numbered message — each with its file, line and the line's text — without sending it. It folds the line's own rows and adds no RPC; changes made by commands are not seen, and undoing stays with each turn's changes row |
| Lines | Right detail panel with a Lines tree and one tab per opened line; each tab folds that line's own history and sends, stops, approves and ends on its `branchId` (§4.1) |
| i18n | `en` and `zh-CN`; the fixed English texts the server writes for the model and the TUI that the page shows (a denied call's output, an approval's reason, the automatic mode's rules, the image adapter's reasons) are put in the interface's language by `features/session/backend-text.ts`, and an approval reason that only names the preset is not shown. The words: a Session's workspace is its folder (文件夹) wherever it is shown or chosen (the sidebar, ⌘K, the new-Session card, scheduled tasks, workflows, settings); an environment (环境) is what the environment menu and dialog hold, a folder's variables and added folders or an SSH host; workspace (工作区) only names the reach of file access in approvals and modes, besides the Web workspace's own name, and project (项目) a configuration scope |

A failed model request and its matching turn failure share one transcript notice. The composer keeps a Session on a model that works: when its main line is idle and its model is known to be unusable (`provider.list`, `account.providers` and every catalog read, and the model not among the selectable ones), or a request the page saw fail says that model or its provider cannot serve (the resolver's unavailable, missing-provider and credential errors; HTTP 401, 402, 403 or 404; a quota, billing or API-key provider code), the page sets a usable model with `session.model.update` and a toast names both: a usable default (the workspace's, then the global one), then another model of the same provider unless the provider itself failed, then the account's models and the other providers' in menu order. A model that only has to be selected again (its route or adopted capabilities changed) is selected again. Nothing is resent by itself; the operator sends again or retries, and a refused switch is not retried. The new-Session page shows and sends that usable model in place of an unusable default. The App Server itself never substitutes a model ([provider management](appserver/provider-management.md)). The notice
of a line's latest failed turn offers Retry: `session.submit` with `retry` runs the line again on
what it holds, after a note the model reads and the Timeline does not show, so nothing the operator
wrote is sent twice. The approval prompt lists one-time permission first, followed by
the available broader permissions and rejection choices. Enter activates a focused control before
the approval shortcut applies.

Features without a usable v3 backend are left out rather than stubbed: file-history rewind, workflows and git branch menu. The macOS desktop host supplies a native directory picker; a browser types an absolute path into the folder menu's search. Settings and saved-session management follow §4.3.

### Workspace navigation and drafts

Opening a directory adds it to the sidebar before a Session exists. The last 20 opened directories are local navigation preferences, persisted in browser storage; saved Sessions still come exclusively from `session.summaries`. An empty directory can be removed from recent workspaces without deleting files. The new-Session route uses `?cwd=` to select a directory and restores its own draft. Once creation returns the canonical directory, that path replaces the typed alias in recent workspaces. A pending creation may finish after navigation, but only the still-active originating page can navigate to its new Session.

Composer drafts retain text, file mentions and unsent attachments in memory for the lifetime of the frontend application. New-Session drafts are scoped by working directory; existing drafts by Session and line. Switching pages or opening settings preserves these drafts; reloading or quitting clears them. Pending file reads and submission replies apply to the draft that started them. A submission takes its words out of the field as it starts, so words typed meanwhile form the next message, and a failure puts them back ahead of those; attachments leave once the server accepts them. A send whose connection drops or times out after the request went out, or that fails with an error that does not prove nothing was taken, is looked up by its `submissionId` (`session.input_lookup`, each second for up to 20 s after a lost connection, 3 s after an error reply): one the service took counts as sent. Otherwise, after a lost connection or the server's `submission_unknown`, the words come back with a note that the message may have been sent, rather than as a plain failure inviting a second copy, and after any other error with that error's own reason. A request never written to the connection, a JSON-RPC refusal (`-32700`, `-32600`, `-32601`, `-32602`) and an error that says the input was not taken (such as `invalid_params`, `session_closed` or `input_blocked`) fail at once. On the new-Session page, a first message that may have been sent opens its Session with that note, where the transcript shows whether it arrived; a retry there reuses the worktree and Session the first try made, with the model, effort, permission, plan mode and compaction now chosen, and a new Session when that one was deleted. The prompts' choices, answers and feedback, the question on show and whether they were sent, the queued message being edited, the `/btw` answer, and the row the main transcript was read at with the groups opened in it are kept the same way per Session, so coming back to a Session finds them as they were. Deleting a Session discards its drafts.

Queued user messages have an Edit action when the Session serves it. Saving
replaces the held message at its queue position and keeps its image blocks.
The editor leaves the composer's unsent draft available. If the run claims
the message before save, the editor retains the text for copying.

The composer's + menu, as Claude Code's, adds files or photos and references project files. Adding files and drag-and-drop accept UTF-8 text/code files and PNG, JPEG, WebP or GIF images, including on the first message of a new Session. Text files use `attachment.put`; the message names the original filename and returned path. The frontend rejects unsupported binary files, limits each file to 10 MiB, caps the combined image base64 payload at 10 MiB and permits at most 20 attachments. JSON payload limits leave space for RPC framing. An image over the limits `read` holds one to, 2,048 px on its long edge and 500,000 bytes of base64, is scaled as `read` scales it before it is attached, since every later request of the Session carries it again. Referencing project files searches `session.files.search` and inserts the same `@` references as the inline mention picker; it does not send a message or upload the project. It is available only after a Session provides file search.

### Session titles and actions

The sidebar, header, window title and archive list use the server title, falling back to the preview when absent. The rename dialog checks the Session's method table before calling `session.rename`; validation errors remain in the dialog. Replies and `SessionStore/title` notices carry revisions, so an older notice or directory snapshot cannot overwrite a newer title. Title ownership and persistence remain with [SessionTitle](plugins/SessionTitle.md).

Archive and delete actions are disabled while the Session is running. Deletion requires an explicit confirmation; cancellation does not call `session.delete`. Successful archive or deletion of the currently displayed Session navigates to a new draft in that workspace. Archive keeps the history and uses the existing restore page; deletion is permanent.

As in Claude Code, the routed Session's title in the header opens its actions: rename, pin, copy the workspace path or the Session ID, archive and delete. A sidebar row's ⋯ menu, which a right click on the row opens at the pointer, offers the same with "Mark as unread" (or read) and the split pane.

The top of the sidebar holds New session, the shortcuts the operator keeps there (Search and Plugins at first, and Scheduled tasks when the backend has schedules) and More, which opens beside its row, as Claude Code's: the shortcuts not shown above, then "Edit sidebar…", a dialog whose checkboxes choose the shortcuts at the top, kept in browser storage. Below, the sidebar lists pinned Sessions, then the operator's own groups, then the rest, under a "Sessions" heading whose buttons show while the pointer or focus is on it, as Claude Code's: + opens a folder, and the filter button opens a menu beside it. Its Group by and Sort by rows show the current choice and open a submenu of the choices: by folder (each workspace, the default), by day of last activity (today, yesterday, the past 7 days, older), by state (waiting on you, running, new activity, idle) or not at all, sorted by last activity, name or creation; outside the folder grouping each row names its folder. A Show row opens a submenu of checkboxes, as Claude Code's: "Empty groups", on at first, keeps folders and the operator's own groups that hold no Session to list, and "Members", off at first, lists Collaboration members among the Sessions: one without a title of its own reads "Member · " and its leader's title, and one with a title is tagged "Member". Then "Filter sessions" shows the field that filters by folder name or path and Session title, "New group" names an empty group, and "Restore defaults", disabled while nothing differs, returns to folders, last activity, the folders' own order and the Show defaults. "View all", last, opens the All sessions page. The button is tinted while the view differs from that or the field is open. The choice is kept in browser storage. In the unfiltered folder view, a mouse drags a workspace by its row, its + and ⋯ buttons aside, and Esc cancels the drag; on touch screens only the row's handle drags, so the list still scrolls. The focused handle moves its workspace with the arrow keys. The custom workspace order is stored independently of the Session sort, and the filter menu's "Restore defaults" clears it. A row shows a spinner while its Session runs and a dot while it waits on the operator or has news; a Session this page has not opened, such as a scheduled run, waits while the directory's `pendingApprovals` counts one. The footer holds buttons for archived Sessions, keyboard shortcuts and Settings. A Session's menu, in the sidebar or on the session header's title, moves it into one of those groups or a new one, or out of its group. A group is headed like a workspace and folds the same way; its ⋯ menu renames it or deletes it, and a deleted group's Sessions return to their workspaces. Groups are kept in browser storage, as pinned Sessions are, and a pinned Session stays among the pinned.

The All sessions page (`/sessions`), Claude Code's "View all", lists every Session in one place. Pill tabs keep to all of them, those waiting on the operator, running or with news, each with its count, or the archived ones, which the catalog serves fifty at a time with "Load more" and which a row restores or deletes. A search field matches titles, first messages and folders (the server searches the archived ones), a folder menu keeps to one folder and its linked worktrees, and the order is last activity, creation or name; the first two group the rows by day. Each row shows its state, title and first message, folder and branch, model and last activity, and opens the Session; its ⋯ menu and right click are the sidebar's. Select turns the rows into checkboxes, with a bar at the foot that picks every row and archives, restores or deletes the picked ones after asking; a running Session is not picked. ↑ and ↓ walk the rows, Esc ends the selection and ⌘A picks every row while selecting. Members are listed only while the Show submenu's "Members" is on, which the page also offers as a checkbox.

### 4.1 Lines and branch

A line is a Timeline of the same Session ([Timeline branches](timeline-branches.md) §1). The Web workspace keeps the main transcript in the center and follows lines in a right-side detail panel, modeled on the Kimi Code Web `/btw` panel (tabs, a scroll region with a composer, an empty state, and a full-screen panel on compact shells; below 1,100 px the panel slides over the right side of the transcript, which stays in view, and Escape or a press on the transcript closes it). Unlike Kimi's read-only side chat, a Lacus line continues to run tools and accepts operator input; the panel therefore includes `session.submit`, `session.stop`, approvals and `session.branch_end` for the line.

```
┌──────────────┬────────────────────────────────┬─────────────────────────────────┐
│ sessions     │ main Timeline                  │ [Lines] [parser ×] [docs ×] + × │
│              │ ⑂ parser race · b-7c            │ ⑂ parser race · b-7c            │
│              │ ◂ from b-7c (steer) …           │ from main · after message 3     │
│              │ [main composer]                │ … line transcript …             │
│              │                                │ ⑂ working · [message this line] │
└──────────────┴────────────────────────────────┴─────────────────────────────────┘
```

| Item | Contract |
| --- | --- |
| Input | v3 `branch/create`, `branch/create-failed`, `branch/end`, `branch/ended` facts; `session.state` for every branch; each branch's own `session.history` pages |
| Derived data | `web/src/lines.ts` owns the tree, line state and `after message N` count; `projection.ts` owns each line's transcript; `stores/chat.ts` owns one history cursor and live queue per branch |
| Actions | `session.branch_create {parentBranchId, at, prompt}`, `session.branch_end {branchId}`, `session.submit`/`session.stop` with the line's `branchId`; approvals use the request's `branchId` |
| Points | A user message's cut is its sequence minus one; a line's end is its newest `turn-end`. `session.branch_create` remains the validator; its refusal is shown in the dialog or line tab |
| Switching | Opening a line adds or activates a tab; closing a tab does not end the line; main stays the center transcript |
| Errors | `branch_missing`, `branch_ended`, `input_blocked`, an invalid cut and a disabled Branch tool are shown at the action that raised them; an ended line is read-only |
| State | Line tabs are per Session and live in `stores/ui.ts`; the tree is rebuilt from facts on reload and reconnect. No line list method or storage format is added |

**Not in this phase:** session fork, a drawn DAG, compare/adopt, per-line model selection and questions (`ask_user`). Each needs its own client design.

### Background commands

The detail panel's Background tasks tab, opened by its header button and `/tasks`, manages background commands. The existing
per-line history queue discovers every branch and folds `exec/started` and
`exec/ended` into the same Session projection. Identity is `(branchId, taskId)`;
the command label comes from its originating tool call, with the recorded
description as fallback. Running commands appear first, followed by completed
commands. A failed branch-history read leaves the list explicitly incomplete
and offers retry; reconnect and replay do not duplicate tasks.

Selecting a running command reads `session.exec.output` using its Session,
branch and task IDs. While the tab is shown and connected, it refreshes
one second after the preceding read settles, with at most one output request
outstanding. Selection changes and close/unmount invalidate replies and timers.
The preview follows the [background output contract](background-task-output.md):
plain text, the last 2,000 lines within 50 KiB. An empty preview, unavailable
capture, disconnected client and failed read are distinct states. A failed read
keeps the last preview and offers manual retry; it never invents a terminal
task state. Only `exec/ended` supplies the final status and result.

Stopping a command requires confirmation and calls the existing
`session.exec.stop` with the captured target. The action is disabled while
disconnected or pending. Leaving the tab only stops output polling. Member
agents and workflows keep their existing controls; this panel lists background
commands, separately from the model's to-do checklist.

```text
Detail panel: [Changes] [Files] [Plan] [Background tasks 2] [Terminal] [Lines]   ⤢ ×
  build / main          Running
  tests / test line     Running
  previous build        Stopped
  ─────────────────────────────
  Live output …         [Refresh] [Stop command]
```

### 4.2 Model discovery and slash commands

Model discovery uses `account.providers`. Its
descriptors identify managed Providers without account identity or
credentials. The client combines these descriptors with enabled entries from
`provider.list`, merging by Provider ID with the managed descriptor taking
precedence, then reads each Provider through `provider.catalog`. The catalog
owner determines account availability; a missing catalog contributes no models.
Account status, login and settings methods are admitted separately under §4.3.
Static Providers are not excluded merely because
`credentialConfigured` is false: anonymous Providers require no credential, and
the catalog already marks unavailable models. Disabled and unavailable models
remain unselectable. Discovery and catalog reads settle independently: a failed
read must offer retry without discarding successfully loaded Providers or being
presented as a successful empty list.

Each editable composer opens a command menu for a leading `/` followed by an optional
command-name prefix, not for a slash inside ordinary prose. Search filters the
available commands; categories and canonical English command names follow the
repository menu ordering convention, and a category's commands are listed together
under one heading. Arrow keys move selection, Enter executes,
and Escape dismisses without sending or deleting the draft. Mouse selection has
the same behavior. Command handling does not run during IME composition. Known
commands are handled locally rather than submitted as model input, except the
prompt commands below, which submit a prompt of their own.

| Category | Command | Action and availability |
| --- | --- | --- |
| `model` | `/models` | Open the existing model picker when model selection is available |
| `session` | `/branch <prompt>` | Create a line from the shown line's newest finished turn and use the inline prompt as its opening input |
| `session` | `/compact` | Compact the main line's context (`session.context.compact`); listed when the Session's method table (`session.methods`) lists it. Reports the result as a notice |
| `session` | `/usage` | Show the main line's context window usage (`session.context.usage`); listed under the same condition as `/compact` |
| `session` | `/fork` | Fork the Session at its last finished turn (`session.fork {at}`) after a confirmation, then open the new Session; listed when the connection serves `session.fork` and main has a finished turn |
| `session` | `/rewind` | List main's loaded messages, the latest first, and go back to before the one picked, its code, its conversation or both, as Claude Code's `/rewind` ([file rewind](file-rewind.md) §11); listed where the connection serves `session.fork` or the Session serves `session.files.changes` and `session.files.rewind`, and while the Session works the dialog says why it cannot rewind |
| `session` | `/rename [name]` | Set the Session's title to the words after it (`session.rename`), or open the sidebar's rename dialog when there are none; listed when the Session's method table lists `session.rename` |
| `session` | `/goal [words]` | Show the main line's goal, folded from its own events (as the TUI folds it), or write it: `/goal OBJECTIVE`, `set`, `edit`, `pause`, `resume` and `clear` call `session.goal.<call>` with `branchId: main`; `verify OBJECTIVE`, the web's own form, is `set` with `judge: "evaluator"` ([Pursuit](plugins/Pursuit.md)), so an objective that starts with that word is written `/goal set verify …`. While the goal is active, paused or blocked, a goal bar above the composer shows it with its status (pause reasons in words) and judge, with pause or resume and clear; a finished or cleared goal leaves the bar. An evaluator line is named for what it does rather than by the marker its prompt opens with. Listed when the Session's method table lists `session.goal.set`. The menu fills `/goal ` for its words |
| `session` | `/init [focus]` | Load the `init` Skill of the default plugin project-init, which writes or refreshes the `AGENTS.md` at the workspace root that Lacus reads at the start of every Session, with a request in the composer's language, as Claude Code's `/init` asks for its `CLAUDE.md`; the words after it say what to pay attention to |
| `session` | `/review [focus]` | Ask for a review of the workspace's uncommitted changes, untracked files included, or, with nothing uncommitted, of the branch's commits that are not on `main` or `master`, reporting problems by severity with file and line before changing anything, as Codex's `/review` does; the words after it name a focus. The next steps under a finished turn ask for the same review |
| `session` | `/security-review [focus]` | Load the `security-review` Skill of the default plugin of that name with a request in the composer's language to review the same changes as `/review` for vulnerabilities an attacker could use (injection, authentication and authorization bypasses, cross-site scripting and request forgery, server-side request forgery, unsafe deserialization, leaked secrets or personal data, misused cryptography, unsafe defaults and vulnerable dependencies), each reported with its severity, file and line, exploit path and fix and the unsettled ones listed apart, as Claude Code's `/security-review` does |
| `session` | `/deep-review [focus]` | Load the `deep-review` Skill of the default plugin of that name with a request in the composer's language to review the same changes as `/review` with a team: members review correctness, security, regressions and performance, and tests and contracts at the same time, then other members try to refute each finding, and only the confirmed ones are reported, by severity with file, line, failure and fix, beside the unsettled ones; the words after it name a focus. Claude Code runs such a review in its cloud; here the members run on this machine |
| `session` | `/diff` | Open the Changes view of the detail panel (below) |
| `session` | `/status` | Show the main line's model and reasoning effort, mode, context usage (the composer's last `session.context.usage` reading) and where automatic compaction starts, working directory, Session ID and server version in one notice |
| `session` | `/copy` | Copy the main line's last reply as Markdown; the clipboard write happens within the key press or click that runs it, as WebKit requires |
| `session` | `/export [file]` | Read the whole main line (`session.history` back to its start), show the start of it as Markdown, and copy it or save it as a file: the desktop app asks with the save panel (`save_file`), a browser downloads it. User messages and replies go under headings, a tool call becomes one quoted line naming the tool and what it worked on, and thinking is left out. The file is named after the Session, or after the words typed after `/export` |
| `model` | `/effort [value]` | List the main line model's reasoning effort choices (from `provider.catalog`, when the model advertises reasoning preferences), or set one with `session.model.update {modelPreferences: {reasoningEffort}}`, as `/effort` does in the TUI (`configure.rs`). Listed only when the model has choices. `/fast` is not offered: no model advertises service tiers yet |
| `model` | `/permissions` | Open the composer's mode menu (above). Listed where the connection serves `session.permission.get` and `session.permission.update` |
| `session` | `/lines` | Open the existing Session lines panel |
| `session` | `/new` | Navigate to the existing new-Session page, seeded with the current Session's working directory |
| `session` | `/workflow` | Open the Workflows page (§4.12) on the Session's workspace, offering the Session as the one a run reports to; listed where the connection serves `runtime.list` or `workflow.list` |
| `session` | `/clear` | The same as `/new`, as Claude Code's `/clear` starts over with an empty context |
| `session` | `/resume` | Open the Session switcher (⌘K, below) to find and open an earlier Session, as Claude Code's `/resume` lists earlier conversations |
| `session` | `/context` | Open the context dial's popover (above), as Claude Code's `/context` shows what fills the window; before the composer has a reading, the same as `/usage`. Listed when either is offered |
| `session` | `/help` | Open the keyboard shortcuts dialog |
| `settings` | `/config` | Open Settings, as Claude Code's `/config` opens its settings |
| `settings` | `/agents`, `/memory`, `/mcp`, `/hooks`, `/skills`, `/plugins`, `/doctor`, `/theme` | Open the Settings page of that name, as Claude Code's commands of these names open their panels: Subagents, Memory, MCP, Hooks, Skills, Plugins, Diagnostics and Appearance |
| `settings` | `/output-style [style]` | Without words, open Output styles; with a style's name — a built-in style's code (`default`, `explanatory`, `learning`) or its name in either language, or one of the user's own by its name, letter case aside — choose it with `settings.edit` of `output-style` for the Sessions started afterwards and say so in a notice, or, when no style is called that, name the styles there are and give the words back. Listed where the connection serves `settings.view` |

`/compact`, `/usage`, `/fork`, `/rewind`, `/rename`, `/goal`, `/effort`, `/diff`, `/status`, `/copy`, `/export` and `/workflow` belong to the main Session composer; a line composer does not list them, because the Session-wide cut and compaction are decided on main. Rename is also offered through the sidebar's Session action menu.

`/init`, `/review`, `/security-review` and `/deep-review` are prompt commands: each sends its prompt in the composer's language, followed by a line naming the focus when words follow it, as an ordinary message through the composer's own send (`session.submit`; on the new-Session page it is the new Session's first message). They are therefore listed in every composer. `/init`, `/security-review` and `/deep-review` put the `$skill:` reference of their Skill ahead of a one-line request, so the Skill loads with the message ([Skills](plugins/Skills.md) §9) and the transcript shows the request, without the reference, and the loaded Skill's line; the menu lists these commands in place of the Skills' own rows. `/review` sends its whole prompt, which the transcript shows. A built-in command's row shows the words it takes after its name; a Skill's row shows its `argument-hint` after its name when the Skill declares one, and a Skill with `user-invocable: false` is not listed in the menu.

The menu filters rows by the start of a command's or Skill's name, or of any segment after a `:` in its name, so `review` matches `pr-review-toolkit:review-pr`. Typing `/<skill name> words` and pressing Enter sends the Skill's `$skill:` reference followed by the words, so the Skill loads with them as its arguments, as typing `/plugin:command args` does in Claude Code; the Skill is named by its full name, or, when only one Skill's name ends with it, by the last part after the `:`.

The model menu lists the current provider's first nine models, numbered for the keyboard, then two submenus: the
reasoning effort, when the catalog declares choices for the current model, and the other providers' models with a
search across all of them. The trigger shows the chosen effort beside the model. At the highest effort (`max` or
`ultra`) a warning icon follows it, and the trigger's tooltip, like those choices' tooltips in the submenu, says that
the model thinks longer and uses more. The effort labels are localized,
but its values are the provider's exact strings. A new Session passes an explicit choice through
`session.create.modelPreferences`; its initial model uses the workspace selection, then the global selection when
the workspace has none. Switching the draft's model clears that override. In an existing Session the selector
uses `session.model.update`, and Default sends `{reasoningEffort:{action:"clear"}}`. The displayed current value comes
from the main line's `context/configured.data.model_preferences`, including history replay and changes from another
client. A missing preference displays Default; a model with no declared choices has no selector. Configuration failures
keep the authoritative value and appear at the composer. Sending waits for a pending model or effort change.

The model picker links directly to provider settings and can save the current model as the global default. This reads `provider.selection` and uses its version in `provider.select`; a concurrent update is reported instead of overwritten. The action changes the global fallback for future Sessions, preserving workspace-specific defaults and the models of existing Sessions.

```text
[ Model ▾ ] [ Reasoning: High ▾ ] [ Send ]
```

Commands whose action is unavailable are omitted. Native-only commands are not
advertised. Shared actions follow the TUI's canonical names and argument flow,
not terminal-specific shortcuts. `/keys` and a separate `/help` are unnecessary;
the menu footer displays its keyboard controls.

Choosing `/branch` fills `/branch ` and focuses the composer without opening a
dialog. Submitting a nonempty prompt creates the line and opens it in the side
panel. In a line-panel composer its parent is that line, not `main`. With no
finished turn or after a creation error, show the reason and preserve the draft;
never submit a recognized branch command as model input unless explicitly escaped.
Only successful creation clears the submitted draft. The existing transcript
actions and new-child buttons retain their point-based dialogs. `/btw` is not an
alternate command name.
Unknown slash-prefixed text remains ordinary input. Escape marks the current
slash-prefixed draft as literal and preserves its text, including after the
menu closes while typing `/branch <prompt>`; Enter then sends it as a message.

```text
┌──────────────────────────────────────────────────┐
│ model     /models             Choose a model      │
│ session   /branch <prompt>    Open a line here    │
│           /lines             Show Session lines  │
│           /new               New Session         │
│ ↑↓ select · Enter confirm · Esc close            │
├──────────────────────────────────────────────────┤
│ /branch review the patch                         │
│                                 [model] [send]   │
└──────────────────────────────────────────────────┘
```

This reuses existing catalog reads, the model picker, routing, branch and fork methods and the Session context methods (`session.context.compact`, `session.context.usage`); it adds no new RPC, catalog cache or general management access.

### 4.3 Settings and account management on the local Web entry

This section defines the explicitly allowed settings methods for the
bootstrap-authenticated, loopback Web entry only; it does not change the
paired-device boundary of [RemoteGateway](plugins/RemoteGateway.md).

The reference is the TypeScript repository's `packages/cli-web`, especially its
`features/settings` components and `docs/packages/cli-web/settings-layout.md`.
Reuse its layout, labels and interaction patterns with the current Web tokens;
replace its `web.*` management bridge with the existing protocol v3 owners, not
a second settings store or a compatibility implementation of the old protocol.

#### Navigation and layout

Settings occupies the full shell instead of retaining the chat sidebar. On wide
screens, a 256 px navigation groups the categories beside independently scrolling page
content. On compact screens, `/settings` lists categories and each page has one
sticky parent/back bar. Back returns to chat without losing the selected Session.
Adding a provider, the custom-provider form and a provider's detail are pages
under the provider list, each with its own route and a back control. The add
page lists the providers to chat with; a service whose every model only serves
media operations (`modalityCapabilities`: images, video, voice, music) folds
under its own heading after them, open while searching. Unsaved
changes require confirmation when leaving. English and Chinese labels follow the
existing locale choice.

As in Claude Code's settings, the pages and the browser's preferences are
declarations in `features/settings/registry.ts`: each page with its icon, whether
it works without the service, and search keywords; each preference row with its
page, label, description, control (switch, segmented buttons or drop-down), where it
applies and how it reads and writes its store. Appearance and General render
their rows from it. A search field heads the category navigation (⌘F focuses it):
it finds rows, then pages, by their words in either language; ↑ and ↓ choose,
Enter opens the page, and a row opened this way scrolls into view and flashes.
Host-backed pages are found by their names and keywords.

Forms use the shared page-content width and control size ladder. Action buttons
fit their labels with horizontal padding rather than stretching with a grid;
action groups wrap on narrow screens. Checkbox labels stay beside their controls.
Save actions follow all fields they submit, including model preferences. Provider
list and add-page searches are independent; the custom-provider page returns to
the picker, confirming before discarding a changed draft. Dialog close buttons
remain square at the top right.

As in Claude Code, what is installed (plugins, skills, skill packages and the
installations made from a source) is listed as rows in a panel: a name, its state
and source on a second line, an on/off switch and a ⋯ menu for the other actions.
Installing opens a dialog rather than a form on the page. Plugins that ship with
Lacus fold under their own heading, and skills are grouped by where they were
found (personal, project, plugin). A choice that is the setting itself, a switch,
a drop-down or a row of buttons (model-request recording, the Agent and Modality
defaults), applies when made, as in Claude Code's and macOS settings; a failed
write shows why and puts the choice back, and the Agent defaults reload what is
stored, since a stale version would refuse every later choice. Typed values (addresses, keys, webhooks,
command rules, memory text) and the choices that share their form are saved
together with that form's Save. Confirmations use the page's own
dialog, never `window.confirm`: the desktop shell's dialog plugin replaces it with
an asynchronous call, so a synchronous check would always proceed.

Loading and failure states, including retry actions, remain inside the active
dialog rather than behind it. Error banners wrap long server messages without
widening the page. Account refresh retains the last successful usage and referral
display while loading or on failure; changing identity or signing out clears it.

During a connection loss, host-backed forms are disabled while navigation and
browser-owned appearance settings remain available. Provider pages show the
reconnection status at the top and keep their back control available.
Reconnection reloads the current page unless it would replace an unsaved draft or
active MCP editor/authorization. Interrupted writes retain their error and draft;
they are not replayed automatically. Login status polling resumes with the same
authorization attempt rather than starting another login.

```text
┌──────────────────────┬────────────────────────────────────────────┐
│ ← Back               │ Providers                    [+ Add]       │
│ [Search settings   ] │                                            │
│ Account              │ ┌────────────────────────────────────────┐ │
│ Appearance           │ │ OpenAI Codex       OAuth     Connected │ │
│ General              │ │ Custom provider    API key   3 models  │ │
│ Agent defaults       │ │                                        │ │
│ Providers          ● │ └────────────────────────────────────────┘ │
│ Modality             │                                            │
│ MCP                  │ Provider detail is its own page:           │
│ Plugins              │ connection / login / models / preferences  │
│ Skills               │                                            │
│ Permissions          │                                            │
│ Archived sessions    │                                            │
│ Diagnostics          │                                            │
└──────────────────────┴────────────────────────────────────────────┘
```

Keep the reference category order and align the functional scope with the legacy
CLI Web. Missing host capabilities require owner implementations, not permanent
placeholder pages. Actual runtime unavailability is shown as an actionable error,
never as a successful empty list or save.
Session-specific model, effort and approval decisions stay in chat. Browser theme,
text size and the default transcript view remain browser-owned, as do General's
keep-awake and auto-archive switches and the auto-compact window of new Sessions (§4.8); persistent host defaults use their existing
Settings owner. Do not expose a generic configuration-file or JSON editor.

#### Account, Provider and model priorities

| Surface | Existing owner and required behavior |
| --- | --- |
| Lacus account | `account.providers`, `account.status` and `account.usage` supply sign-in state, identity, plan and usage. The panel offers refresh and confirmed sign-out. The title uses the provider's display name or the localized sign-in label. Show the current provider's error, or the first managed provider error if discovery failed |
| Sign-in | Follow the provider's declared `account.login.*` methods for browser or device sign-in. Show pending status, expiration and cancellation, with manual callback completion for browser flows. Omit `directory` unless configured. The App Server treats an omitted value as an empty string |
| Device login | `lacus-account` provides a login page with the user code filled in. Show its `verificationUriComplete` as a QR code beside the user code and offer open and copy. WeChat codes (`weixin.qq.com`) are scan-only |
| Provider management | `provider.management` is the edit snapshot, including drivers, actions and record version; list configured providers, offer known providers and custom creation, edit connection fields, enable/disable, refresh and confirmed deletion |
| Models | Existing `provider.models.*` and `provider.preferences.update`: search, enable/disable, create, edit, reset and delete where declared, and restore a deleted default model from the deleted models listed below them (`removedModels`, through `provider.models.reset`); expose supported limits, endpoint, reasoning and service-tier preferences without inventing defaults |
| Other OAuth providers | Follow the returned account namespace and declared login methods; reuse the existing Codex/Grok account owners rather than treating their credentials as static API keys |
| Chat integration | After a successful account, Provider or model mutation, reload authoritative discovery and reconcile the picker; preserve existing Session model-selection semantics |

Provider writes use the snapshot's expected version and the owner's field-operation
contract ([Provider management](appserver/provider-management.md)); a conflict
preserves the form and offers reload. Partial list failures retain healthy entries.
Render unavailable actions and reasons from owner data rather than guessing from
Provider names. A missing account build is an explicit unavailable state, not an
empty account or a request for users to enter private OAuth client IDs.

Account parity includes referral links and reward information, usage-reset credit
batches and confirmed application of those credits, and issuer-owned subscription
and pricing links. The account owner must supply typed projections and operations
for these features; the browser never calls the issuer directly. An unavailable
optional account feature must not prevent identity or usage from loading.

| Other settings category | Required legacy functionality |
| --- | --- |
| Appearance | Language, system/light/dark theme and text size, applied immediately |
| Agent defaults | Persisted model and supported execution defaults; no accidental mutation of an active Session. The reply language, the `reply-language` source through `settings.view` and `settings.edit`: "Same as my messages" or one of the interface locales, named in itself, for the Sessions started afterwards ([PromptSources §3](plugins/PromptSources.md#3-the-agent-prompt-language-state-source)). The output style, the `output-style` source the same way: Default, Explanatory, Learning or one of the user's own from Output styles, listed under Your styles, each with a line on what it changes, for the Sessions started afterwards, and a link that opens Output styles; a choice of the user's own that is gone says so, and replies follow the default ([PromptSources §3.1](plugins/PromptSources.md#31-the-output-style-source)) |
| Subagents | The agents the user defined for kinds of work, the `agents` source through `settings.view` and `settings.edit`: a list with each one's description, tools and model; a dialog that creates or edits one — a name of lowercase hyphen-joined words, a description of when to use it, instructions, all tools, the read-only ones (`read`, `glob`, `grep`) or the tools named, and a model or the subagent model policy's choice — refusing a name another agent has; and a confirmed delete. Sessions started afterwards know them ([Collaboration §9](plugins/Collaboration.md#9-agents-the-operator-defined)). After Your subagents, the page lists read only the agent files of `~/.claude/agents` from `agents.files` — the folder, each one's name, description and tools, a note on one that a subagent of the user's with the same name replaces, and the files it could not use — and then the plugin subagents from `agents.plugins`, with each one's name, description and tools |
| Output styles | How the agent writes to the user, as Claude Code's output styles, the `output-style` and `output-styles` sources through `settings.view` and `settings.edit`: the built-in styles and the user's own as one choice of radio rows, each with its description or the start of its instructions, written as soon as it is chosen; a dialog that writes or edits one of the user's own — a name, a description shown when choosing, which may be left out, and the instructions, where a whole Claude Code style file pasted in fills the name and description from its front matter and keeps the rest as the instructions — refusing a name another style has and, when asked, choosing it once saved; editing the style in use keeps it chosen under a new name, and a confirmed delete returns the choice to the default when the style was in use. A choice that names a style that is gone says so. Sessions started afterwards write in the chosen style ([PromptSources §3.1](plugins/PromptSources.md#31-the-output-style-source)) |
| Modality | Operation defaults for image generation, editing, enhancement and understanding from `modality.capabilities`, written with `modality.configure` and its snapshot revision; understanding's Session consumer is a requirement on Agent/Prompt |
| MCP | List, add/edit transports, enable/disable, test, authentication/sign-out, confirmed removal and user↔project scope migration; secret fields stay omitted from edits and a move never writes them into `.mcp.json` |
| Hooks | The handlers of every hook source through `hooks.catalog` for the workspace the user picks (most recent first): the user's, each with its moment, tool matcher, command, timeout, failure mode and state, opened to edit and deleted after a confirmation; the project's `.lacus/hooks.json` read-only with its enable switch, which asks before it turns on; and the plugins'. A dialog adds or edits a command handler (moment, tool matcher for tool moments, command, timeout, carry on or block on failure, background); Edit JSON replaces the user document, taking Claude Code's `hooks` object alone and naming the field where a document goes wrong; a switch sets `disableAllHooks`. Writes go through `hooks.save` and `hooks.set_enabled` with the revisions the page read ([Hooks A.7](plugins/Hooks.md#a7-management-methods)) |
| Plugins | List, enable/disable, installation/update/removal and the owner's typed settings surfaces |
| Skills | List, enable/disable, source installation, update and confirmed removal |
| Web search | The `web` source's search service, its endpoint and the proxy through `settings.view` and `settings.edit`: the API key and the proxy are write-only, shown only as set, kept when left empty and removed only when asked |
| Memory | The `memory` source's switch through `settings.view` and `settings.edit`; the user's memories and those of one project, chosen among the workspaces and starting with the one of the Session last open, from `memory.list`; a memory opens in a dialog to read or edit its description, type and content (`memory.read`, `memory.write`); deleting one and clearing all (`memory.delete`, `memory.clear`) are confirmed first ([Memory](plugins/Memory.md)) |
| Computer use | The `computer` source through `settings.view` and `settings.edit`: the on/off switch and the allowed apps, each removable; the macOS Accessibility and Screen Recording permissions from `computer.status`, each with a button that calls `computer.request` ([Computer](plugins/Computer.md)) |
| GitLab | The `gitlab` source through `settings.view` and `settings.edit` (§4.5): the instance's address and the write-only token, shown only as set and kept when left empty while the address stays on the same origin; another origin, or an empty address, removes it |
| Notifications | The `notifications` source through `settings.view` and `settings.edit`: a switch, the webhook and, for Feishu and DingTalk, the signing secret for each of the WeCom, Feishu and DingTalk group bots, both write-only (shown only as set, kept when left empty, removed only when asked); the events to push; the page's language for the messages; a test message for each saved bot through `notifications.test` ([Notifications](plugins/Notifications.md)) |
| Permissions | The default execution/network settings as the TUI's single [Process isolation](host-platform-isolation.md#process-isolation) choice (Off, Sandboxed · No network, Sandboxed · Network allowed), written when chosen and confirmed first when the boundary widens; and user-scope command-rule management (exact/prefix allow/deny; project scope, patterns and per-rule ask are rejected, [§10.1](appserver/permission-command-rules.md#101-legacy-rule-kinds)), confirmed before saving an Allow rule. The isolation row reads `host.execution.backend` and shows the owner's sandbox-backend reason when the host has none; the browser never infers the platform |
| Archived sessions | `session.archive` commits the classification before the sidebar refreshes; `session.catalog {archived:true}` searches archived rows, restore clears the classification, and permanent deletion keeps its confirmation. Older servers without archive support display saved history. |
| Storage | What Lacus keeps on this computer and the cleanup of its worktrees and of the folders deleted chats left, through `storage.*` (§4.25) |
| Diagnostics | Safe version, protocol, connection and metadata with refresh, the model-request recording switch, and the start-up rule for process logs instead of a log-mode control ([logging controls](#diagnostics-the-legacy-logging-controls)) |

Use the current owner's semantics when old terminology no longer describes the
system, and document the mapping. Reuse existing Settings, MCP, PluginManager,
Skills and Session owners rather than adding parallel browser-only state.

#### Permissions: legacy rule kinds

The legacy CLI Web's Permissions page also offered project/workspace scope,
wildcard or regular expression matching and an `ask` decision. The
[command-rule design](appserver/permission-command-rules.md#101-legacy-rule-kinds)
rejects all three; this page shows the owner's one list and no placeholder for
them.

| Legacy surface | Current contract | On this page |
| --- | --- | --- |
| Project or workspace scope | One user-scope `permission` source; a project file is not read | No scope selector; the page says the rules are user-level and apply to every Session |
| Wildcard, glob or regular expression | Word-wise `exact`/`prefix`; `*` is a literal word; deny wins regardless of specificity | No pattern field, preview or parser; the form says matching is by words |
| `ask` decision, including `defaultAction` | `allow` or `deny`; an unmatched command follows the Session preset, and asking is the preset's decision alone ([ADR 018](../adr/018-permission-is-the-preset.md)) | No Ask choice in the rule row; the preset is the only tool-approval control |

**Known losses and replacements.** Per-workspace lists and pattern shortcuts are
gone with replacements: one user list and exact or prefix rules. Asking for one
command under a preset that otherwise runs is also gone, and after
[ADR 018](../adr/018-permission-is-the-preset.md) it has no replacement: asking is
the preset's decision alone. Nothing is browser-only: the page reads and writes
`permission.rules`/`permission.set_rules` at the Settings revision, reports a
conflict without retrying, and keeps no rule it has not saved.

#### MCP scope migration

The MCP detail offers “Move to project” and “Move to user” with a confirmation
that names the source and destination. The action sends `mcp.move` with the id,
both scopes, `cwd` for the project side and both source revisions from
`mcp.catalog`; it is not offered for a plugin entry or when `mcp.move` is not
advertised. Into project, the confirmation says that withheld values stay in the
user's local Lacus configuration, the workspace file receives only the public
configuration, and the entry starts disabled. Into user, it says the entry keeps
its current enabled state. If a higher-precedence source holds the same id, the
confirmation states that the moved entry will be shadowed until that entry is
removed.

After a move the page reloads the catalog and opens the destination entry. When
`mcp.configuration` reports `secretsInUserScope`, the withheld editors (`args`,
environment, headers, bearer, URL and the metadata URL) are disabled with the
reason that they are edited in user scope; `mcp.save` is not offered, and
non-secret fields save through `mcp.update`. The page offers “Move to user to
edit” as the one-step action for a withheld field: it calls `mcp.move` from
project to user with the current revisions, then the entry is fully editable; the
same action is offered when `mcp_credentials_are_user_scoped` answers. On
`mcp_move_conflict` or `mcp_settings_conflict` the page keeps the form and
rereads. On `mcp_move_partial` it follows the direction's recovery: into project
remove the destination and retry, into user remove the project source; it never
removes the source while the destination may be incomplete, and it never resends
the move blindly because the destination id would answer `mcp_move_conflict`.

```text
┌ MCP · github ────────────────────────────────────────────┐
│ Source: user                                             │
│ [Move to project…]  [Remove]                             │
│ Withheld values stay in your local Lacus configuration;    │
│ the workspace file gets only the public configuration.   │
│ The entry starts disabled.                               │
└──────────────────────────────────────────────────────────┘
```

Only `mcp.move` is added to the MCP page's admitted methods; no secret value is
read from the owner or stored in the browser.

#### Diagnostics: the legacy logging controls

The legacy CLI Web's Diagnostics page carried a daemon log mode
(`web.debug_logging`, `off`/`on`/`auto`), a trace archive location and the
diagnostics metadata cards. This repository has no equivalent for the mode, the
trace location or trace-archive creation and keeps the metadata cards, so this
section fixes what replaces each legacy surface. The metadata cards stay a
read-only projection: server version, protocol version, instance, connection
phase, `daemon.ping` Session and connection counts, round-trip latency and the
advertised methods. No read returns a credential, token, header, request body or
host file path.

| Legacy surface | Current contract | On this page |
| --- | --- | --- |
| Diagnostics metadata | `hello` and `daemon.ping` fields listed above | Kept |
| `off` | No `RUST_LOG`: the daemon keeps errors only ([ADR 005](../adr/005-observability.md) D1) | The default; nothing to set |
| `on` | A `RUST_LOG` directive string read when the daemon starts; not run-time state (D1) | The start-up rule and its steps; no control |
| `auto` | None: no daemon-side rule raises its own logging | Deliberately absent, below |
| Trace archive location | Removed with the diagnostics channel ([ADR 005](../adr/005-observability.md) D2, D5) | `lacus export` and `daemon.log` named as the read paths |
| Component and subscription records | Not restored (D2, D4); a failed assembly is `session_build_failed`, and `xtask graph` shows the assembled services | Not shown |
| Effective log filter | The daemon does not report it | Not shown |

**User-visible change.** Compared with the legacy page, the Diagnostics page
keeps the metadata cards and the recording switch, has no log-mode control and
no trace location, and its process-log card states the rule and the two
commands. Nothing outside this page changes.

**No process-log mode control.** Process logging is the host's output layer
(ADR 005 D1): the App Server installs one `tracing` subscriber from `RUST_LOG`
when it starts, and D4 keeps one subscriber for the process rather than one per
Session. A mode control would add a process owner that reconfigures that
subscriber, a stored document, a management namespace, an admission row in the
settings allowlist, and a precedence rule against `RUST_LOG`, to produce output
that stays process-wide and describes work after it happened. The Web entry also
cannot stop or restart the daemon
([admission](#admission-and-sensitive-data)), so a stored mode could not take
effect from this page.

| Alternative | Why it is not chosen |
| --- | --- |
| Run-time mode: management method, reloadable filter, stored setting | A new observation control outside ADR 005 D1/D4; needs its own authority, admission, failure and persistence rules, and still cannot attribute process-wide output to the Session being diagnosed |
| Stored preference applied at the next start | Under native storage the document lives in the store, so the mode would have to be read before a subscriber exists, and store startup could not be logged at the mode's level; `RUST_LOG` would also need a precedence rule, and the effect still waits for a restart |
| `--log LEVEL` forwarded to the spawned daemon | Duplicates `RUST_LOG`, which the spawned daemon already inherits from the CLI's environment, and needs its own grammar and precedence |
| Restore the trace archive or show a trace location | ADR 005 removed the channel and the archive; a direction change is a new ADR, and the Timeline export already reads complete runs |

**What a user loses.** No process-log switch in any client, no `auto` rule (the
legacy rule is not in this repository, so it is dropped rather than
reconstructed), and no archive to point at. Raising process logging takes
`lacus daemon stop` and a new start from a terminal with the filter set
(`RUST_LOG=debug lacus`); `daemon.log` appends across starts, so a diagnosis
keeps the earlier evidence in one file. The complete record of what a run
committed is `lacus export SESSION_ID`
([Timeline export](appserver/timeline-export.md)), and the model-request
recording switch on the same page is the record of model wire exchanges
([ADR 016](../adr/016-model-request-log.md)); that switch stays user scope,
so project content cannot enable it. The page keeps the three as separate cards:
the recording switch is not a process-log mode, and no card presents one as the
other.

**Compatibility.** Existing configuration needs no migration: this server serves
no `web` namespace, so any caller of `web.debug_logging.set` gets
`unknown_method` and changes nothing.
`RUST_LOG` and `daemon.log` keep their behavior, and this decision stores
nothing: no format, revision or protocol change and no new error. The page adds
no read or write beyond the ones above, so its only write remains the recording
switch's `settings.update` with the read revision and its existing conflict
error.

**Verification.** No automated test: the decision changes no method, stored
document or emitted behavior. The page verifies by rendering with a disposable
home that the metadata, the recording switch and the start-up note appear and
that no mode control or trace location is offered. A later proposal that does
add a run-time control must first name its owner, levels, persistence,
authority and failure behavior, and then add disposable-home flows for the
emitted log lines, the off/on boundary, restart persistence, rejection of
project-origin input and safe reads, plus rendered Web verification. This adds
no part, event, service, configuration or stored document; §7 applies unchanged
and no requirement is raised to a mechanism owner.

#### Modality defaults

The current page writes Provider model capability declarations through
`provider.models.edit`; that is not a runtime default. The page is replaced by
the owner contract; Provider records, model descriptors, Agent defaults, chat
model selection and Session behavior are unchanged.

The page renders one row per operation the owner reports for the `image`
category — `generate`, `edit`, `enhance` and `understand`. It offers the owner's
`options`, an Automatic choice when no default is pinned, and shows `effective`
so automatic resolution is visible. Options carry ids only; the page joins
display names from its existing Provider list or catalog reads by
`{providerId, modelId}` and shows an id when no name is available. An unavailable
default stays selected with its reason; the page never replaces it with another
model. Choosing an option sends `modality.configure` for that operation at once,
using the revision from the previous reply; a failure shows why and puts the
choice back, and a `modality_conflict` reloads the owner's snapshot and asks for
the choice again. A stale page reloads after any Provider or model mutation made
in the Web session. A missing
owner method or an unavailable category is an actionable error, not an empty
success. In the product build no adapter exists, so `generate`, `edit` and
`enhance` show the owner's `adapter` reason and their defaults cannot be set;
`understand` resolves and displays its default. The page does not edit Provider
model capability declarations; those are Provider metadata, not a routing
default.

That page is currently the only Web editor of Provider's `modalityCapabilities`,
and it declares `image.generate` only. The replacement needs no new declaration
surface: an image operation's options are the models an available adapter
serves, an adapter's `operations` decides that, and understanding needs
Provider's `vision` capability, which the Provider model editor already edits.
After the replacement no Web surface declares `image.generate` or `image.edit`;
Provider's catalog, probe results and `provider.catalog` output are unchanged.

Image understanding is a Modality row, but its default has no runtime consumer
yet: the Session image-understanding path must read it through the Agent/Prompt
requirement in [Modality §9.4](plugins/Modality.md#94-session-image-understanding-consumer).
Until that lands the page resolves and displays the default and labels it as not
yet applied; it must not claim that the Session's image understanding already
uses it. Agent defaults remains the Session model selector, not the
understanding default.

```text
┌ Modality ────────────────────────────────────────────────┐
│ Image generation   [Automatic — currently P / M      ▾]  │
│ Image editing      [P / M                             ▾] │
│ Image enhancement  [P / M — no adapter in this build  ▾] │
│ Image understanding[P / M — not yet applied           ▾] │
│ reasons: no adapter in this build                        │
└──────────────────────────────────────────────────────────┘
```

#### Admission and sensitive data

Replace the read-only exception with an explicit, reviewed method allowlist for
the settings surfaces above and each supported additional category. Do not expose
whole management namespaces. Daemon shutdown, Web-entry management, UI-host
control and arbitrary file access remain unavailable. Unauthenticated and bare
WebSocket clients gain no management access. Advertised methods must use the same
filter as dispatch so the UI cannot mistake a blocked method for an available one.
Only `modality.capabilities` and `modality.configure` are admitted from the
`modality` namespace; task and realtime methods remain unavailable. `computer.status`
and `computer.request` are the `computer` namespace's only methods, and `notifications.test`
is the `notifications` namespace's only one. All five
`memory.*` methods are admitted: they reach only the memory store. Both `browser.*`
methods are admitted: they reach only the Sessions' own headless browsers (§4.23).
All three `hooks.*` methods are admitted: they read the hook documents and write
only the user's document and project enablement, as the native `/hooks` panel
does ([Hooks A.7](plugins/Hooks.md#a7-management-methods)).
All three `storage.*` methods are admitted: they measure the product home and remove
only folders directly under its `worktrees` groups and its `scratch` directory (§4.25).

Audit every added read for secret-bearing fields before enabling it. Return only
owner-provided safe projections; any missing safe projection is a requirement for
that owner. API keys and secret headers are write-only password inputs, never
prefilled from storage. Tokens, PKCE verifiers and OAuth state stay on the host;
callback input and submitted keys stay in transient form memory and are cleared
after completion or cancellation. Never store them in browser persistence, route
URLs, logs, diagnostics or toast messages. Reconnect never resubmits a mutation.

Browser OAuth must also work when the browser is on a different machine from the
CLI: opening authorization happens in that browser, and manual completion reaches
the existing host attempt that validates the callback. Do not depend exclusively
on a callback listener on the CLI machine. Leaving a login flow explicitly cancels
its pending attempt; a terminal attempt cannot reopen after a late status reply.

#### Verification and ablation

Exercise authenticated Web dispatch and its negative controls through the real
App Server with a disposable home. Verify browser and device login against local
account fixtures, cancellation/expiry, safe account replies, Provider lifecycle,
version conflicts, model edits and chat-picker refresh. Render wide and compact
settings, Provider pages and login/error states, and inspect screenshots. Check
that reads and browser persistence contain no supplied fixture credentials.

Keep business validation, persistence and credential handling in their existing
owners. No new plugin, catalog, event format or generic form framework is needed;
shared login presentation serves account and Provider pages. Additional helpers
must justify a responsibility beyond translating an already typed owner reply.

### 4.4 Terminals

The detail panel's Terminal tab runs the operator's interactive shells in the Session's workspace, one tab each, as an editor's integrated terminal does; a dev server the preview pane starts (§4.9) runs in a terminal too. The App Server process owns them (the `Terminals` process row), so a terminal outlives page reloads, a closed panel and the Session's idle unload; unloading the plugin ends every one. They belong to the operator: no sandbox applies to what runs in them, and no approval or Permission preset applies to what the operator types. The model reads them through its Session's `terminal` tool and starts a command in a new one with its `terminal_run` tool, which Permission admits as it admits `exec` (below).

| Method | Params → reply |
| --- | --- |
| `terminal.open` | `{owner, cwd, cols, rows, command?, title?}` → `{terminalId, cwd, title}`: the service environment's `$SHELL` (else zsh, bash or sh) as a login shell under a PTY in `cwd`, an existing absolute directory. Its environment is the service's with `TERM=xterm-256color`, `COLORTERM=truecolor` and, when no locale is set, `LANG=en_US.UTF-8`. `owner` groups terminals; the Web workspace passes the Session id. `command`, a program and its arguments, runs in place of the interactive shell: the login shell starts it with `exec "$0" "$@"` (Windows: `cmd.exe /C`), so it sees the operator's environment and the terminal exits with it. A login shell that is not a POSIX shell, such as fish or nushell, cannot run that line, so zsh, else bash, else sh starts the command instead, also as a login shell. `title` (1–100 characters) replaces the default title, the program's or the shell's name |
| `terminal.list` | `{owner}` → `{terminals: [{terminalId, cwd, title, exited, command?}]}` in opening order |
| `terminal.read` | `{terminalId, cursor, waitMs?}` → `{data, cursor, reset, exited, exitCode?}`: the output after byte `cursor`, waiting up to `waitMs` (25 s at most) for some. A terminal keeps its last 256 KiB; `reset` says output before the reply was dropped. `data` never ends inside a UTF-8 sequence. `exited` once the shell exited and its output ended |
| `terminal.write` | `{terminalId, data}` → `{}`: keystrokes and pastes |
| `terminal.resize` | `{terminalId, cols, rows}` → `{}`: 2–1,000 columns and 1–1,000 rows |
| `terminal.close` | `{terminalId}` → `{}`: ends the shell's process group |

Errors: `terminal_unknown` for an id that is not open, `terminal_limit` beyond 32 open terminals, `terminal_failed` when the PTY cannot start or take input, `invalid_params` for a bad `cwd`, size, `command` or `title`.

#### The `terminal` tool

The `Terminals` process row registers a Session part, `Terminal`, that gives the model a read-only `terminal` tool over the terminals its Session owns (`owner` is the Session id): the model looks at an error the operator just saw, at whether a command they ran passed, or at what a dev server the preview started printed. Its risk is `read_filesystem`, so every preset admits it.

| Action | Input → result |
| --- | --- |
| `list` | → each terminal's title, id, command, folder and whether it still runs, oldest first, and which one the operator typed in last |
| `read` | `{terminal?, lines?, waitMs?}` → a terminal's last `lines` lines (200 by default, at most 1,000) as plain text. `terminal` is an id or a title; without it, the terminal the operator typed in last (each `terminal.write` counts), else the newest. `waitMs` (at most 25 s) first waits for output after the call, then until the terminal has printed nothing for 0.5 s |

The text replays the output the terminal keeps the way the terminal draws it: each part at the size the terminal had when it was printed (the terminal keeps each `terminal.resize` with its output), a line the terminal wrapped at its right margin comes back as one line, carriage returns, backspaces, cursor moves, erasures and inserted or deleted rows act on the rows printed so far, absolute rows count from the last rows that fill the terminal's height, a full clear (`ESC [2J`, `ESC [3J`, `ESC c`) starts the text over, and what a full-screen program draws on the alternate screen is left out, with a note while one is open. Colors, titles, hyperlinks and other sequences are dropped. Secrets in the output and in a terminal's title, command line and folder are hidden as in text sent off this computer (`secret_mask::hide_secrets`), and a read returns its last 40,000 bytes at most. A read also notes when it waited without new output, when output before its lines is no longer kept (a terminal keeps 256 KiB), and the Session's other terminals. The model runs a command whose output it needs with `exec`, and one the operator should see and keep, such as a dev server, with `terminal_run` (below). A reply links a terminal as `[title](#terminal/ID)`; clicking the link shows that terminal in the Terminal tab, or the tab as it was with a note when the terminal is closed. The `show_pane` tool (§4.21) shows one the same way.

#### The `terminal_run` tool

The same part gives the model `terminal_run`, as Claude Code's `run_in_terminal` and `stop_terminal_tab` do: it starts a command that keeps running and that the operator should see or use, such as a dev server, a watcher or a REPL, in a new terminal of its Session, and stops or closes the Session's terminals. A Collaboration member Session has no `terminal_run`, since no one sees its terminals.

| Action | Input → result |
| --- | --- |
| `run` | `{command, cwd?, title?, waitMs?}` → the first output, as a `terminal` read gives it, with the new terminal's id and link. The terminal is an interactive login shell, as `terminal.open` starts one (80 × 24, as the tab opens its own, until the tab fits it), in `cwd`, which resolves as `exec`'s does (`~`, relative to the Session's directory, `.` and `..`) and must be an existing directory. Once the shell has printed its prompt and paused for 0.3 s (5 s at most), the command is typed into it with Enter, so the terminal stays open after the command ends and the operator can type in it; that typing does not count as the operator's (`terminal.write`). `command` is one line of at most 4,000 characters; `title` (100 characters at most) defaults to the command, cut to 40. `waitMs` (5 s by default, 25 s at most) waits for output until the terminal has printed nothing for 1.5 s. The result's `structuredContent` is `{action, terminalId, title, cwd}`, and it declares a `commandRun` effect without an exit status. A call cancelled before the command is typed closes the terminal |
| `stop` | `{terminal, waitMs?}` → Ctrl+C typed into the terminal, which an id or a title names, then its last lines after `waitMs` (1 s by default) and a pause of 0.5 s; nothing is typed into a terminal that has exited |
| `close` | `{terminal}` → `terminal.close` on it, which ends whatever runs in it |

Its risk is `execute_process`, so Permission admits `run` as it admits `exec`, by the preset, `allowedTools` and the command rules, which read `command` (an approval of `run` offers "always allow" for a simple command, as `exec`'s does), and the auto preset's review reads `command` and `cwd`, the Session's directory by default. `stop` and `close` carry no command, so the preset alone decides them. The approval card and the timeline show a `run` as a command, with `$ command` and its `cwd`; the card of a `stop` or a `close` names the terminal by its title and folder. When a `run` completes, the frontend lists the Session's terminals again and shows the new one in the Terminal tab without taking the keyboard, as `show_pane` shows one; a `close` drops the terminal from the tab.

The frontend draws each terminal with xterm.js, loaded only once the tab is shown. A tab replays from cursor 0, then long-polls `terminal.read` and sends `terminal.write` in order; it refits to its size and follows the light and dark theme. Showing the tab for a Session without terminals opens one; closing the last tab leaves it empty. Ctrl+` (also ⌘J in the macOS desktop app) shows or hides the tab (§4.10).

```text
[Changes] [Plan] [Background tasks] [Terminal] [Lines]   ⤢ ×
[zsh 1 ×] [zsh 2 ×]                                       +
~/project % npm test
…
```

### 4.5 Git

The Web workspace shows where a Session's directory stands in Git and can start a Session in a worktree of its own, as Claude Code's desktop app does. The App Server process answers through the `git.*` management methods (the `GitWorkspace` process row), which run `git` and the GitHub CLI `gh` with the service's environment; a repository on the GitLab instance in Settings is asked through that instance's REST API v4 (GitLab below).

| Method | Params → reply |
| --- | --- |
| `git.inspect` | `{paths}` (at most 200) → `{places: [{path, root?, main?, branch?}]}`: for each directory the worktree containing it (`root`), the repository's main worktree (`main`) and the checked-out branch; `root` is absent outside a repository and `branch` on a detached HEAD |
| `git.status` | `{cwd}` → `{root, main, branch?, upstream?, ahead, behind, changed, managed}`: the branch against its upstream, the entries `git status` lists (untracked included) and whether the Web workspace created this worktree |
| `git.pr` | `{cwd}` → `{available: true, provider, pullRequest}` with the current branch's pull request (`{number, title, state, draft, url, base, head, review?, checks: [{name, state, url?}]}`) or `null`; `{available: false, provider, reason, message}` when the folder no longer exists (`folder_missing`), `gh` is missing (`gh_missing`), signed out (`gh_auth`), the repository has no GitHub remote (`no_github_remote`), GitLab refuses the token or has none for a private project (`gitlab_auth`), GitLab cannot find the project (`gitlab_project`) or the request failed (`failed`). `provider` is `github`, or `gitlab` for a GitLab merge request in the same shape. A check's `state` is `success`, `failure`, `pending`, `skipped` or `neutral` |
| `git.pr.logs` | `{cwd}` → `{logs: [{name, url?, log, error?}]}`: for a repository on the GitLab instance, the last 80 lines (at most 6,000 bytes) of the log of each failed job, at most 5, in the head pipeline of the branch's merge request, as plain text. Other repositories fail `gitlab_unconfigured`; GitLab's refusals fail `gitlab_auth`, `gitlab_project` or `gitlab_failed` |
| `git.worktree.create` | `{cwd, branch}` → `{path, branch}`: a linked worktree on a new branch from the HEAD of `cwd`'s worktree, at `<product home>/worktrees/<repository>-<hash>/<branch>`. A process without a product home fails `worktrees_unavailable` |
| `git.worktree.remove` | `{path}` → `{}`: removes a worktree created there; any other path fails `worktree_unmanaged`. Git refuses a worktree with uncommitted or untracked files; the branch stays |

Other errors: `git_not_repository`, `git_missing` and `git_failed` with Git's message; `invalid_params` for a bad branch name. A command that runs longer than 10 s (`gh`: 20 s) fails.

GitLab: the `gitlab` Settings source (user file `gitlab.json`, `{url?, token?}`) names one instance and a personal access token with the `read_api` scope; the token is `writeOnly` and `url` user-only, so neither the Web workspace nor the agent reads the token or redirects it. A directory's `origin` (`git remote get-url origin`) is on the instance when its host matches, and for an `http(s)` remote also its port, after which the instance's own path prefix is dropped; `ssh://` and scp-like `user@host:group/project.git` remotes match the host alone. Any other directory keeps the `gh` path. The branch's merge request is the open one, else the most recently updated, among those from the origin project's branch of that name (merge requests from forks are left out); its head pipeline's jobs (the first 100) are its checks: `failed` is `failure` unless allowed to fail, `canceled`, `manual` and allowed failures are `neutral`, and a job not finished is `pending`. Requests carry the token in the `PRIVATE-TOKEN` header, follow redirects only within the instance's origin, and give up after 20 s each (`git.pr` 40 s in all, `git.pr.logs` 80 s); a log is read to its end keeping the last 64 KiB, and its terminal escapes, section markers and overwritten progress lines are dropped.

| Surface | Behavior |
| --- | --- |
| New Session | In a repository, "New worktree" starts the Session in a worktree on a new branch, `lacus/<date>-<random>` unless the operator types one |
| Sidebar | A Session whose directory is the root of a linked worktree is listed under the main worktree's workspace with its branch; the page inspects each Session directory once per load |
| Header | The workspace (the main repository for a worktree) and the branch; the branch opens the Git tab |
| Git tab | Branch, upstream and its ahead/behind counts, uncommitted entries, and for a worktree its location and main repository. The pull request with its state, review decision and checks, read on opening, every 60 s while shown and after each run. Without one, "Create pull request" sends the main line a prompt to push the branch and open it, so the agent's approvals apply. While the pull request is open, "Fix" (shown once every check has finished and some failed) sends the main line a prompt naming the failed checks and asking the agent to read their logs with `gh`, fix them, and commit and push; the "Auto-fix CI failures" switch watches the Session (below). For GitLab the card reads "Merge request" with `!iid`, "Create merge request" asks the agent to push with GitLab's push options (`-o merge_request.create`), and "Fix" quotes the end of each failed job's log from `git.pr.logs`, since the agent has no token. For a worktree the Web workspace created, "Remove worktree and archive session" removes it after confirmation, archives the Session and opens a new one in the main repository |

### 4.6 Files

The Files tab shows the Session's workspace and its files beside the conversation, as Claude Code's desktop app does. The Session methods of WorkspaceTools read a file (`session.files.read`), list a folder (`session.files.list`), search the files' contents (`session.files.grep`) and save an edit (`session.files.save`) ([WorkspaceTools, File view](../architecture/rust-agent/plugins/WorkspaceTools.md#file-view)); a path outside the workspace or a directory is left to the link's other handling (Links in §4).

```text
[Tree] [notes.md] [main.rs ●] [lib.ts*]                               [Go to file]
 ws          [Collapse] [Refresh] │ src/lib.ts      [Wrap] [Edit] [Reload] [Open] [Finder] [Copy]
 ▾ src                           │  5
     lib.ts                      │  6  export function titles(items: Item[]): string[] {   ← lines a link named
   ▸ util                        │  7    return items.map((item) => item.title)     [Add to message]
   notes.md                      │
```

| Surface | Behavior |
| --- | --- |
| Tabs | One per open file, per Session. The Session's panes remember the paths and the tab shown, up to 20, and open them again when its file view is next shown after a reload; a file no longer there is left out. A link opens its file in the preview tab (italic), which the next link reuses; a double-click, or opening the file from Go to file, keeps it. A tab closes with its button or a middle click. Tabs with the same file name also show their folder |
| Tree | The workspace's folders and files, each folder read when first opened: dotfiles are listed, what ignore files leave out is not. A file opens in the preview tab and a double-click keeps it. A panel at least 600 px wide shows the tree beside the file, shown or hidden as this browser remembers; a narrower one shows it over the file until a file opens. With no file open the tree fills the tab. It is read again after each run and with Refresh |
| Context menu | A right click on a row of the tree, or on a file of the Changes tab, offers: open the file, add it to the Session's composer as the `@path` mention the picker inserts, open a folder in a new terminal (§4.4), copy its path or its path under the workspace, and in the macOS desktop app "Open with default app" and "Show in Finder" |
| Go to file | Searches the workspace with `session.files.search` and keeps the chosen file open. A query that starts with `?` searches the files' contents instead (`session.files.grep`, smart case): the lines found, grouped by file with the text marked, open their file at that line |
| Edit | An `editable` file can be edited in place: a text field lies over the numbered, highlighted lines, which follow the typing as plain text and are highlighted again when it pauses. Tab inserts the file's indent and Enter keeps the line's indent. Save or ⌘S writes the text with `session.files.save` over the revision the edit started from; the file keeps its BOM and CRLF line ends. A tab with unsaved changes is marked and never reused as the preview tab; closing it or leaving editing asks first; the changes last for the page load. When the file changed on disk meanwhile, seen on saving or when its tab is shown again, the edit stays and a banner offers to save anyway or discard it |
| Add to message | Lines selected in the file, read or being edited, are added to the Session's composer as a link to them and their text in a fence |
| Text | Numbered lines highlighted by the bundled Shiki grammars (a file over 256 KiB, or in another language, is plain), with the lines a link named marked and scrolled to the middle. Word wrap is on by default and remembered in this browser. A file over 2 MiB shows its beginning and says so; one that is not UTF-8 says some characters may be wrong |
| Preview | Markdown renders like a reply, its relative links resolving against its folder; SVG renders as an image. A preview is the default unless a link named lines; the toolbar switches to the source |
| Office files | A Word, Excel or PowerPoint file (`.docx`, `.xlsx`, `.pptx` and their macro and template kinds) shows the text `read` gives the model (`converted` names the kind), read-only under a note that says so; a Word document or a presentation previews as Markdown |
| Other files | An image shows, and a right click on it copies or saves it as a reply's picture does; another binary file says it cannot be shown here |
| Freshness | The shown file is read again when its tab is shown and after each run; the view changes only when its content does (its revision, else its size or modification time) |
| Toolbar | The path under the workspace, Reload, Copy path, and in the macOS desktop app "Open with default app" and "Show in Finder" through `open_workspace_path` |

### 4.7 Scheduled tasks

A scheduled task sends a prompt to a Session on a schedule, as Claude Code's desktop app does with its routines. The Scheduler process row owns the jobs and their runs ([Scheduler](plugins/Scheduler.md)); the Web entry admits its six management methods `schedule.list`, `schedule.save`, `schedule.delete`, `schedule.set_enabled`, `schedule.history` and `schedule.run_now` (A.3), with their replies and errors unchanged. A save from the page is a management save: the job's authority becomes the host's configured maximum, and a job without a policy runs read-only (§3.3).

```text
Sidebar: [New session] [Open workspace] [Scheduled tasks]
Scheduled tasks                                        [New task]
  Daily summary        Every day at 09:00 · Lacus · Next tomorrow 09:00   [on] [Run now] [⋯]
                       Completed today 09:00
```

| Surface | Behavior |
| --- | --- |
| Sidebar | "Scheduled tasks" opens the page where the entry admits `schedule.list` |
| List | Each job with its schedule in words, its workspace, its next window (or that it is paused, or why its schedule has none) and its latest run; read on opening, every 30 s and after each action |
| Actions | A switch pauses and resumes (`schedule.set_enabled`); "Run now" starts a run (`schedule.run_now`) of an enabled job, since the Scheduler skips one of a paused job, and says when the run is skipped; Edit, Run history and Delete are in the job's menu. Delete asks first and says that the Sessions its runs created go with it (Scheduler A.7) |
| Editor | Name, prompt, workspace (a known workspace, a typed path or, in the desktop app, the native folder picker), schedule, permission, model, Session mode and time limit, whether it catches up a time missed while the app was closed or the computer asleep (on by default; once, for the latest such time within 7 days, Scheduler A.4), and whether it is enabled. Schedules are every day, weekdays or one day of the week at a time (a cron line in the server's zone), every N minutes or hours (`every_minutes`), once at a local time (`at`), or a custom cron line. A cron line saved with its own `tz`, as the `schedule` tool may, keeps that zone through an edit of its time, days or line, and the editor and the list name it. Permission is read-only or edit the workspace: a save is capped at the host's default policy, workspace-write in Lacus, so higher presets are not offered, and a job the `schedule` tool saved with one keeps it on show until it is changed. A run's approval waits for the operator until the time limit, which the editor says: the Session reads as waiting on you in the sidebar from the directory's `pendingApprovals`, and the group bots say so when their approval notice is on ([Notifications](plugins/Notifications.md)). A model set on a job stays set, since a save cannot clear it. A new job starts in the workspace of the Session last shown, unless that Session has no folder |
| Run history | The job's last 50 runs (`schedule.history`) with their state, window or manual start, duration and detail; a catch-up (a run created more than 60 s after its window) says when it started; a run's Session opens in the chat page |

### 4.8 Transcript views and the desktop host

As Claude Code's desktop app does, the Web workspace lets the reader choose how much of the agent's work a transcript shows, opens a Session's folder in other applications, keeps the computer awake while a Session works, asks a Session to fix its pull request's failed checks, archives Sessions once their pull request is done and hides secrets in the transcript. These are preferences of the browser (`stores/preferences.ts`), not host settings.

```text
Session title            [Changes] [Terminal] [VS Code ▾] [⋯]
                                                  │         ├ Find in conversation ⌘F
                                                  │         └ Transcript view ⌃O: Normal ✓ / Thinking / Verbose
                                                  └ VS Code, WebStorm, Xcode / Terminal, iTerm / Finder / Copy path
```

| Surface | Behavior |
| --- | --- |
| Transcript view | Normal groups consecutive thinking and tool rows into one folded summary line ("Thought for 12s · Read 3 files, ran 1 command +12 −3": the time its thoughts took, its tool calls by kind, the lines its edits and writes changed, and how many calls failed), its chevron after the words. Opened, the group lists its steps one per row on a thin line that joins their icons; each step leads with an icon for its kind (a thought, a read, an edit, a command, a search, the web, a terminal, a delegation, a question, another tool), and a step under way spins in its place. A finished thought's row shows the first thing it says and how long it took, and opens on the whole thought; a tool call's row names its action and target, an edit with its `+N −N`. As in Claude Code, Thinking keeps the tool calls folded into such summaries and gives each thought a row of its own, open in full; Verbose gives every step a row and opens it, a tool call with its input and output. Thinking renders as Markdown in the row's muted tone, a step smaller than the reply. A thought under way counts its seconds from the start of its model request ("Thinking 8s") and, while its row is folded, shows the last three lines it has written under the row, newest at the bottom, the top fading once earlier lines are cut off; while a folded group works, the step under way shows beneath its summary: a thought as those lines, a tool call as its row. A command its `exec` call still waits on shows the last three lines of its output under its row, read with `session.exec.output` by the call's id one second after the last read settled, each line as a terminal leaves it after a carriage return; opened, the row adds the output so far below the command and follows its end while scrolled there. Under it, Move to background, or ⌃B on the Mac for every command the main line waits on, hands the command over as its wait running out would (`session.exec.background`): the call returns with the task and the model carries on; a member's commands stay. A command in the background keeps its last lines under its row, read by task id, until it ends; when the command ends, its result takes their place. Durations read in the interface's language ("4m 9s", "4 分 9 秒"), and a turn's footer shows how long the turn took beside when it ended. A row the reader opens or closes keeps that until the view changes. The header's ⋯ menu, or Ctrl+O in the active pane, changes one Session's view, remembered for the last 200 Sessions; Appearance sets the default, which "Make … the default" in the menu also sets. Lines in the detail panel follow their Session's view |
| Find in conversation | ⌘F, or the first item of the header's ⋯ menu, opens a find bar over the transcript's top right corner (`transcript/TimelineFindBar.vue`, `timeline-find.ts`, `find.ts`). A browser's own find sees only the rows on screen; this one searches the data of every loaded row: user messages, replies as their rendered text, thoughts, tool calls with their input, output and diffs, shell runs and error rows, so a match inside a folded group or step counts too. The bar counts the matches ("3/27", "No results" in red, "5000+" past its limit), matches case on request, and Enter and ⇧Enter in its field, or ⌘G and ⇧⌘G from anywhere in the pane, move between them. Going to a match opens the group, step or clipped user message that holds it, scrolls a step's inner panel to it, and folds again what it opened for the match before; what the reader opened or closed stays. Matches paint with the CSS Custom Highlight API, the current one in amber. A new search starts at the first match in view, text selected in the transcript seeds it, and while a reply streams the count grows and the current match stays. Esc in its field closes the bar; Esc pressed in the transcript or with nothing focused closes it before it would stop the run. Earlier history that is not loaded is not searched: the bar says so and loads all of it, keeping the reader's place |
| Open in | In the macOS desktop app the header opens the Session's folder in the application last chosen; its menu lists the known editors (VS Code, Cursor, Windsurf, Zed, Sublime Text, the JetBrains IDEs, Android Studio, Xcode), terminals (Terminal, iTerm, Ghostty, Warp) and Finder that Launch Services finds, with their icons, and copies the path. The native `installed_apps` and `open_in_app` commands answer only the workspace windows (the main one and Session windows) on the local workspace; `open_in_app` hands an existing absolute path to one of those applications with `open -b` |
| Keep awake | On by default in the desktop app (General). While a Session runs, and none waits on the operator for an approval, a question or a plan review, the native `keep_awake` command holds `caffeinate -i -w <pid>`: the computer does not idle-sleep, though the display may and closing the lid still sleeps it. A run the page did not start (a scheduled task's) shows only in the directory, which the page reads every minute while the setting is on |
| Quitting while Sessions run | Quitting Lacus stops its service, which ends the turns of the Sessions that run. The desktop app's Quit (⌘Q) and Restart Service ask first while any runs: the page reports the count with the native `quit_guard` command (an SSH host's page reports its host's count too, which Quit adds and which closing that host's window, stopping its service, asks about first), and the menu's own Quit item replaces the standard one, which macOS would carry out before the app could ask (the Dock's Quit and logging out still end it at once). A turn the service cut off reads "Interrupted: Lacus quit before this turn finished" (`turn/end` cancelled with `timeline closed`) or, after a crash, "Interrupted: Lacus restarted…" (a turn found unfinished on loading fails with `capability reloading`, which no longer shows as an error) instead of Stopped; on the line's latest turn it offers Continue, which sends `session.submit {retry: true}`. After a start, or a reconnect, the page asks the service rather than remembering what ran (quitting ends the turns while the page still listens): it reads the directory again, then the latest turn (`session.history {latestTurn: true}`) of the Sessions worked on since the last look, which browser storage keeps (the past week at first; at most 8, latest first; another window looking within 15 s takes it). Those cut off and not offered before (each kept as Session and `turn/end` sequence) are listed in a toast that stays until dismissed, whose Continue all carries on each one still where it stopped (one continued meanwhile is not run twice) |
| Menu bar item | On by default in the desktop app (General, "Show Lacus in the menu bar"), as Claude's "Show Claude in the menu bar". The main window reports, with the native `menu_bar_status` command, the Sessions waiting on the operator and the ones running, most recently active first, as the sidebar marks them; a member counts for its top-level leader. The item draws the app icon's mark as a template image (the sprout and the line under it fainter), wears a "!" while any Session waits, and shows beside it how many are in progress. Its menu lists up to 8 of each group under "Waiting on you", each saying what it waits for (an approval, an answer or a plan review), and "Running" (with All Sessions… past that), then New Session, Open Lacus and Quit Lacus, which asks first as ⌘Q does. Choosing a Session brings forward its own window when it has one, else shows it in the main window, even when that window was closed. While the item is on, the page reads the directory every minute even with its window hidden, and at once when another page changed it, so a task started from the quick entry box (§4.15) is listed as soon as its first message is sent |
| Auto-archive | Off by default (General). Every 5 minutes the page asks `git.pr` about the 30 most recently active Session directories on a branch, skipping one without a pull request for 30 minutes. Once a pull request this browser saw open, in a round or in the Git tab, is merged or closed, the Sessions in its directory are archived, unless the directory has uncommitted changes (they then stay) or one of them is running or shown (a later round tries again); after a merge, a worktree the workspace created is removed and Git keeps its branch. A pull request already closed when first seen is left alone. A GitLab merge request counts the same way. A toast reports each archive |
| CI auto-fix | Per Session, switched on in the Git tab and kept in browser storage. Every 2 minutes (20 s after the first switch) the page asks `git.pr` about each watched Session that is not running. Once every check of the open pull request has finished and some failed, the Session gets the same prompt as "Fix". The failed checks' links name the runs, so one set of failed runs is sent once, and a new push that fails again is sent again. A merged or closed pull request, or a Session that is gone, ends the watch. For a GitLab merge request the prompt quotes the failed jobs' log ends that `git.pr.logs` reads. A toast reports each prompt sent |
| Hide secrets in messages | On by default (Appearance). User messages, replies, thinking, tool inputs and outputs, error rows and the rail's message previews show keys, tokens, passwords and private keys masked by the [secret masking rule](plugins/Memory.md#6-secret-masking): a secret of 16 or more characters keeps its first 8, every other character becomes `*`. Copy actions and the message menu's copy still copy the original; text selected on the page copies as shown |
| Auto-compact window | Follows the model by default (General). With 128K, 256K or 512K chosen, each Session the new-Session page creates sends `session.model.update {startup: {autoCompactWindow}}` before its first message; the model stays. Compaction then starts once the context plus the room kept for the reply would pass that size. The server refuses a window larger than the model's own, and the page drops it, since the model's own window compacts earlier anyway. The composer's ring and `/status` show where compaction starts |

### 4.9 Preview

The Preview tab shows a dev server on this computer in a frame, as Claude Code's Preview pane does. The servers are the entries of the project's `.claude/launch.json`, the file Claude Code reads (`{configurations: [{name, runtimeExecutable, runtimeArgs?, port?, url?, cwd?}]}`), read with `session.files.read`; each starts in a terminal of the Session (`terminal.open` with `command` and `title`, §4.4), so its output also shows in the Terminal tab.

```text
[≡] [http://localhost:5173/                     ] [Reload] [Open] [Logs] [Stop]
┌──────────────────────────────────────────────────────────────────────────────┐
│ the dev server's page                                                        │
├──────────────────────────────────────────────────────────────────────────────┤
│ VITE v6 ready in 300 ms · Local: http://localhost:5173/                      │
└──────────────────────────────────────────────────────────────────────────────┘
```

| Surface | Behavior |
| --- | --- |
| Servers | The launch file's entries, each with its command and port, started or opened and stopped here; a running one is marked. Without entries, "Ask the agent to add one" sends the main line a prompt to find the project's dev server and write it to the launch file. A missing launch file declares no servers |
| Start | The entry's command runs in a terminal of the Session in the workspace (or the entry's `cwd` in it). The page shows the entry's `url`, else `http://localhost:<port>/`, behind "Starting…" until the output names an address on that port (or any address on this computer for an entry without a port), or 15 s pass. A server that exits says so with its exit code and offers a restart |
| Page | A frame (`sandbox`: scripts, same origin, forms, popups, modals and downloads, no top navigation) that the address bar points at an address on this computer; any other address is refused. Reload loads it again and "Open in default browser" opens it outside. Navigation inside the frame does not change the address bar |
| Logs | The shown server's output as plain text, colours and redrawn lines removed, below the page; the last 200,000 characters are kept |
| Reloads | A page load finds the Session's servers among its terminals (`terminal.list`, those with a `command`) and reads their output again. The Session's panes remember the server its preview showed and the address; the preview shows it again while that server runs and forgets it otherwise. A page opened from a link without its server is not kept |
| Artifacts | HTML and SVG from a reply run here too: a code block's Preview (its `⋮` menu), or the card a finished turn's footer shows for each whole HTML page (`<!doctype html>` or `<html>`) and SVG image of its last reply, named by its `<title>` or first `<h1>`. The frame (`sandbox`: scripts only) loads `/artifact.html`, which the entry serves under a policy of its own (`sandbox allow-scripts; default-src 'none'`, scripts, styles, images, fonts and media inline or over HTTPS, `connect-src 'none'`, `form-action 'none'`); the page says it is ready and the pane posts it the document, which it writes over itself. So the artifact runs in an origin of its own, reaching nothing of the workspace (no storage, cookies or parent page) and making no requests, while its scripts and handlers work. Run again loads it afresh; Copy code copies its source. A widget (§4.13) opens here from its own toolbar, drawn as the transcript draws it but under this page's policy. Artifacts are not remembered |
| Model's browser | The page the model's `browser` tool drives, live, for the user to watch and take over (§4.23) |

The macOS desktop window lets a frame show an origin only after the page announced it (the `show_preview` command), since WebKit hands the window's navigation rule the frame's navigations too; other addresses still open in the default browser.

### 4.10 Keyboard shortcuts

The page's shortcuts are one table, `app/shortcuts.ts`, in the shape of Claude Code's keybindings: each binding names a command, its keys (`cmd` reads as Ctrl off the Mac), whether it matches the character the key types (so letters follow the keyboard layout) or the physical key (punctuation), and where it applies (the Mac, the desktop app, or a browser, which keeps some keys for itself). The shell runs the commands; while a dialog is open the keyboard stays with it, except that the keys which opened a dialog close it again. ⌘/, or the keyboard button at the foot of the sidebar, opens the Keyboard shortcuts dialog: the table's commands and the keys components handle themselves (Enter, Shift+Enter, Esc, Esc Esc, ↑, Shift+Tab, ⌘S, ⌘F in Settings, ⌘G and ⇧⌘G in a find bar's pane, and an approval's Enter or Y and Esc or N), in three groups, filtered by what is typed. The tooltips of controls a command also runs name its keys.

| Group | Command | Desktop app | Browser |
| --- | --- | --- | --- |
| General | New Session (in the routed Session's workspace) | ⌘N | ⇧⌘O |
| General | Search Sessions | ⌘K | ⌘K |
| General | Find in the active pane's conversation (§4.8) | ⌘F | ⌘F |
| General | Toggle sidebar | ⌘B | ⌘B |
| General | Settings | ⌘, | — |
| General | Keyboard shortcuts | ⌘/ | ⌘/ |
| General | Transcript view of the active pane | ⌃O | ⌃O |
| Panes | Changes, Files, Preview | ⇧⌘D, ⇧⌘F, ⇧⌘P | ⌃⇧D, ⇧⌘F, ⌥⌘P |
| Panes | Terminal | ⌘J or ⌃` | ⌃` |
| Panes | Close the right panel, else the split pane | ⌘\ | ⌘\ |
| Panes | Expand or collapse the right panel | ⇧⌘\ | ⇧⌘\ |
| Panes | Move the keyboard to the other Session of a split view | ⌥⌘\ | ⌥⌘\ |
| Panes | New terminal; next and previous terminal | ⌃⇧\`; ⌃⇧] and ⌃⇧[ (Ctrl+PgDn and Ctrl+PgUp off the Mac) | ⌃⇧\`; ⌃⇧] and ⌃⇧[ |
| Panes | Show or hide the file tree; go to a file | ⇧⌘Y; ⌘P | ⌃⇧Y; ⌘P |
| Composer | Mode menu, model menu of the active pane | ⇧⌘M or ⌥⌘M, ⇧⌘I | ⌥⌘M, ⇧⌘I |
| Composer | Add files or photos to the active pane's message | ⌘U | ⌘U |
| Anywhere | Quick task from any app (§4.15), set in General settings | ⌃⌥L | — |

Off the Mac, ⌘ reads as Ctrl. A pane command does nothing for a Session without that view (Files without `session.files.read`, Terminal without terminals). A new terminal and going to a file show their view first; switching terminals and the file tree act only on the view shown. The view takes the command through `panes.request` once it is mounted. The composer of the active pane opens its menu, or its file chooser, on `ui.composerMenu` within the key press (a chooser opens only from one), as it takes panel text on `ui.composerInsert`.

⌘K opens the Session switcher (`app/SessionSwitcher.vue`), as in Claude Code's desktop app: the sidebar's Sessions, the latest first, narrowed by the words typed of a title, a workspace name or a path. ↑ and ↓ move the highlight, which starts on the first Session other than the one shown, so ⌘K and Enter go back to the one before; Enter or a click opens it. Typed words also search messages (`session.search`): a Session they match in several messages is one row, at its best hit.

The switcher is also the command palette, as Claude Code desktop's is (`app/palette-actions.ts`). Its Actions category, the last, lists the shortcut table's commands that do something here, each with its keys (the shell runs a command with `dry` to learn only that); the `/` commands of the active pane's composer, which each composer registers with `ui.registerComposer`, leaving out those another row covers (a new Session, `/resume`, `/help`, the model and mode menus, the Settings pages) and, while the draft holds words, those that take words; the preferences of the settings registry, a switch as one row that toggles it and a choice as one row per option with the one in force checked, a toast saying what changed; and the Settings pages. A leading `>` searches the actions alone, as in VS Code. In All, typed words also list up to eight actions, after the Sessions and ahead of the results that load later so the rows above stay put: first those whose label begins with the words, then those a name of theirs holds (the label, its English or Chinese name, the command), then those only keywords hint at. The last row starts a new Session in the current folder with the words at the end of its draft (`ui.requestNewSessionText`, which the new-Session page takes once). A `/` command run from the palette leaves the draft as it is, unless it takes words and so fills the field with its name. An action runs once the dialog has closed and given the focus back, still within the key press or click, so a menu it opens takes the focus and a file chooser or a clipboard write is allowed.

### 4.11 Sessions without a folder

A new Session need not name a folder, as in Claude Code's desktop app. `session.create` still takes a directory, so the page first makes one for the Session under `<product home>/scratch` through the `scratch.*` management methods (the `Scratch` process row) and starts the Session there.

| Method | Params → reply |
| --- | --- |
| `scratch.root` | `{}` → `{root}`: `<canonical product home>/scratch`, as a Session's `cwd` spells it. It creates nothing |
| `scratch.create` | `{name}` → `{path}`: a new directory `<root>/<name>`. `name` is 1 to 64 ASCII letters, digits, `-`, `_` or `.`, not starting with `.`; anything else is `invalid_params`. An existing directory fails `scratch_exists` |

Other errors: `scratch_unavailable` for a process without a product home, `scratch_failed` with the I/O error. Nothing removes these directories; deleting a Session leaves its directory.

The page names a directory `<local date>-<4 hex digits>` and tells these Sessions by their `cwd` under the root. It holds "no folder" as the empty path: in the new-Session route (`?cwd=`), in recent workspaces and as a workspace's key. Without `scratch.root` the choice is not offered and a Session needs a folder.

| Surface | Behavior |
| --- | --- |
| New Session | The environment menu, Claude Code's: a search field, under "Local" "No folder" and the three latest folders, the rest under "More", then "New environment"; Enter takes the first match. Each folder with an environment shows its name, and hovering a row shows a gear that edits it. In the desktop app an "SSH" section lists its SSH hosts, each opening its own window, and "Add SSH host" ([desktop shell](../../desktop/README.md#ssh-主机)); in a host's window the section is absent and "Local" reads the host's name. The button reads "Choose folder" while none is chosen, and that is how the page starts when the workspace last used has none. The new-Session card lists the recent folders and, under them, "Choose folder", which opens the same menu from that row: below it, or above it when the window has more room there, following the row when the page scrolls. The directory is made when the first message is sent. Worktrees are not offered, the model is the global default, and Skills are listed without a workspace |
| New environment | A name, folders and variables, as in Claude Code. The folder menu has a search field, the known folders and "Open folder…" in the desktop app; an absolute path typed into the search is offered as a folder, the way to a new one in a browser. The first folder is the environment's; up to 16 more join it, each removable. The name follows the first folder until one is typed: the name it has already, else its last segment numbered past the names of the other environments. Each folder shows its branch, that it is not a Git repository or that it does not exist, and the `AGENTS.md` its Sessions read, or a button that creates one; the first folder also shows the notes memory keeps for its project, which open Settings → Memory on that project. Variables are `KEY=value` lines; a line that is not one, or a name Lacus sets, is marked before saving. Saving stores the environment (`environment.save`, [environments](environments.md)); editing one opens the same dialog with its values and a two-step delete, which also drops the folder from the recent ones when it has no Sessions. A Session started there is created with the environment's `env` and `additionalDirectories`, each sent when `hello` lists its feature. The environments' names show wherever the folder's name would |
| Sidebar | These Sessions form one workspace, "No folder". Its + starts another; it has no path to copy, and like any workspace leaves the recent ones only once empty |
| Header, details, Files | "No folder" in place of the directory's name; the details panel also shows the path |
| Scheduled tasks | Not offered as a job's workspace |

### 4.12 Workflows

A workflow runs a definition's stages as Sessions ([Workflow](plugins/Workflow.md)). Its package is a code plugin on the Node runtime; the desktop app's payload carries it, the CLI's does not (Workflow §1.3). The Web entry admits `runtime.list` and `runtime.install` of RuntimeManager ([§5](plugins/RuntimeManager.md#5-interfaces)), the four management methods `workflow.list`, `workflow.start`, `workflow.status` and `workflow.stop` (Workflow A.3), with their replies and errors unchanged, and the `workflow` Settings source, whose user scope holds the enablement of project definitions. `workflow.save` is not admitted: the page edits no definition. A start from the page is a management start, as from the CLI: without a policy in its definition the stages run read-only, and the host's bound caps any (Workflow A17).

```text
Workflows                                                   [Lacus ▾]
  Workflows need Node.js 24.21.0
  ▓▓▓▓▓▓▓░░░░░░░  Downloading 22.4 / 52.9 MB
Definitions
  review-topic   Project   Review a topic                [on] [Run]
Runs
  Completed   review-topic   Lacus · today 10:02            Stages 2/2
```

| Surface | Behavior |
| --- | --- |
| Entry | `/workflow` (§4.2) opens `/workflows` on the Session's workspace; without one the page takes the last Session's workspace, else the first known. A menu in the header switches among the known workspaces |
| Plugin | Read from `plugin.list`. Absent or off, the page says so and links to the plugins settings; failed, it shows the error; pending, it shows the runtime; running, the definitions and runs. A `service_reloading` reply means the row is still starting |
| Runtime | `runtime.list`'s `node`. Off offers one download (`runtime.install`) with its size; acquiring shows its step and, while the archive downloads, a bar of the bytes received; failed or down shows the reason and installs again. Read every second while acquiring or starting, then every 2 s until the plugin runs |
| Definitions | `workflow.list` for the workspace: name, source, description and the issues of an invalid one. A project definition has a switch that writes `projectEnabled[cwd][name]` into the read document with `settings.update` and its revision; a conflict asks to try again. Run is offered for an enabled, valid definition |
| Start | One field per parameter, filled with its default, and, when opened from a Session, whether the run reports to its main line (`report_to`). A field left at its default is not sent, so the owner applies the whole default rather than the listing's preview |
| Runs | `workflow.status` without a run, newest first, read every 3 s while one runs and every 30 s otherwise: state, name, workspace, start and stages completed. A run opens to its parameters, its stages with their state, reason, Markdown result and a link to the stage's Session, its log and, while it runs, Stop (`workflow.stop`) |

### 4.13 Widgets

A reply draws a picture where it writes a fenced code block whose info string is `widget`, as Claude Code's desktop draws a widget: an HTML fragment or one `<svg>`, written by the model for a chart of numbers it has, a diagram, a timeline, a comparison or a small interactive explanation. The block shows the picture in place of its code, at the reply's width (the chat column, at most 768 px) and the height its content takes. Only the Web workspace draws it; the CLI shows the code.

```text
  Here is where the time went:
┌───────────────────────────────────────────────────────── [</>] [⧉] [⤢] ┐
│  model ███████████████████████ 70%                                     │
│  tools █████████ 30%                                                   │
└────────────────────────────────────────────────────────────────────────┘
  The model's share is mostly waiting for the first token.
```

| Surface | Behavior |
| --- | --- |
| Model | The `lacus/widget` prompt source (`Widget` Session part, `crates/lacus-app-server/src/widgets.rs`) adds a system entry, policy text ([model prompts §9.2](model-prompts.md#92-every-capability-that-writes-model-facing-text)), at order 45 to every Session but a member's, whose replies go to another agent: when to draw, the width and height, no network, the theme's CSS variables and `sendPrompt`. A Session started before it keeps its system prompt, as every opened Session does |
| Streaming | markstream hands each ```widget block to `WidgetBlock` (`setCustomComponents` under the renderer's custom id). While the fence is open the block is a line saying it is being drawn, with its line count; the picture starts once the fence closes or the reply ends |
| Frame | `sandbox="allow-scripts"`, loading `/widget.html`, which the entry serves under its own policy: the artifact page's sandbox without the web (`sandbox allow-scripts; default-src 'none'`, inline scripts and styles, `data:` and `blob:` images, fonts and media, `connect-src 'none'`, `form-action 'none'`, `base-uri 'none'`). A widget draws without the user asking, so it loads and sends nothing: a request would also tell its server that the reply was read. The page says it is ready and the block posts the document, which it writes over itself |
| Document | The theme as a `:root` rule of CSS variables (`--foreground`, `--muted-foreground`, `--background`, `--card`, `--muted`, `--border`, `--primary`, `--accent`, `--success`, `--warning`, `--danger`, `--font-sans`, `--font-mono`, `--series-0`…`--series-7`, read from the workspace's tokens), a transparent page in the reply's type, and a reporter that runs before the widget: it posts the page's height whenever it changes, the first script error, and `sendPrompt(text)` |
| Height | The frame follows the reported height, from 16 to 2,400 px; a taller widget scrolls inside, and below that the page never scrolls, so a scroll bar shown always cannot narrow it and leave an empty bar. The transcript drops rows far out of view and builds them again, so a block starts at the height its widget last had (the last 200 kept) and the rows below stay put |
| Theme | A change of theme reaches a drawn widget as its variables, without drawing it again |
| `sendPrompt` | Text (at most 4,000 characters) put at the end of the message box for the user to send, from the reply or the preview panel. It is taken only during a click in the frame (its user activation, and the frame holding the page's focus), at most once every half second, and only where a message box is |
| Errors | The first uncaught script error shows under the picture; WebKit mutes the details in a frame with no origin of its own, and then the line only says the script failed |
| Toolbar | On hover or focus: the code instead of the picture and back, Copy code, and, where the Session has a detail panel, Open in preview (§4.9), where the page has the panel's height, scrolls in it and keeps a margin |

### 4.14 Suggested tasks

A reply suggests separate work for later where it writes a fenced code block whose info string is `task`, as Claude Code's desktop shows a "New task" card: a JSON object with a `title` and a `prompt`, the brief an agent that has not seen the conversation could start from. The block shows as a card that starts the task in a new Session of the same folder, or sets it aside; the user decides. Only the Web workspace draws it; the CLI shows the code.

```text
  The fix is in. While reading the form I noticed the date parser ignores time zones.
┌──────────────────────────────────────────────────────────────── [⧉] ┐
│  ≡+ Suggested task                                                  │
│  Make the date parser keep time zones                               │
│  parseDate in src/lib/dates.ts drops the offset of an ISO string …  │
│  Show more                                                          │
│  [▶ Start in a new session]  [Dismiss]                              │
└─────────────────────────────────────────────────────────────────────┘
```

| Surface | Behavior |
| --- | --- |
| Model | The `lacus/tasks` prompt source, registered by the `Widget` Session part beside `lacus/widget` (§4.13), adds a system entry at order 46 to every Session but a member's: when a card is worth it (work outside the request that stands on its own, never a step of the current task or what the model is about to do anyway), the block's JSON, a brief written for a fresh agent in the user's language, and at most three cards after the answer |
| Streaming | markstream hands each ```task block to `TaskBlock`, as it hands a widget block to `WidgetBlock`. While the fence is open the block is a line saying a task is being written; a block whose JSON holds no `title` and `prompt`, or one outside a Session's transcript, shows as code |
| Card | The label, the title and the brief, three lines until expanded, with Copy brief. "Start in a new session" creates a Session in the suggesting Session's folder (a new scratch directory for one without a folder) and environment, with its model and effort, falling back to the folder's default model when that one cannot be used. It is titled as the card, takes the mode a new Session starts in (the one last chosen on the new-session page), and is sent the brief as its first message. The page stays where it is: a toast offers Open |
| State | A started card shows "Started in a new session", the Session's state dot and Open; Dismiss folds the card to one line with Undo. The states are kept in `localStorage` (`lacus.taskCards.v1`, the latest 300) by the suggesting Session and the card's text, so a transcript read again, or another window, shows what was done with each card |

### 4.15 Quick entry

As Claude's desktop app brings up a box over whatever is on screen, Lacus's desktop app has a global shortcut, ⌃⌥L unless changed, that opens a small box in front of the app in use: a task typed there starts in a new Session without switching to Lacus, and the box hands the focus back.

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ ◐  Make the date parser keep time zones                                  │
│                                                                          │
├──────────────────────────────────────────────────────────────────────────┤
│ [lacus ▾] [Accept edits ▾]  Claude Opus 5.5    ↩ Start  ⌘↩ Start and open  esc Close │
└──────────────────────────────────────────────────────────────────────────┘
```

| Surface | Behavior |
| --- | --- |
| Shortcut | General settings, "Quick task shortcut": click the field and press a key with at least two of ⌃ ⌥ ⌘ (⇧ may join them); Esc cancels, Delete or the cross turns it off, the arrow restores ⌃⌥L. The choice is a browser preference (`quickEntry`, an accelerator such as `Control+Alt+KeyL`); the main window's page registers it with the desktop host (`quick_entry_shortcut`) and says so under the field when the system refuses it. macOS does not report another app holding the same keys. The menu bar's menu lists "Quick task…" with the shortcut |
| Window | The `quick` window loads the `/quick` route of the local service's page, which draws only the box (`features/quick/QuickEntryPage.vue`). It is built on first use and kept as a non-activating panel, as Spotlight's is: it takes the keyboard while the app in front stays the active app, with its menu bar and windows where they were. It floats on top, on every Space, without title bar buttons, near the top of the screen the pointer is on. Clicking elsewhere hides it and keeps the draft; Esc keeps the draft too, and the keyboard goes back to the app in front. The shortcut pressed while the box is in front puts it away |
| Starting | ↩ (not while an input method composes) starts the task in a new Session, through `useStartSession`, as a suggested task's card does (§4.14): in the folder picked in the box, by default the one worked in last (a new scratch directory for no folder), in the mode new Sessions start in (Auto, Accept edits or Plan; Full access is offered only when it is that mode already, since the composer asks before it), with the folder's default model or a usable one in its place. The box shows "Started:" and the first line for a moment and puts itself away; ⌘↩ opens the Session in the main window instead. A start that fails keeps the draft and says why |

### 4.16 Quick replies

As Claude Code's desktop draws buttons under an answer that ends with a decision for the user, a reply that ends by leaving the next step to the user writes a fenced code block whose info string is `choices` after its question: a JSON array of the replies the user is most likely to send, in the user's own words. Under the Session's latest reply the block shows as buttons; a click sends that text as the user's message. Only the Web workspace draws it; the CLI shows the code.

```text
  The overflow is fixed and the 12 form tests pass.
  The change isn't committed yet. Commit and push it to the feature branch?
  [Commit and push]  [Not yet]  [Commit only, don't push]
```

| Surface | Behavior |
| --- | --- |
| Model | The `lacus/choices` prompt source, registered by the `Widget` Session part beside `lacus/widget` and `lacus/tasks` (§4.13, §4.14), adds a system entry at order 47 to every Session but a member's: when to write the block (a decision that is the user's to make, never a rhetorical question, one answered with free text, or a report to another agent), 2 to 4 replies under 40 characters in the user's language with the recommended one first, the question alone on the line before, the block last and at most one. A question that has to be answered before the task can go on belongs to `ask_user`, and the model is told not to end with a question just to offer buttons |
| Buttons | markstream hands each ```choices block to `ChoicesBlock`. A block holding a JSON array of 1 to 6 non-empty strings (repeats dropped) shows its replies as buttons, which wrap a long one inside the button; any other block shows as code. The buttons show only under the Session's latest message when it is a finished reply, while no turn runs and no approval, question or plan review waits: the transcript gives that reply the send function (`QUICK_REPLY`), and every other reply draws nothing for its block. A click sends the text as the composer sends a message, leaving the draft as it is; the buttons wait for the send, and a failure says why and leaves them to try again |
| Text | The reply's words are kept without the block where they leave the transcript: Copy, the message menu's copy, `/copy`, `/export` and the rail's preview (`replyWords`, which also writes review findings out, §4.19); a block shown as code stays. Read aloud skips code blocks already. With the block drawing nothing on an earlier reply, the paragraph before it ends the reply and keeps no bottom margin |

### 4.17 Chapters

As Claude Code's desktop marks chapters in a long session, the model marks where its work moves to a new phase with the `mark_chapter` tool: from exploring to implementing, from a fix that landed to verifying it, or to an unrelated request. The transcript draws each chapter as a divider, the message rail gives it a marker of its own, and a contents list over the rail jumps between them. Only the Web workspace draws them; the CLI shows the call as a tool row.

```text
  Codebase exploration ─────────────────────────────
  How the transcript groups rows today
  …
  Chapter dividers ─────────────────────────────────
  Draw mark_chapter calls in the transcript and the rail
```

| Surface | Behavior |
| --- | --- |
| Model | The `Widget` Session part registers `mark_chapter` with the guides of §4.13 to §4.16, in every Session but a member's: `{title, summary?}`, the title a short noun phrase in the user's language (at most 80 characters, under 40 asked), the summary one line (at most 200). Its description asks for chapters sparingly, 3 to 8 in a typical session, none for the first request, and for the call in the same response as the first tool call of the new phase, so it costs no round trip. Its risk is `session`, which every preset allows. The tool only checks the input, with whitespace runs joined, and answers that the chapter is marked; the recorded call is the chapter |
| Listing | `session.prompts` lists the chapters with the messages (`chapters`: each call's `step/tool-use` sequence, creation time, title and summary, oldest first, left out when there are none), read with a query on the `call.name` of `step/tool-use` facts; a call whose input the tool refuses is not listed |
| Transcript | A `mark_chapter` call is no work item: it ends the work group before it and shows as its chapter, the title on a rule across the transcript (a level 2 heading) and the summary under it; a call the tool refused stays a tool row. The find bar searches titles and summaries, and `/export` writes a rule, the title as a heading and the summary in italics |
| Rail and contents | The rail joins the listed chapters and the loaded ones with the messages by sequence; a chapter's marker is the rail's major tick, longer and darker than a message's, and its card shows "Chapter", the title and the summary. A click jumps to the chapter, loading the history back to it first. When there are chapters, or messages pinned as chapters, a contents button over the rail lists them oldest first, the one being read marked, and jumps to the one chosen |

### 4.18 Images

As Claude Code's desktop shows the pictures a reply embeds, a Markdown image in a reply draws as the picture: `![Login page at 360 px wide](screenshots/login-360.png)` shows the screenshot the agent took, not its address. Only the Web workspace draws them; the CLI shows the Markdown.

| Surface | Behavior |
| --- | --- |
| Model | The `lacus/images` prompt source, registered by the `Widget` Session part beside the guides of §4.13 to §4.16, adds a system entry at order 48 to every Session but a member's: embed an image file with Markdown image syntax and its path, relative to the working directory or absolute, alt text saying what it shows; PNG, JPEG, GIF, WebP and SVG files of the workspace or the output folder up to 10 MB show, any other file goes as a link; a web picture loads only when the user asks, so the model does not rely on one and never puts data in an image's address |
| File | A path (relative to the Markdown's folder: the working directory for a reply, the file's folder in the file view; absolute, `~/…` or `file:`) is read with `session.files.read`, the file view's read, and shown from the bytes it returns; an SVG file shows from its text. Reads are shared and kept for 30 seconds, so a timeline that remounts rows does not read again. A click opens the file in the file view, ⌘-click shows it in Finder. A file that does not show says why in a chip with the alt text: not found, outside the workspace (on the desktop the chip opens it with the computer's app), not an image, too large, or a failed read. An image inside a link leaves the click to the link |
| Web | A reply's `http(s)` picture shows as a chip with its alt text and host and loads only on its "Load" button, without a referrer: an address the model writes can carry what a prompt injection wants sent away. A Markdown file's own pictures, in the file view, load as in any Markdown viewer. `data:image/…` addresses show as they are |
| Streaming | An address still being written shows as a pending chip; the read starts once it is complete |

### 4.19 Review findings

As Claude Code's desktop lists what a review found and fixes the findings on request, a reply that reports a code review writes its findings as a fenced code block whose info string is `findings`, in place of a list: a JSON array of findings, most severe first. The workspace draws them as cards; on the Session's latest reply the user ticks the findings to fix and one button asks the model to fix them. Only the Web workspace draws them; the CLI shows the code.

```text
  Two problems, one of them blocking.
  ┌ Review findings · 2 findings ─────────────────────────────┐
  │ ☑ [High] The retry loop never ends when the stream closes │
  │          src/session.ts:42                                 │
  │          Failure  A closed stream reads 0 bytes forever    │
  │          Fix      Stop on a 0-byte read                    │
  │ ☐ [Low] [Needs a check] …                                  │
  │ [Fix 1 chosen]                                             │
  └────────────────────────────────────────────────────────────┘
```

| Surface | Behavior |
| --- | --- |
| Model | The `lacus/findings` prompt source, registered by the `Widget` Session part beside the guides of §4.13 to §4.18, adds a system entry at order 49 to every Session but a member's: when the model reports what a code review found (`/review`, a review skill, a user asking for a review), it writes one block instead of a list, each finding `{severity, file, line?, title, failure, fix, unsure?}`: severity `critical`, `high`, `medium` or `low`, the path relative to the working directory, the defect in one sentence, the concrete failure, the fix, the words in the user's language, `unsure` for a finding that needs a human check. The verdict goes before the block and the coverage after it; there is no block when nothing was found and none in a report to another agent. `/review` and the `deep-review` and `security-review` skills ask for their findings this way |
| Cards | markstream hands each ```findings block to `FindingsBlock`. A block holding a JSON array of 1 to 60 objects with a title (or `{"findings": [...]}`) shows as one card listing them; a field a finding cannot use is left out, the severity's common synonyms are read as one of the four, and a location written in the file field (`src/a.ts:42`, `src/a.ts#L42`) is split into file and line. Each finding shows its severity badge (critical filled, high in the danger colour, medium in the warning colour), "Needs a check" when unsure, its title, its location as a link to the line (the reply's link handling opens it in the file view, §4.6), and its failure and fix. Any other block shows as code; while the block streams, a line says the findings are being written |
| Fixing | On the Session's latest reply, when the transcript gives it the send function of quick replies (§4.16), each finding has a box, ticked at first unless it is unsure, and the header a box for all of them; the button sends one message asking to fix the ticked findings, each on its line with its severity and location, saying the rest are to be left when not all are ticked. On every other reply the cards show without boxes or button |
| Text | Copy, the message menu's copy, `/copy`, `/export` and the rail's preview write the block out as a numbered list in the interface's language: severity, title and location on the first line, the failure and the fix under it (`replyWords`); a block shown as code stays |

### 4.20 Past sessions

As Claude Code's desktop searches its session transcripts, the model looks through the operator's other Sessions on this computer with a read-only `sessions` tool: what was asked and answered in an earlier Session, the fix another one made, the history of a decision. The `SessionHistory` process row, which loads after `Agents`, registers a Session part, `SessionHistoryTool`, that gives the tool to every Session but a member's (a member's work is its leader's task) when the index stores Sessions natively. Its risk is `read_filesystem`, so every preset admits it.

| Action | Input → result |
| --- | --- |
| `list` | `{query?, folder?, limit?}` → up to `limit` Sessions (20 by default, at most 50) that have messages, the most recently active first: each one's title, id, folder, how long ago it was active and the start of its first message. The calling Session, members and archived Sessions are left out; `query` keeps the Sessions whose id, title, folder, first message or model contains it (the catalog's filter), and `folder` the ones in that folder or below it. It looks through the 500 Sessions active last |
| `search` | `{query, folder?}` → the messages that contain `query` (at most 128 characters), best first, grouped by Session: each match's number, whether the user or the assistant wrote it, and its text around the words; ten Sessions and three matches of each at most, with a count of the rest. It searches what `session.search` searches (§2.6), the adopted user messages and settled reply text of the main lines of unarchived top-level Sessions, through the same index; the calling Session and Sessions outside `folder` are left out of the matches, not out of the index |
| `read` | `{session, around? \| before? \| after?, limit?}` → one Session's conversation from the store: its record (title, folder, when it started and was last active, archived or not), then `limit` messages (20 by default, at most 50) in the order the model saw them, each with its number and writer, a user message with how long ago it was sent. Without a number it returns the last messages; `around` a match's number centers on that message, `before` and `after` page back and forward from the place of the message with that number, so a queued message numbered lower than the reply before it is not skipped. A message shows its first 4,000 characters and a read 40,000 bytes at most, keeping the messages nearest what it asked for; notes say how many messages come before and after and the number to page with. Tool calls and their results are left out. It also reads an archived Session, a member's, or the calling one; one the store does not list (deleted, closed or internal) is unknown |

Numbers are the messages' sequences on their Session's main line, as `session.search` hits carry them. Secrets in titles, folders, previews, matches and messages are hidden as in text sent off this computer (`secret_mask::hide_secrets`). The Web workspace shows a call as "Search past sessions", "Read a past session" or "List past sessions" with the query beside it, and a work group counts the calls as looking through past sessions.

### 4.21 Showing a pane

As Claude Code's desktop shows its panes for the model (`show_pane`), the model opens a pane of the workspace beside the conversation, so the user sees what it points at instead of reading a description of it: the diff of the work it finished, the line an error comes from, the page it just changed. The `ShowPane` process row, which loads after `Connection` and `Terminals` and, like `Terminals`, only on a host with local execution, registers a Session part, `ShowPaneTool`, that gives every Session but a member's (whose replies go to its leader) a `show_pane` tool. Its risk is `session`: it changes nothing but what the user's window shows.

| `pane` | Other input → what opens |
| --- | --- |
| `changes` | `path?` → the Changes view (§4.1's review of the main line's edits); with `path`, that file unfolded and scrolled to when the Session changed it |
| `file` | `path, line?, endLine?` → the file in the file view (§4.6), at the line or the range. `path` is relative to the working directory or absolute (`~/` is the home folder), an existing file under the working directory or the Session's command output, as `session.files.read` serves them; `endLine` needs `line` and does not come before it |
| `terminal` | `terminal?` → the Terminal tab (§4.4); with `terminal`, an id or a title as the `terminal` tool takes them, that terminal, which must be the Session's and open |
| `preview` | `url?` → the preview (§4.9); with `url`, that page, which must be `http` or `https` on `localhost`, `127.0.0.1`, `0.0.0.0`, `[::1]` or `[::]` (an address without a scheme is `http`) |
| `plan`, `tasks`, `members`, `git`, `details` | → that view: the plan, the task list, the members' work, the Git view, the Session's details |

The daemon checks the input, including that a field belongs to the pane named, and that a Web or desktop connection has the Session attached (the presence view `SessionClientsHost`); without one the call fails, saying no window has the Session open, so the model tells the user in words. A terminal is looked up by `TerminalNames`, which the `Terminals` row provides over its terminals. The result says what opened. The window opens the pane when the call's result comes: each window that has the Session open, as a live event, never on history replay, for a call whose result is not an error, through the same paths as a reply's links (a file at its lines, a terminal tab, a page in the preview), into that Session's panes whether or not it is the one shown. The keyboard stays where the user left it: a pane opens through `panes.reveal`, which leaves `panes.focused` as it was, and a terminal takes the keys only when the user moved to the panel, so one the model shows never catches what the user is typing. The transcript shows a call as "Show changes", "Open file", "Show terminal", "Show preview" and the like, with the file and line, the page or the terminal's title beside it, and a work group counts the calls as opening panes.

### 4.22 Pictures in tool results

As Claude Code's desktop shows what a screenshot tool saw, the transcript shows the pictures a tool result carries: a `browser` or `computer` screenshot, or an image file the model `read`. They show as thumbnails 72 px high under the call's row, in a folded group once the group is opened; a click opens the picture in the image viewer the user's own pictures open in. A call shown as the step under way in a folded group shows none. Only the Web workspace draws them; the CLI shows the text.

The client reads a result's base64 image blocks where it reads events (§4) and keeps the pictures apart from the events, which it holds for as long as the window lives: the newest up to 24 MiB of data-URL text, one copy of a picture that arrives in both the step's completion and its result. A row whose picture newer ones took the place of says the earlier image is not kept; reading the history again brings it back. A picture given by URL rather than inline data does not show.

### 4.23 The model's browser

As Claude Code's browser pane lets the user watch Claude browse and take over, the Preview tab shows the model's browser live: the page the Session's `browser` tool drives ([Browser](plugins/Browser.md)), drawn from its newest frame, which `browser.view` long-polls. The first time a `browser` call opens a page in a Session this window has open, the preview shows the browser, unless it shows a page, an artifact or a server the user opened; the keyboard stays where the user left it, and later calls do not show it again. The server list has the model's browser as well, which opens it at any time; without a page it says the browser is not open, and shows the page once the model opens one. The bar names it and gives the page's address.

Clicking the frame passes the click to the page (a double click as one) and sends the keyboard there, which an outline around the frame marks: typed, pasted and composed text goes in as it is committed, and Enter, Backspace, Escape, Delete, the arrows, Home, End, Page Up and Page Down are pressed in the page; Tab and the shortcuts with ⌘, Ctrl or ⌥ stay with the window. The wheel scrolls the page. Input reaches the page in order through `browser.input`, and a run of failures says once that it did not. Where the service has no `browser.view`, the preview offers no model browser.

### 4.24 Token target

As Claude Code's `+500k` does, a message that starts or ends with `+500k` (`万` and `亿` too) or says `use 2M tokens` gives that request an output-token target, and the Session continues itself until about 90% of it is spent ([Goal §11](plugins/Goal.md#11-token-target)). The composer parses the same grammar (`web/src/budget.ts`) and, before sending, shows the target it read and that the request is continued below 90%.

While a run is open a bar over the composer shows the tokens spent of the target, a meter with a mark at 90%, the continuations so far and, once it has a pace, the time left; its Stop stops the turn, which ends the run. The transcript shows the start, each continuation with what is spent, and the end with its reason (reached, no new progress, stopped or failed) as notices. The client folds the run from the `<lacus-budget>` blocks, the `input/applied` modes and `model/usage` (`BudgetFold`); continuation blocks carry `spent`, so history read from the middle of a run still shows it.

### 4.25 Storage

As Claude Code's desktop shows its storage and cleans up its worktrees, Settings › Storage shows what Lacus keeps on this computer and removes what it no longer needs. The `StorageUsage` process row, which loads when the host has a product home (and so the database), registers three management methods:

| Method | Input → result |
| --- | --- |
| `storage.usage` | `{}` → `{home, partial, disk, parts, worktrees, scratch, sessions}`: the product home's bytes on disk by part, `history` (the database and its journal files), `files` (the Session files beside it), `output` (command output), `worktrees`, `scratch`, `logs` (the daemon log, recorded model requests and diagnostics), `program` (the execution home's link to the daemon's executable, nothing while it is a hard link to the app's own file) and `other`; `disk`, the free and total bytes of its volume; each folder under `<product home>/worktrees/<repository>/<branch>` with its main worktree, branch, uncommitted entries (`git status --porcelain`, untracked ones included), size, newest change and the Sessions that run in it or below it; each folder under `<product home>/scratch` the same way, where Lacus's internal Sessions count too, since a folder they run in cannot be removed; and the number of Sessions, the archived ones and the eight largest by stored timeline. Elsewhere Lacus's internal Sessions are left out. A file with several links counts once. A walk that takes more than 20 seconds stops there and says `partial` |
| `storage.worktrees.remove` | `{path, discardChanges?}` → `{}`: removes a worktree under `<product home>/worktrees` with `git worktree remove`, which keeps the branch and refuses uncommitted changes unless `discardChanges` adds `--force`; a folder there that is no longer a worktree is deleted only with `discardChanges` (`worktree_broken` otherwise). Any other path is `worktree_unmanaged`. The repository's folder goes once empty |
| `storage.scratch.remove` | `{path}` → `{}`: deletes a folder directly under `<product home>/scratch` that no Session in the store, archived or not, runs in or below (`scratch_in_use`); any other path is `scratch_unmanaged` |

The page shows the total with the disk's free space, a bar for each part and its size, then the worktrees, the folders of chats without a folder and the largest Sessions. A worktree row names its branch, its repository and its last activity, the newer of its newest file change and its Sessions' activity, and lists its Sessions; a badge says that a Session in it is running (which disables removing it), that it has uncommitted changes, that it is no longer a Git worktree, or that its Sessions are archived or it has none. Removing one asks first and says what stays: the branch and its commits, while files Git ignores, such as `.env` files and build output, go with it; a worktree with changes, or a folder that is no longer one, says that what it holds is lost. "Clean up…" removes at once the worktrees with no activity for 7, 30, 60 or 90 days (30 by default), those with uncommitted changes only when asked, and lists them with what they free first. After a removal the page archives the worktree's Sessions that are not yet archived, drops its folder from the recent ones and measures again. The folders of chats without a folder that no Session runs in, which deleting a chat leaves, are deleted together after a confirmation. A largest Session opens from its row, and the archived count leads to Archived sessions. A service without `storage.usage` gets a note instead of the page.

Nothing is removed on its own: as [worktree access §4](worktree-access.md#4-持久使用关联与清理边界) requires, each removal is the user's confirmed choice, and the service reads Git's state again when it removes.

## 5. Build and release

A normal Rust build skips the frontend. `npm run build --prefix web` runs `vue-tsc` and builds the web assets for a local checkout. For desktop packaging, [the macOS build script](../../scripts/build-macos-app.mjs) creates one frontend for the app and its Linux backends, including the protocol record described in §2.4.

## 6. Open questions

| # | Question | Proposal |
| --- | --- | --- |
| Q1 | Model selection needs the model list, which only management methods return | Decided: serve `provider.list`, `provider.catalog`, `provider.selection` and `account.providers` read-only on the web entry (§2.5) |
| Q2 | Settings pages (providers, MCP, skills) are management | Decided: serve an explicit settings allowlist on the authenticated local Web entry (§4.3); paired RemoteGateway devices remain Session-only |

## 7. Rule check

| Rule | How this document complies |
| --- | --- |
| §1 Capability and App Server boundary | WebEntry is App Server process code, not a Capability; Transport, Connection and Rpc gain only the `entry: Web` record and its method filter |
| §4.1, §4.9 Timeline writes | WebEntry writes no Timeline event; web calls reach Session owners exactly like local calls |
| §4.3 Before callbacks | No check at a Session entry; only the HTTP upgrade is authenticated |
| §4.7 Public events and services | The browser uses protocol v3 Session methods and notifications, and the explicit typed settings methods of existing owners |
| ADR 002 D1 Scope | Process-scoped: one entry per daemon |
| ADR 002 D4 Configuration | No configuration is persisted in phase 1; the port is a `web.open` parameter |
| ADR 002 D5 Language-neutral contracts | The HTTP surface and `web.*` methods are given in neutral form above |

## 8. Requirements raised to mechanism owners

Settings parity raises these requirements to the existing owners. Browser-only
defaults, archive flags or copied credentials cannot substitute for owner behavior.

| Owner | Problem and why existing mechanisms do not suffice | Required capability and ordering |
| --- | --- | --- |
| [Modality](plugins/Modality.md) | Model capability declarations do not select or execute image generation, editing, enhancement or understanding tasks | Typed per-operation defaults with owner-computed options, effective automatic resolution and actionable reasons; `modality.capabilities`/`modality.configure` consumed by task dispatch; save persists before success; exactly those two methods admitted on the Web entry. Understanding's Session consumer is the Agent/Prompt requirement in Modality §9.4. |
| [Session catalog](appserver/session-catalog.md) | A saved Session is not necessarily archived; reopening it cannot represent restore | Durable archive classification with search, restore and confirmed deletion; commit classification before publishing the new catalog view |
| Skills | Plugin packages do not cover manifest-free skill repositories or selective installation | Owner-managed repository preview, selected installation and loose-skill update/removal, with explicit overwrite confirmation and catalog publication after persistence |
| MCP | User and project sources have independent revisions, and safe projections deliberately hide credentials | `mcp.move` reads the complete entry internally, checks both source revisions, keeps withheld values in the user-scope `mcp-secrets` overlay instead of `.mcp.json`, starts a project destination disabled, and reports a partial move as an error recovered by direction (remove destination and retry, or remove source); exactly `mcp.move` is admitted for the control. |

Legacy permission patterns and tracing behavior do not override the current
[command-rule design](appserver/permission-command-rules.md) or accepted ADR 016;
the Permissions page follows
[§10.1](appserver/permission-command-rules.md#101-legacy-rule-kinds). A change to
either contract requires separate design alignment.
