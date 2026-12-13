---
name: security-review
description: Review code changes for security vulnerabilities (the uncommitted changes, or the branch's commits that are not on the main line) and report only findings an attacker could use, each with severity, location, exploit path and fix. Use when asked for a security review, a security audit of changes, or to check a diff for vulnerabilities.
---

# Security review

Find the vulnerabilities in the changes that an attacker could actually use. Report a finding only
when you can tie it to a concrete path from input an attacker controls to a harmful effect: a short
list of real findings is worth more than a long list of possibilities.

## Scope

1. Run `git status`, `git diff` and `git diff --cached`, and read untracked files directly. If
   nothing is uncommitted, review the commits on the current branch that are not on `main` or
   `master` (`git log` and `git diff` against the merge base). When the user names a focus, a path
   or a commit range, review that instead.
2. Change no files. Run nothing that writes, deploys, or sends data off the machine.

## Method

1. **Learn the context.** Read the code around each change: where its inputs come from (requests,
   files, environment, other services, the user), which of them an attacker controls, what the code
   trusts, and the controls the project already uses for the same concern (validation, escaping,
   authorization checks, sandboxing). A change that skips a control the rest of the code applies is
   a strong lead.
2. **Trace the data.** Follow each input the change touches to where it is used: queries, shell
   commands, file paths, templates and HTML, redirects, deserializers, outbound requests, logs,
   responses and permission checks.
3. **Check every class that applies:**
   - Injection: SQL and NoSQL, shell commands, path traversal, templates, header and log injection.
   - Authentication: bypasses, missing or weak checks, token and session handling.
   - Authorization: missing or wrong checks, direct object references, privilege escalation,
     tenant isolation.
   - Web: cross-site scripting, cross-site request forgery, open redirects, permissive CORS.
   - Server-side request forgery, unsafe deserialization, prototype pollution, XML external entities.
   - Secrets and personal data: credentials or keys in code, config or logs; personal data exposed
     in responses or logs or sent to third parties.
   - Cryptography: weak algorithms, predictable randomness for security values, hand-rolled
     schemes, signatures or certificates not verified.
   - Unsafe defaults: debug modes, broad file or network permissions, checks turned off.
   - Dependencies the change adds or upgrades that have known vulnerabilities, and install scripts
     that run code.
   - Races on a security check (time of check to time of use), and resource exhaustion an
     unauthenticated user can trigger.
4. **Try to refute each candidate.** Before reporting one, look for what would stop the attack:
   validation upstream, the framework's escaping, an authorization layer, callers that are trusted
   only. Drop the candidate when you find one; when you cannot tell, list it as needing a human
   check.

## Leave out

- Style, performance and ordinary bugs with no security effect.
- Issues with no input an attacker controls, issues only in tests, and best-practice advice (such
  as "add rate limiting") without a concrete exploit.
- Findings in code the change does not touch, unless the change makes them reachable.

## Report

Write the report in the language the user writes in. Open with a one-line verdict. Then give the
findings as one `findings` block (see Review findings in your instructions), most severe first and
the candidates you could not settle after them, each with:

- `severity`: critical, high, medium or low.
- `file` and `line`: where the vulnerability is.
- `title`: the vulnerability, in one sentence.
- `failure`: the concrete exploit: what an attacker sends, where it flows, what happens, and why the
  severity fits it.
- `fix`: the change that closes it, in the project's own idiom.
- `unsure`: true for a candidate you could not settle, its `failure` saying what would settle it.

If you find nothing, say so and name what you checked.
