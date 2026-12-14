# 023: The auto preset

Decision status: Proposed. Revised 2026-12-10: the review blocks the calls it does not admit
instead of asking about them (D2, D3, D6), as Claude Code's auto mode does. Revised 2026-12-11: the
model is told while its branch is in `auto` (D7), and a command that only reads inside the workspace
is admitted by rule, without the review model (D8). Revised 2026-12-15: D8's rule lives with
Permission, which applies it under the other presets that ask
([ADR 024](024-read-only-commands.md)).

## Context

[ADR 022](022-the-ask-preset.md) leaves four presets. `workspace-write` asks for every command and
other non-file call, and `full-access` asks for nothing. Users want a mode between them, as coding
agents now offer: routine calls run without a card, risky ones do not run, and the user is rarely
asked. Claude Code's auto mode reviews such calls with a model before they run, blocks the ones it
does not admit and falls back to asking only after repeated blocks.

A plugin can already advise on an admission ([Hooks A.6.1](../design/plugins/Hooks.md#a61-tool-advice-in-permission)),
but advice is asked beside the other advisors and cannot see them. A review that runs beside them
would re-ask calls another advisor already allowed (an allowed computer-use app, a hook's allow)
and record approvals that a later advisor overturns.

## Decision

### D1. A fifth preset, `auto`

`auto` keeps the `workspace-write` boundary and decisions: the same file facts, the same denials
and the same questions. A question that would reach the user is first put to the reviewers
registered with the branch's Permission (D2). Without a reviewer `auto` decides as
`workspace-write`. The [AutoReview](../design/plugins/AutoReview.md) plugin is the reviewer that
answers under `auto`.

### D2. Review after the advice

Permission asks its reviewers after it folds the advice, and only for its own ask that no advisor
answered. A call Permission or an advisor allowed or denied is not reviewed, and neither is an
advisor's ask, such as a hook's or computer use's question about a new app: it is that advisor's
question for the user. Reviewers are asked in name order
until one answers. A reviewer admits the call, blocks it with a reason the model reads, or leaves
the ask to the user with its own reason. A block is a deny: the call fails without a card. An
error, a withdrawal or no answer leaves the ask as it was. AutoReview blocks only calls a model
made; a call no model made, such as the user's own command, keeps its ask.

### D3. Calls never run on a review

Under `auto` some calls never run on a review model's word: a model's call is blocked and any
other asks. They are: deleting outside the
workspace or the workspace itself, force pushes and remote branch deletions, running as another
user, changing system or user configuration, running code piped from the network, and reading
configuration or credential files in the home directory. AutoReview's design keeps the list; it may
grow stricter, never looser.

### D4. Every admitted call is recorded

A call the review admits writes `auto-review/allowed` on its branch before it runs, with the call
id, tool, reason and model. It is the authorization of record for that call, as
`approval/respond` is for the user's answer. A call whose record cannot be written keeps its ask.
A blocked call writes `auto-review/blocked` the same way, so clients can mark it; the block stands
without its record.

### D5. Rank, name and surfaces

The presets rank `read-only < ask < workspace-write < auto < full-access`; caps, containment and
the Scheduler and Workflow bounds compare in that order. The protocol name is `auto`. Every surface
that lists the presets lists five: the CLI `--permission` flag and `/permissions`, ACP modes, hook
payloads' `permission_mode`, the Scheduler and Workflow schemas and the plugin types. Clients
present `auto` as Auto and `full-access` as Full access.

### D6. Repeated blocks ask the user

So that a model is not stuck behind blocks, three in a row make the next call that would be
blocked ask the user instead, and the run starts over; after twenty on a branch every such call
asks. An admitted call ends a run. The counts belong to the branch's reviewer and start over when
it loads.

### D7. The model is told

A review only answers the calls that reach it; a model that does not know the mode still stops to
ask the user before routine choices. So, as Claude Code's auto mode reminds its model, a branch
entering `auto` gets a keyed input block saying that the user chose to be interrupted rarely: carry
routine choices through and name the assumptions, ask only for decisions that are the user's or
when stuck, expect blocked calls to fail with a reason, and still leave destructive or shared
actions to the user's explicit request. Leaving `auto` writes a retired block saying calls ask
again. The block is the fact: the reviewer reads the branch's newest one back when it loads, and
writes only when the mode changes. Its text is in [AutoReview §5](../design/plugins/AutoReview.md#5-model-facing-texts).

### D8. Read-only commands are admitted by rule

Listing a directory, reading a file or asking `git` for the status is the step a coding agent takes
most often, and a review of it costs a model call with nothing to weigh. So AutoReview admits an
`exec` call that only reads files inside the workspace by a rule on the command's text, without the
review model, as Claude Code runs read-only commands without asking. The rule is an allowlist that
errs toward the review: plain commands from a fixed list, no option that writes or runs a program,
and every path settled inside the workspace. Reserved calls (D3) are checked first. The admission is
recorded as D4 says, naming the rule in place of a model. [AutoReview §3.3](../design/plugins/AutoReview.md#33-read-only-commands)
describes the list; its code is in
[read_only_command.rs](../../crates/lacus-agent-capabilities/src/read_only_command.rs), shared by
AutoReview and Permission ([ADR 024](024-read-only-commands.md)). It may grow stricter, and a
looser one is a revision of this decision.

## Consequences

- ADR 018 D1 lists five presets and ADR 022 D2's rank gains `auto`. Their other decisions are
  unchanged.
- A record or request naming `auto` cannot be read by a build from before this decision, whose
  preset parsing is strict. In the current alpha that is accepted rather than migrated.
- A review costs one model call per question and holds the call until it answers, for at most the
  reviewer's timeout. A read-only command (D8) costs none.
- A blocked call fails with the review's reason. The model reads it and takes another way or tells
  the user what it needs; the user may also choose another preset.
- Plan mode is unchanged: it switches to `read-only` and restores the preset it replaced, `auto`
  included; the model reads auto mode as off while it plans and on again after.
- A branch in `auto` keeps one more block in context, a few hundred tokens, and its model asks
  the user less often on its own.
