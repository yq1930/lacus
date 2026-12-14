# 024: Read-only commands run without a question

Decision status: Proposed.

## Context

[ADR 018](018-permission-is-the-preset.md) D1 and [ADR 022](022-the-ask-preset.md) make `ask` and
`workspace-write` ask about every command. `read-only`, which is also plan mode's preset
([Planning](../design/plugins/Planning.md)), refuses every command, so plan mode cannot even run
`git log` or `rg`. Claude Code's built-in read-only commands run without asking in every mode,
plan mode included.

[ADR 023](023-the-auto-preset.md) D8 already admits a command that only reads inside the workspace
under `auto` by a rule on its text. The rule answers what the command can touch, not which preset
is active.

## Decision

### D1. Permission applies the read-only rule under three presets

Permission runs an `exec` call without asking under `read-only`, `ask` and `workspace-write` when,
and only when, D8's rule recognizes it as reading only inside the workspace. The rule moves from
AutoReview to
[read_only_command.rs](../../crates/lacus-agent-capabilities/src/read_only_command.rs), with the
same content, and both use it.

### D2. Order

`disallowedTools` and the user's deny command rules are settled first and still win; the rule only
turns a preset's own question or denial into an allow. After the allow, Hooks and other advisors
are still asked, and can still deny the call or turn it into a question. The recheck after an
answer applies the same rule.

### D3. `auto` is unchanged

Under `auto`, AutoReview's reviewer applies the same rule after its reserved check. `full-access`
already runs every call without asking.

### D4. Preconditions

The rule needs HostPlatform, a POSIX exec shell and an absolute workspace path (the Session's
`cwd`); without them the preset decides as before. Additional directories are not the workspace,
as [AutoReview §3.3](../design/plugins/AutoReview.md#33-read-only-commands) says.

### D5. `cd` is followed where the shell goes

exec's POSIX shell clears `CDPATH` after the login profile and before the command
([HostPlatform](../architecture/rust-agent/plugins/HostPlatform.md)), so `cd name` means the
directory under the command's directory, and the rule follows a `cd` to a bare name as it follows
`./name`. A `cd` may fail, and after `||` it may be skipped, so a command after `;`, a newline or
`||` may run where the script was before the `cd`. Instead of refusing such a script, the rule
checks every command from each directory it may run in, at most 16 at once, and follows a `cd`
only when its operand is a directory inside the workspace from each of them. A `cd` in a
pipeline, with an option, `-`, a directory stack entry or a wildcard is still not followed.

## Consequences

- Plan mode can run read-only commands such as `ls`, `cat`, `rg` and `git status`, `log` or
  `diff`.
- Accept edits shows far fewer approval cards.
- `read-only` no longer refuses every command.
- A user who wants to stop a read-only command writes a deny command rule or names the tool in
  `disallowedTools`.
- The rule reads the command's text and the file system at that moment, so it cannot see what an
  alias, a hook or the repository's configuration makes a listed program do, as AutoReview §3.3
  says.
- `cd src && ls`, `cd src; ls` and `cd src || ls` run without a question.
- A login profile that makes `CDPATH` read-only stops every POSIX command Lacus starts.
