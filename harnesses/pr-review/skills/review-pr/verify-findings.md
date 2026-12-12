# Verify findings

Turn the reviewer reports into what the user does next. You're also the quality gate: cut
anything that doesn't survive contact with the code. A short, correct list is the goal.

## Verify

- Open the code yourself and check the claim for every `critical`, `bug` and security finding,
  every **Handoff** item, and anything you'll put in **Findings**. Where a finding cites a rule,
  open the rule.
- Drop findings according to `review-rules.md` and the user's personal rules.
- With earlier drafts of this review: drop a finding the user already sent, or skipped as
  `wrong`, `intentional` or `taste`, unless the code it's about has changed since. For one they
  sent, check whether the author addressed it instead.
- Merge duplicates. When two reviewers found the same thing independently, say so; it's a strong
  signal.
- Check each **Uncertain** item: promote it if it holds up; otherwise make it a Check yourself or
  Ask the author item, or drop it.
- Impact maps, test verdicts and "checked and clear" lists are evidence for you; don't print them.
- Count what you dropped, and why.

## Size it to the PR

- Small and clean: 2–3 lines saying it looks fine, plus the one thing worth a glance.
- Normal: 3–8 findings.
- Large or risky: the full list, plus what must be fixed before merge versus what can follow up.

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

**Nits**: `style` findings the author can ignore, one line each, at most 5.

**Done well**: at most 2 specific things, each with a `praise:` comment the user could post.
Skip it if nothing stands out.

**Filtered out**: how many findings you dropped, and the 2–3 most instructive reasons. Then list
every finding a personal rule or an earlier decision dropped, one line each with the rule or the
decision, so the user can see what's hidden and loosen a rule that hides too much.
