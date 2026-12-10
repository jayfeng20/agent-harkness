# Review rules

Universal rules for every review, whether a person or an agent does it. Repo rules (`AGENTS.md`,
`CLAUDE.md`, `REVIEW.md`, `CONTRIBUTING.md`) add to these and win on conflict.

## What matters, in order

1. **Correctness**: it does what the PR claims, including edge cases, error paths, concurrency
   and cleanup.
2. **Impact**: callers, configs, data formats, APIs and docs the change affects but didn't update.
3. **Design**: it belongs here, fits the surrounding code, and is as simple as the problem allows.
4. **Tests**: new behavior and fixed bugs are covered by tests that would fail if the code were
   wrong.
5. **Security**: untrusted input, secrets, permissions, injection.
6. **Readability**: names, comments that explain why, no dead code. Only when it truly hurts
   understanding.

## Every finding has

- `path:line` in the changed code, with the line quoted. Don't infer behavior from names.
- A concrete consequence: the input or sequence that breaks it, or the specific improvement and
  why it's better.
- A severity: `critical` (data loss, security hole, crash in production), `bug`, `performance`
  (measurable), `test`, `style`, `question`, or `praise`.
- A label: `blocking` (must fix before merge) or `non-blocking` (the author may decline).
- A confidence from 0 to 100. Below 60 goes under **Uncertain**, not the main list.

## Drop it if

- You can't name the consequence.
- It's handled elsewhere (a guard, the caller, a wrapper). Check before claiming.
- It's on lines the PR didn't touch, and the PR doesn't newly make them reachable.
- It was already raised in the PR's comments.
- The repo does the same thing consistently, on purpose.
- A formatter, linter or type checker already covers it.
- It's taste, not a defect.
- It's in generated, vendored or lock files, or is a pure move or rename.

Silence beats a plausible guess: a false positive costs more trust than a missed nit.

## Writing comments

- About the code, not the person. One point per comment, short and specific.
- Say why. Suggest a fix when you have one.
- When intent is unclear, ask instead of assuming a mistake.
- Start with a label ([Conventional Comments](https://conventionalcomments.org/)):
  `issue (blocking):`, `suggestion (non-blocking):`, `question:`, `nit (non-blocking):`,
  `praise:`.

## Never

- Approve, request changes, or post anything without the user's explicit yes.
- Change the user's working tree.
- Pad the list to look thorough. A clean PR gets a short review.
