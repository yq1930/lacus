# Repeat

Product plugin: crate `lacus-repeat`, installed by the `lacus` profile (`crates/lacus/src/main.rs`). Scope: Session + branch ([ADR 002](../../adr/002-plugin-scope.md)). The name is Repeat because the agent loop is already called Loop ([Loop](../../architecture/rust-agent/plugins/Loop.md)); the user-facing command is `/loop`.

Requirement: `/loop [interval] <prompt>` runs a prompt now and again later on the same line of work, as Claude Code's `/loop` does. A **timed loop** runs it every interval the user gives, from one minute to one day. A **paced loop** has no interval: the model ends each run with `schedule_wakeup`, naming the delay until the next run and a reason the user sees. A loop runs while Lacus is open. It ends when the user stops it, when the model ends it, when a run of a paced loop schedules nothing, or seven days after it was set.

Repeat follows the shape of [Goal](Goal.md):

- **Every change is one `input/message`** on the branch. Its raw blocks are `<lacus-repeat>` blocks (§3).
- **The loop is the fold of the branch's own facts** (§4.1). Repeat keeps no state of its own. A loop therefore survives a restart of the daemon and a reload of the Session: the branch part folds the facts again when it loads.
- **The tool and the methods only write.** The Session part reads a branch's loop only to refuse a call that has nothing to act on.
- **The branch part decides.** It writes each run once it is due and the branch is idle, and it writes the loop's end.

## 1. Structure

