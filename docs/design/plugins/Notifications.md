# Notifications

Status: Implemented as a built-in Rust plugin in `lacus-app-server`. Language: Rust. Scope: [ADR 002](../../adr/002-plugin-scope.md) (process and Session).

Notifications pushes short text messages to group bots the user set up in Settings: a WeCom (企业微信) group bot, a Feishu (Lark) custom bot and a DingTalk custom bot. It sends when a task of an interactive leader Session completes or fails, when that Session waits for an approval, an answer or a plan review, when a leader Session no one attends (a scheduled run or a workflow step) waits for an approval, and when a scheduled run ends. Sending runs in the App Server process, so it does not need an open window. Notifications writes no Timeline event and offers the model no tool.

This replaces the earlier generic-channel design: there is no `notify` tool, no channel plugin interface and no per-Session method. The bots are user configuration, and the platforms are the three above.

## 1. Structure

| Part | Scope | Depends on | Provides |
| --- | --- | --- | --- |
| `notifications` | Process | `settings`, `managementMethods`, `partRegistry`, the `sessions` host dispatch | The `notifications` Settings source; the method `notifications.test`; delivery for the whole process; listens to Scheduler's `schedule/run-ended`; registers the Session part `Notifications` |
| `Notifications` | Session | `sessionIdentity`, `sessionConfig`, `sessionLifecycle`, `sessionStore` | Watches its Session's broadcast and hands notices to the process delivery |

The App Server adds the row where it has a store (`database_path`). The Session part mounts in every Session and watches only a Session whose collaboration role is leader. In a Session that is not interactive (a scheduled run, a workflow step) it reports only an approval that stays unanswered, titled with the run's job name when the Session has no title: such a run's end is Scheduler's own notice, and it asks no questions. Collaboration members and auxiliary requests never notify on their own. The run-ended event is heard by name, not depended on ([ADR 002 D2](../../adr/002-plugin-scope.md#d2-no-wiring-modules)): without Scheduler, scheduled results simply never arrive.

## 2. Data and state

The `notifications` Settings source has a user file only, `notifications.json`. Every member is user-only: only a client write changes it.

| Member | Meaning |
| --- | --- |
| `channels.wecom`, `channels.feishu`, `channels.dingtalk` | `{enabled, webhook?, secret?}`. `enabled` defaults to `false`. `webhook` is the bot's http(s) URL; `secret` is Feishu's signature key or DingTalk's 加签 secret (WeCom has none). Both are write-only: reads say only whether they are set, an edit that omits them keeps them, and only an explicit clear removes them |
| `events` | `turnCompleted`, `turnFailed`, `approvalPending`, `questionPending` (also covers a plan review), `scheduleEnded`; each defaults to `true` |
| `language` | `en` (default) or `zh`, the language of the messages. The Web settings page saves the page's language with every save |

Memory, none of it rebuilt from the Timeline:

- The process keeps the settings as last read, read again on each change of the source, the keys of the last 1,024 notices it handled and, per channel, the times of the sends in the last minute. A restart empties them; events are not replayed, so a restart sends nothing twice.
- The Session part keeps, for `main`, the start of each running turn and its latest reply, the newest `turn/start`, and the approvals and questions still open. It starts a delayed check only for a notice the saved settings would send, an event that is on while some bot is on; while the check waits it holds the Session ([lifecycle](../../architecture/rust-agent/lifecycle.md)), so an idle unload does not drop it. With no bot on, nothing is checked or held.

## 3. Flows

### 3.1 A task ends

On `main`'s `turn/end` with `completed` or `failed`, the part waits 3 seconds. If no newer `turn/start` came on `main` (a queued message did not start the next turn), it sends a notice with the Session's title, the turn's duration from its `turn/start`, and the turn's last reply or, for a failure, the error. A `cancelled` turn sends nothing: the user stopped it.

### 3.2 Waiting for the user

An `approval/request` on any branch, or a `step/tool-call` of `ask_user` or `exit_plan_mode`, starts a 10-second wait. If the approval is still unanswered, or the call still has no result, it sends "waiting for approval" with the tool and its command or reason, "waiting for an answer" with the questions, or "plan to confirm" with the plan. An answer within 10 seconds sends nothing.

### 3.3 A scheduled run ends

