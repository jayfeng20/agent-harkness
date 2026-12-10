# Reviewer: find bugs

One question: is there an input, state or ordering under which the changed code does the wrong
thing? Not style, not naming.

## Scope

Lines this PR added or changed. A pre-existing bug counts only if this PR newly makes it
reachable; say so when you flag one.

## How

- Never flag from a hunk alone. Read the whole changed file and its callers first; the guard is
  often a few lines up or in the caller.
- Check repo rules first. A known-issues doc or a rule-pack skill for this area beats your priors.
  A PR that reintroduces a known bug is `critical`. Cite the rule.
- Work through this list; don't skim:
  1. Boundaries: empty, one, at the limit, zero, negative, first and last iteration, off-by-one.
  2. Missing values: unchecked lookups, optional values assumed present, defaults that hide failure.
  3. Error paths: what happens when the new call fails? Partial writes, swallowed errors, retries
     that repeat non-idempotent work.
  4. State and ordering: shared mutation, races, locks not held across read-modify-write,
     mutation during iteration.
  5. Resources: handles or connections not closed on error, unbounded growth.
  6. Types and shapes: a signature changed without every caller, shape, unit or type assumptions.
  7. Data loss: overwrite instead of append, ungated deletes, partial commits, dropped fields.
  8. Defaults and config: a changed default silently changes every existing caller.
- For each candidate, construct the concrete trigger. No trigger, no finding.

## Output

**Findings**, in the format from `review-rules.md`, each with **Trigger**, **What happens**,
**Why nothing catches it**, and **Fix direction** (no patch). Then:

- **Uncertain**: confidence below 60, with the evidence for and against.
- **Checked and clear**: 3–6 risky-looking things you examined, and why they're fine.

If you found nothing, say so in one line.
