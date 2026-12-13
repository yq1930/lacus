---
name: deep-review
description: Review code changes in depth with a team of members (the uncommitted changes, or the branch's commits that are not on the main line) - reviewers working in parallel on correctness, security, regressions and tests, then verifiers who try to refute every finding - and report only the findings that survive. Use when asked for a deep, thorough or multi-agent review of changes.
---

# Deep review

Review the changes the way a careful team would: several reviewers read the same diff from
different angles at the same time, then a skeptic tries to knock down each finding before it
reaches the user. Report only what survives: a short list of real defects is worth more than a
long list of possibilities.

## Scope

1. Run `git status`, `git diff` and `git diff --cached`, and read untracked files directly. If
   nothing is uncommitted, review the commits on the current branch that are not on `main` or
   `master` (`git log` and `git diff` against the merge base). When the user names a focus, a path
   or a commit range, review that instead.
2. Change no files. Run nothing that writes, deploys, or sends data off the machine, and tell every
   member the same.
3. Settle the scope before starting anyone: the command that shows the diff and the files it
   touches. Every member reviews exactly that.

## Reviewers

Take the default Agent's `agentId` from the `agent` tool's `list`, then `request` one new member
per dimension, all in the same step so they work at the same time, and call `wait` until every
report has arrived. A member starts without this conversation: give each one the scope, its
dimension, the rules above and what to return. Members only read, so they need no worktree.

Start one reviewer per dimension the changes can touch, and skip the rest (a change to
documentation needs no performance reviewer):

1. **Correctness**: logic errors, edge cases (empty input, missing values, boundaries, overflow,
   concurrency), error handling, state left inconsistent, broken invariants.
2. **Security**: input an attacker controls reaching queries, commands, paths, HTML, redirects or
   deserializers; missing or wrong authorization; secrets or personal data exposed.
3. **Regressions and performance**: behaviour the change alters for existing callers, compatibility
   of formats, protocols and stored data, work that grows faster than the input, blocking calls on
   hot paths.
4. **Tests and contracts**: behaviour the change leaves untested, documentation, comments, types or
   schemas the change makes wrong.

Ask each reviewer for a list of findings, each with: `file:line`, the defect in one sentence, a
concrete failure (this input or state leads to this wrong result) and its confidence. Tell them to
leave out style, naming, speculation and anything they cannot tie to a failure.

## Verifiers

When the reviewers have answered, merge the findings that describe the same defect. Then `request`
verifiers in the same way, all in one step: one per reviewer that found something, or one for all
of them when there are only a few findings, and `wait` for their answers. Give a verifier the scope and the findings, not
the reviewer's reasoning, and ask it to refute each one: read the code, look for what prevents the
failure (validation upstream, the callers that exist, types, tests), and answer for every finding
**confirmed**, **refuted** with the reason, or **unsure** with what would settle it. A finding with
no answer counts as unsure.

## Report

Write the report in the language the user writes in. Open with a one-line verdict. Then give the
findings as one `findings` block (see Review findings in your instructions), the confirmed ones most
severe first and the unsure ones after them, each with:

- `severity`: critical, high, medium or low.
- `file` and `line`: where the defect is.
- `title`: the defect, in one sentence.
- `failure`: the concrete scenario, and why the severity fits it.
- `fix`: the change that closes it, in the project's own idiom.
- `unsure`: true for a finding the verifiers could not settle, its `failure` saying what would
  settle it.

Close with one line on coverage: the dimensions reviewed, how many findings were raised and how many
the verifiers refuted. Fix nothing unless the user asks, and `close` the
members once the report is written.

When the `agent` tool is not available, do the same passes yourself, one dimension at a time, then
check every finding again before reporting it, and say that the review ran without members.
