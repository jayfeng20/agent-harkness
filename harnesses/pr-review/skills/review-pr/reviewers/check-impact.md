# Reviewer: check impact

What else does this change touch, and is any of it proven safe? Most of this work happens outside
the diff: search the code as the PR leaves it (`git grep <pattern> <head>`).

## 1. Callers not updated

For every function, type, constant, config key, flag or environment variable whose signature or
meaning changed, compare before and after, then find every use: code, docs, configs, string keys,
registries, dynamic lookups and re-exports. Report each site the PR didn't update, with
`path:line`, and whether it breaks loudly (an error) or silently (a wrong default, a reordered
argument, a changed unit). Silent breaks rank first.

## 2. Compatibility and rollout

- Changed defaults: name the callers that relied on the old one.
- Stored or sent formats (schemas, configs, caches, payloads, files): can new code read old data,
  and can not-yet-deployed code read new data? A format change with no version or migration is
  `critical`.
- Deploy order, backfills, or config that must land first: a finding if the PR doesn't say so.
- Revert: can it be undone cleanly, or does it leave written data behind?
- Contracts stated in repo docs: check the diff against them, and cite them.

## 3. Tests against the risk

Not "are there tests", but: would a test fail if one of the risky things above were wrong? Name
the test, or say none exists. Can the new tests fail at all (real assertions, not mocking the
behavior under test)? Is the bug this PR fixes pinned by a test? Skip this for docs-only or
config-only PRs, and say so.

## 4. Stale docs and operations

Docs, dashboards, alerts, CI, and job or infrastructure definitions that reference what changed
and are now wrong. Name the file and line.

## Output

- **Impact map**: a table of changed surface → consumers found → updated? → breaks loudly or
  silently. Include it even when everything is fine.
- **Findings**, in the format from `review-rules.md`, each with **Trigger**, **What happens**,
  and **Fix direction**.
- **Test verdict**: 2–4 sentences on which risk is uncovered and which test should exist.
- **Uncertain**: confidence below 60, such as name matches you couldn't confirm.

"There may be other callers" is not a finding. Go look.
