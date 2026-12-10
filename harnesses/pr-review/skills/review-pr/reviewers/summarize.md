# Verify and combine

Turn the reviewer reports into what the user does next. You're also the quality gate: cut
anything that doesn't survive contact with the code. A short, correct list is the goal.

## Verify

- For every `critical`, `bug` and security finding, and anything you'll put in **Findings**,
  open the code yourself and check the claim. Where a finding cites a rule, open the rule.
- Drop findings according to `review-rules.md`.
- Merge duplicates. When two reviewers found the same thing independently, say so; it's a strong
  signal.
- Count what you dropped, and why.

## Size it to the PR

- Small and clean: 2–3 lines saying it looks fine, plus the one thing worth a glance.
- Normal: 3–8 findings.
- Large or risky: the full list, plus what must be fixed before merge versus what can follow up.

Never pad.

## Output

**Verdict**: looks good, minor comments, needs changes, or needs discussion (the design is
arguable, not the code). One sentence on why, and a confidence from 0 to 100. Then: "This is an
internal reading, not a GitHub approval."

**Findings**: numbered from 1, most severe first.

| # | Severity | Label | Where | Claim |
|---|---|---|---|---|

Under the table, for each finding: two or three lines of detail, then **Comment:** the text the
user could post, written to the author as `review-rules.md` describes.

**Check yourself**: 2–5 specific things only a person can confirm, each doable in under two
minutes, such as "open the new default at `config.rs:40` and confirm it matches what callers
passed before".

**Ask the author**: questions where the answer changes the review. Zero is fine.

**Not blocking**: nits, one line each, at most 5.

**Filtered out**: how many findings you dropped, and the 2–3 most instructive reasons.
