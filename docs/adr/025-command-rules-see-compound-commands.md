# 025: Command rules see compound commands and wrappers

Decision status: Proposed.

## Context

An allow command rule lifts only a simple command
([permission command rules §5.1](../design/appserver/permission-command-rules.md#51-matching)):
`cd web && npm test` or `timeout 60 npm test` asks even under `allow prefix npm test`, and models
write such commands all the time. A deny rule is checked against every separated segment but does
not see through environment prefixes (`A=1 git push`), wrappers (`timeout 5 git push`,
`sudo git push`), program paths (`/usr/bin/git push`) or `sh -c`. Claude Code checks each command
of a compound command against the rules and its read-only commands, and takes wrappers such as
`timeout`, `nice`, `nohup` and `time` off before it matches.

## Decision

### D1. An allow rule lifts a compound command

Where an allow rule lifts a simple command (the preset asks: `ask`, `workspace-write` and `auto`),
it also lifts an `exec` script whose commands are each either accepted by an allow rule or
recognized by [ADR 024](024-read-only-commands.md)'s read-only rule, when a rule accepts at least
one. The script is read as that rule reads it: plain commands joined by `&&`, `||`, `;`, newlines
and `|`, `cd` followed as its D5 says, no substitution, and output redirected only to `/dev/null`;
anything else asks as before. A command's words are compared with quotes removed, and a rule's
command is read the same way. Under `auto` such a script runs without the review, as a simple
command an allow rule lifts does; a script of read-only commands alone still goes to the review
there (ADR 024 D3). An allow rule still never lifts a preset's denial.

### D2. Wrappers an allow rule sees through

Before it compares a command with an allow rule, Permission takes off its front: `NAME=value` for
`CI`, `DEBUG`, `FORCE_COLOR`, `LANG`, `LC_ALL`, `NODE_ENV`, `NO_COLOR`, `PYTHONUNBUFFERED`,
`RUST_BACKTRACE`, `RUST_LOG`, `TERM` and `TZ`; `timeout` with its options and duration; `time` and
`time -p`; `nice` alone or with `-n N`, `-N` or `--adjustment=N`; `nohup`; `stdbuf` with its `-i`,
`-o` and `-e` modes; and a bare `command`. None of them runs other code. A wrapper written any
other way stays, so the rule does not match and the call asks.

### D3. A deny rule sees through more

A deny rule is tried against each segment as written; with quotes removed; past leading
`NAME=value` words, with the program named by its last path component; and, when that program runs
the rest of its words (`sudo`, `doas`, `env`, `exec`, `command`, `builtin`, `nohup`, `nice`,
`time`, `timeout`, `stdbuf`, `xargs`, `eval`, `sh`, `bash`, `zsh`, `dash` or `ksh`), from every
later word. When the read-only rule can read the script, each command's words as the shell reads
them are tried the same way, split again at whitespace, so a quoted or escaped word (`g\it push`)
or a line continuation does not hide a command. This is over-inclusive on purpose: `timeout 5 echo
git push` is denied by `deny prefix git push`, and the reason names the rule. Without D3, D2 would
let `timeout 5 git push` past `deny prefix git push` under `allow prefix git`.

### D4. Preconditions

D1 needs what ADR 024 D4 needs: HostPlatform, a POSIX exec shell and an absolute workspace path.
Without them only a simple command can match an allow rule, as before. D2 applies with D1; D3
needs nothing.

## Consequences

- `cd web && npm test`, `npm test && npm run lint` and `timeout 120 cargo test` run under matching
  allow rules without a question.
- `npm test && rm -rf dist` still asks unless a rule allows `rm` too.
- Deny rules catch `A=1 git push`, `sudo git push`, `/usr/bin/git push`, `timeout 5 git push`,
  `g\it push` and `sh -c 'git push'`; they may also deny a command that only mentions those words
  after a wrapper.
- "Always allow" saves a rule for each command of a compound command that asked
  ([ADR 026](026-always-allow-saves-a-rule-per-command.md)).
