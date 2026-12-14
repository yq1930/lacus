# 026: "Always allow" saves a rule for each command that asks

Decision status: Proposed.

## Context

"Always allow" saves one exact allow rule, and the client builds it from `call.input.command`, so
clients offer it only for a simple command
([permission command rules §5.4](../design/appserver/permission-command-rules.md#54-always-allow-client-flow)).
Since [ADR 025](025-command-rules-see-compound-commands.md) an allow rule also lifts an `exec`
script whose other commands only read or are allowed, but no client could save the rules such a
script needs: `cd web && npm test && npm run lint` offered only "Allow once", every time. Claude
Code offers to stop asking for each command of a compound command that asked.

## Decision

### D1. The server proposes the rules

When Approval asks about a call that runs a command, `approval/request` carries `always_rules`
(`alwaysRules` on the wire): the allow rules that let the same call run without a question. For
an `exec` script that ADR 025 reads, it is an exact rule for each command that no allow rule
accepts and that does not only read, with its wrappers taken off (ADR 025 D2), in order and
without repeats; `cd` and read-only commands get none. When every command only reads (the auto
preset does not lift read-only commands, so its review can still send such a script to the user),
it is an exact rule for each command. Otherwise, for a simple command, it is the exact rule for its
words, as clients proposed before. When a rule cannot express a command's words (a word with
whitespace, a quote, a separator or an escape the shell reads differently), the list is empty. The
rules are read when the request is made; an unreadable rules source gives an empty list.

### D2. Clients save what the server proposes

"Always allow" appears when `alwaysRules` is not empty. It saves every proposed rule that is not
already present in one `permission.set_rules` write and then answers `allow`. When the rules are not
the command as written, the option names them. A request without the field, from an older server,
keeps the old client rule for a simple command.

### D3. Scope

Rules stay user-scope and exact, as before; a prefix rule is still a choice the user types in the
TUI. The TUI moves to `alwaysRules` separately.

## Consequences

- `cd web && npm test && npm run lint` offers "Always allow: npm test · npm run lint"; afterwards
  that script runs without a question, and so does another script whose other commands are allowed
  or only read.
- `timeout 60 npm test` saves `npm test`.
- Under auto, `ls && cat README.md` that the review sent to the user offers "Always allow: ls · cat README.md".
- A script with a command that no rule can express offers only "Allow once".
- The `approval/request` timeline event gains an optional field; older events read as before.