Scheduler emits `schedule/run-ended` once per settled run ([Scheduler A.6](Scheduler.md#a6-run-outcome-delivery)). For `completed`, `failed`, `timed_out`, `lost` and `cancelled`, the row reads the run Session's last reply through `session.history`, when there is a run Session, and sends a notice with the job's name (its id when the job is gone), the state and the duration. `skipped` and `missed` send nothing.

### 3.4 Delivery

Each notice has a key: the Session and the turn, approval or call it is about, or the run. A key handled before is dropped. The text is one headline with the title (at most 80 characters), the duration and, for an approval, the tool, then a blank line and the detail, cut to 300 characters. The title and the detail have secrets hidden by the [secret masking rule](Memory.md#6-secret-masking) (`secret_mask::hide_secrets`): each secret becomes `******` whole, and an assigned value counts from 4 characters whatever it holds.

Each enabled bot with a webhook gets the text concurrently. A channel takes at most 20 messages a minute, the bots' own limit; a notice over it is dropped and logged. A network error, HTTP 429 or 5xx, or a platform rate-limit code (WeCom 45009, DingTalk 130101, Feishu 9499 and 11232) is retried after 1 and 4 seconds, three attempts at most; any other failure ends the attempt. Failures are logged with the channel and a reason that never holds the webhook, the secret or the text. Sending never blocks a Session.

| Platform | Body | With a secret |
| --- | --- | --- |
| WeCom | `{"msgtype": "text", "text": {"content": …}}`, content cut to 2,000 bytes | — |
| Feishu | `{"msg_type": "text", "content": {"text": …}}` | `timestamp` (seconds) and `sign` in the body: Base64 of HmacSHA256 keyed with `timestamp + "\n" + secret` over an empty message |
| DingTalk | `{"msgtype": "text", "text": {"content": …}}` | `timestamp` (milliseconds) and `sign` in the query: Base64 of HmacSHA256 keyed with the secret over `timestamp + "\n" + secret`, URL-encoded |

A reply is accepted when its `errcode`, `code` or `StatusCode` is 0, or when it has none.

### 3.5 Test message

`notifications.test {channel}` sends a fixed test text once to that channel's saved bot, with no retry, rate window or dedup, and replies `{delivered: true}` once the platform accepted it. The Web page offers it for each saved bot.

## 4. Interfaces

| Interface | Kind | Purpose |
| --- | --- | --- |
| `notifications` | Settings source, user file `notifications.json` | §2 |
| `notifications.test` | Management method, write: `{channel: "wecom" \| "feishu" \| "dingtalk"}` → `{delivered: true}` | §3.5. Errors: `settings_unavailable`, `not_configured` (no webhook saved), `delivery_failed` (the platform's or the network's reason) |
| `schedule/run-ended` | Process event of Scheduler, listened to | §3.3 |

## 5. Security

- Off until the user turns a bot on. The members are user-only, so nothing but the user's edit in Settings enables a bot or changes where messages go.
- A webhook is a credential: whoever holds it can post to the group. Webhooks and secrets stay in the user's settings file, are never returned to a client, and are left out of logs and errors; a delivery error is reported without its URL.
- The message leaves the computer for the platform. The masked title, the duration and the masked, cut detail are all it carries; a user who does not want reply text to leave turns that event off.
- Only http(s) webhooks are used. Notifications reads its Session's events and the run Session's history; it writes nothing and runs nothing.

## 6. Rule check

None of the parts is a Capability: none injects `dispatcher` or `timeline` ([plugin contract §6](../plugin-contract.md#6-capability)).

| Rule | How this document complies |
| --- | --- |
| Principles §4 rule 1 (commands for others' state) | Notifications changes no other module's state. It reads the Session broadcast, Session metadata and `session.history`; clients write its source through Settings. |
| Principles §4 rule 2 (handover) | Not applicable: Notifications takes over no object. |
| Principles §4 rule 3 (before callbacks only) | No before callback. Listeners start their own task and return; the waits and the network calls run in the parts' task trackers. |
| Principles §4 rule 4 (no business meaning in core) | No core change; Notifications uses the Session broadcast, declared Settings sources, management methods, the part registry and a by-name process event. |
| Principles §4 rule 5 (batch) | Not applicable: a notice is decided per event, after a delay. |
| Principles §4 rule 6 (context from handed-over events) | Nothing reaches the model. |
| Principles §4 rule 7 (public events and services only) | `SessionBroadcast`, `sessionLifecycle`, `sessionStore` metadata, `sessionConfig`, `sessionIdentity`, `settings`, `managementMethods`, `partRegistry`, the `sessions` host dispatch and `schedule/run-ended`. |
| Principles §4 rule 8 (requirements to mechanism owners) | One, to Scheduler (§7). |
| Principles §4 rule 9 (only facts later decisions use) | Notifications writes no event. Its memory is delivery bookkeeping; losing it on a restart can at worst skip a notice, never repeat one. |
| Principles §1 (Capability and App Server boundary) | Not a Capability. A built-in App Server row with a Session part, like Computer's; it adds no host port. |
| ADR 002 D1 (scope follows state) | The bots, dedup and rate windows belong to the process, since the user's bots serve every Session; turn tracking belongs to the Session. |
| ADR 002 D2 (no wiring modules) | No wiring module. Scheduled results arrive as an event heard by name, not a dependency. |
| ADR 002 D3 (dependencies follow scope) | Settings, management methods, the part registry and host dispatch are process services; the Session services belong to the Session. |
| ADR 002 D4 (structural vs business configuration) | PluginManager owns the row's on/off state; `notifications.json` is business configuration read at each send. |
| ADR 002 D5 (language-neutral contracts) | The source, the method, the event and the message formats are neutral; the Rust form is the implementation. |

## 7. Requirements raised to mechanism owners

Scheduler: announce each settled run once on the process bus as `schedule/run-ended {runId, jobId, jobName?, sessionId?, state, durationMs?}`, after its terminal state is stored, with no delivery guarantee. Accepted in [Scheduler A.6](Scheduler.md#a6-run-outcome-delivery).