| Part | Scope | Depends on | Provides |
| --- | --- | --- | --- |
| `RepeatSession` | Session; none in a member (a member's replies go to its leader, where no one starts a loop) | `TreeCommands`, `ToolRegistry`, `SessionMethods`, `GuideEntries`, `SessionConfig` | `schedule_wakeup` tool (source Extension, risk `session`); `session.repeat.set` and `session.repeat.clear`; the `<lacus-repeat>` guide entry (Session scope, order 56) |
| `RepeatBranch` | Branch (every branch) | `Dispatcher`, `Timeline`, `TimelineIdentity`, `BranchLifecycle`, `SessionLifecycle`, `TreeCommands` | `RepeatLoop`, a public branch service: `current()` is the loop in force, or none |

The Session part looks up a branch's `RepeatLoop` per call through `TreeCommands::get(branch).service::<RepeatLoop>()`. It injects no per-branch service (ADR 002 D3). Both parts write through `TreeCommands::input`, the branch's public input entry.

Repeat reads only the public data of these facts: `branch/start`, `session/forked`, `input/message`, `input/consumed`, `input/deleted`, `turn/start` and `turn/end`. It never reads another plugin's state.

## 2. Methods and the command

### 2.1 `session.repeat.set`

`{branchId?: string = "main", prompt: string, everySeconds?: integer}`

- `prompt`: 1 to 4000 characters, not blank.
- `everySeconds`: 60 to 86400. Omit it for a paced loop.

The call writes the set input (§3.1) in Queue mode, so the prompt runs at once as run 1. A set while a loop is in force replaces that loop. Reply: `{sequence}`.

### 2.2 `session.repeat.clear`

`{branchId?: string = "main"}`

The call is an error when no loop is in force on the branch. Otherwise it writes the clear input with reason `user`. Reply: `{sequence}`.

Both methods are declared with `MethodDecl::new(name, true, Interruption::Report)`.

### 2.3 `/loop`

The web workspace lists `/loop` when the Session offers `session.repeat.set`. Its loops are on the main line. `parseLoopRequest` (`web/src/repeat.ts`) reads the words after the command:

| Words | What happens |
| --- | --- |
| (none) | A toast shows the loop: its pace, run count, next run and prompt. With no loop it says the main line has none. |
| `stop`, `off`, `clear`, `cancel`, `停止`, `停`, `结束` | `session.repeat.clear` |
| `<n><unit> <prompt>` | `session.repeat.set` with `everySeconds`. Units: `s`, `m`, `h` or `d` (`sec`, `min`, `hour`, `day` and plurals also work), or `秒`, `分钟`, `分`, `小时`, `时`, `天`. An interval under a minute counts as a minute. An interval over a day, or no prompt after the interval, is a usage error. |
| anything else | `session.repeat.set` without `everySeconds`: a paced loop |

## 3. Inputs and texts

Every model-facing text is fixed in `crates/lacus-repeat/src/text.rs`.

### 3.1 The inputs

A block is `<lacus-repeat name="value" …>`, then the body lines, then `</lacus-repeat>`. Attribute values, and any user or model text in a body, are escaped (`&amp;`, `&lt;`, `&gt;`, `&quot;`), so neither can forge a block. Every input's submission id is `repeat:<uuid>`.

| Input | Mode | User content | Blocks |
| --- | --- | --- | --- |
| set | Queue | the prompt | First the loop block: `kind="loop" op="set" every="<seconds>"` (or `every="model"`) `branch`, keyed `repeat:loop`. Its body is the loop's rule (the timed or the paced variant), then `Prompt:`, then the prompt. Then the run block of run 1. |
| run | Queue | the prompt | `kind="run" run="<n>" branch`. Its body names the run and, for a paced loop, asks for `schedule_wakeup` before the run ends. |
| wake | Append | none | `kind="wake" at="<ms>" delay="<seconds>" branch`. The body says when the next run is and gives the model's reason. |
| clear | Append | none | `kind="loop" op="clear" reason="user"` (or `model`, `unscheduled`, `expired`, `forked`) `branch`, plus `note` when the model gave a reason. Keyed `repeat:loop`, with retire. |

Because the loop block is keyed, the context carries at most one live loop rule. A clear retires it, so the rule leaves the context once the loop ends. `session.repeat.clear` first withdraws a run that no turn has taken yet, so it neither runs after the stop nor, for the set itself, brings the rule back when a later turn takes it; a set withdrawn this way ends the loop before it began, and no clear is written.

A run is the prompt as the user's own words plus a run block, so the model does the task as if the user had sent it again. The guide entry tells the model what the blocks mean. It also tells the model to keep a run's reply short when nothing changed.

### 3.2 `schedule_wakeup`

The schema has three properties:

- `delaySeconds`: an integer from 60 to 3600.
- `reason`: at most 200 characters.
- `stop`: a boolean.

The call acts on the calling branch:

| Situation | Result |
| --- | --- |
| A malformed input | Error: the valid inputs. |
| No loop is in force on the branch | Error: no loop is running, and the tool does not start one. |
| `stop: true` | Writes the clear input with reason `model` and the reason as `note`. Returns `The loop has ended.` |
| A timed loop, without `stop` | Error: the loop runs every X by itself, and the tool only ends it. |
| A paced loop with `delaySeconds` | Writes the wake input for now + delay; whole delays outside 60–3600 are clamped. Returns `The next run is in X.` |

## 4. The branch part

### 4.1 The fold

The fold is built at load, by reading the branch's facts in pages of 256 with the unpublished tail included. Each Dispatcher delivery then advances it. The rules apply in sequence order:

| Fact | Effect |
| --- | --- |
| `branch/start` | No loop. Not inside a turn. |
| `session/forked` | No loop. If one was in force, its block is still live in the fork's context; remember that (§4.4). |
| set block | The loop: its prompt, its interval or none, the set time; this is run 1, queued. |
| run block (not the set's own) | The run count moves to the block's number. The run is queued, and the model's wake is dropped. |
| wake block (paced loop only) | The next run's time. |
| clear block | No loop. |
| `input/consumed` of the latest run | Queued becomes running. |
| `turn/start`, `turn/end` | Inside a turn, or not. At a turn end a running run is done. |
| `input/deleted` of the latest run, still queued | A deleted set never started its loop, so there is no loop. A deleted later run is done and skipped: it was written now, as far as a timed loop's interval goes, and a paced loop has no retry pending. |

Only Repeat's own blocks count. Nothing the user or the model writes as text changes the fold.

### 4.2 Decisions

The part decides at each change of the fold and whenever the next due time arrives:

1. With no loop, if a fork copied one (§4.4), it ends it with reason `forked`. Otherwise it waits.
2. Once seven days have passed since the set, it ends the loop with reason `expired`.
3. In a paced loop whose latest run is done with no wake, it ends the loop with reason `unscheduled`, unless that run's turn failed or was interrupted: then the next run is due one minute after the turn ended, two after a second such run in a row and four after a third, and a fourth in a row ends the loop.
4. Once the next run is due (for a timed loop, an interval after the latest run was written or deleted; for a paced loop, the wake time or the retry of rule 3), the branch is outside a turn, and the latest run is done, it writes the next run. If the branch is still busy, it waits for the turn to end. Runs never overlap, and they never pile up.
5. Otherwise it waits until the next run is due, or the expiry if that comes first.

### 4.3 Timing and the Session

- **Clock.** Decisions use the wall clock. The part never sleeps longer than 30 s at a time, so a computer that slept does not push a run back by the time it slept.
- **Missed runs.** A run that came due while its Session was not loaded runs once when the Session loads again; missed runs are not run one by one. A timed loop's next run then comes an interval later. The daemon does not load Sessions by itself, so after a restart a loop resumes once its Session is opened.
- **Writes.** After a write, the part waits up to 60 s for the written input to come back before it decides again. A failed write is logged and retried after 30 s. While `session.repeat.clear` withdraws a run and writes the stop, the part decides nothing, after finishing a write it has under way; it then waits for the stop to come back as for its own writes, so the queue's deletion neither ends the loop on its own nor lets a run in before the stop.
- **Hold.** While a loop is in force, the part holds its Session (`SessionLifecycle::take_hold`), so the loop keeps running when no window shows the Session. A hold never delays or refuses a close. The part drops the hold when the loop ends.

### 4.4 Forks and child branches

A forked Session copies its source's facts, including a loop block in force. That loop does not run in the fork: the fold drops it at `session/forked`. Its block is still live in the fork's context, though, so the model there would believe a loop is running. Once the fork's branch is active, the part writes one clear with reason `forked`, which retires the block. The fork's model is told that the loop belongs to the Session it was forked from. The web workspace shows nothing for this clear.

A child branch reads only its own facts, so it starts with no loop. The loop block it inherits names the branch the loop belongs to (`branch="main"`), and `schedule_wakeup` in the child answers that no loop is running there.

## 5. Web workspace

`RepeatFold` (`web/src/repeat.ts`) folds the same blocks from the main line's events. The web client reads no loop state from the App Server.

- **Loop bar** (`LoopBar.vue`, above the composer while a loop is in force):
  - Shows `循环`, the pace (`每 5 分钟` or `由模型定时`), the prompt, the run count and the next run (`下次 02:31（10 分钟后）`), refreshed every 15 s.
  - When the next run is already due, the bar says it comes after the turn in flight (`本轮结束后运行下次`), or that it is about to start (`下次即将开始`).
  - A paced loop with no wake yet says the model will schedule the next run while a run is in flight (`由模型安排下次`), and that it is waiting for the model otherwise (`等模型安排下次`).
  - Expanding the bar shows the whole prompt, the model's latest reason, and when the loop ends by itself.
  - `停止` calls `session.repeat.clear`. The bar needs a live connection and the method.
- **Runs.** Each run's message carries the label `循环 · 第 N 次`.
- **Ends.** The end of a loop is a line in the timeline:
  - `循环已停止` (user)
  - `模型结束了循环：<reason>` (model)
  - `循环已结束：上一次运行没有安排下次` (unscheduled)
  - `循环已满 7 天，自动结束` (expired)
  - nothing (forked)
- **Tool rows.** `schedule_wakeup` shows as `安排下次运行 <reason>` or `结束循环 <reason>` in the work rows.
- **Suggestions.** Prompt suggestions are not offered while a loop is in force, because the next message is the loop's.

## 6. Not covered

- The TUI has no `/loop`. Its transcript shows each run's prompt as a user message and shows nothing for wake and clear inputs.
- There are no cron expressions or clock times. [Scheduler](Scheduler.md) runs jobs on a schedule, each in its own Session.
- A loop runs only while the Lacus daemon runs and its Session is loaded. Nothing loads the Sessions of open loops when the daemon starts.
- A branch has at most one loop, and the web workspace starts loops only on the main line.

## 7. Security

Repeat writes only `input/message` on the branch it serves. A run is the user's prompt again, under the Session's Permission and Approval policy; a loop grants no authority. Neither the user nor the model can forge a Repeat block: the operator's input entry takes no raw blocks, and Repeat escapes the prompt and the reason it puts in its own blocks. `schedule_wakeup` is admitted under `session`. A loop's cost is bounded: one loop per branch, one run in flight, at least a minute between runs, and an end after seven days.

## 8. Rule check

Rules: [principles §1 and §4](../../architecture/rust-agent/principles.md), [ADR 002](../../adr/002-plugin-scope.md) D1–D5.

| Rule | How this document complies |
| --- | --- |
| §4.1 Command events for others' state | Every change of the loop is an input Repeat consumes itself. Repeat never deletes or applies inputs: `session.repeat.clear` asks InputQueue to withdraw a queued run through the queue's own command (`input/withdraw`), and Repeat reads `input/consumed` and `input/deleted`. |
| §4.2 No recall after handoff | Repeat recalls no run a turn has taken: `session.repeat.clear` withdraws only a run InputQueue still holds, and a run handed to Loop runs once; a later clear ends only the runs after it. |
| §4.3 Only before callbacks, never block | Not applicable: Repeat registers no before callback; its tool and methods check only their own input and whether a loop is in force. |
| §4.4 No business meaning in core | No change to Timeline, Dispatcher, InputQueue or Loop; the blocks are ordinary raw blocks under one ordinary key. |
| §4.5 Batch | The fold advances over every delivered fact in sequence order; the branch part decides in its own task from the consumed fold only. |
| §4.6 Context only from handed-off events | Loop blocks and runs reach the model only once adopted; a deleted set never starts its loop. |
| §4.7 Public events and services only | Repeat reads only the public contracts of `branch/start`, `session/forked`, `input/*` and `turn/*`, writes through `Branch::input`, and the Session part reads `RepeatLoop` through the branch facade. |
| §4.8 Requirements to mechanism owners | None; §9. |
| §4.9 Only facts later decisions use enter the Timeline | Each input is model context and an input to the fold; the fold, the hold and the pending write stay in memory and are rebuilt from facts. |
| §1 Capability and App Server boundary | Both parts are Capabilities in their own crate, installed by the `lacus` profile; Rpc only dispatches `sessionMethods`. |
| ADR 002 D1 Scope | The tool and the methods are Session services; the loop, its fold and its decisions are branch state. |
| ADR 002 D2 No wiring modules | Repeat registers its own method namespace and tool; nothing names Repeat. |
| ADR 002 D3 Scope dependencies | The branch part depends on branch services and the enclosing Session's `SessionLifecycle` and `TreeCommands`; the Session part depends on no branch service and reads a branch's `RepeatLoop` per call. |
| ADR 002 D4 Configuration | No configuration: the limits are part of the contract. |
| ADR 002 D5 Language-neutral contracts | The tool, the methods and the block formats are language-neutral; `text.rs` is their Rust spelling. |

## 9. Requirements raised to mechanism owners

None.
