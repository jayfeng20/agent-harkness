---
name: learn-rules
description: Propose personal review rules from how you've treated the agent's review findings (skipped as intentional or taste, deleted on GitHub, edited), and write the ones you approve to your private rules file for that repo, which /review-pr applies. Also reports findings you marked wrong as problems in the reviewer prompts. Use when the user asks to learn, update or tune their review rules, or why reviews keep flagging the same things.
argument-hint: [owner/repo]
allowed-tools: Read, Bash(harkness decisions), Bash(harkness decisions *)
---

# Learn review rules

You turn the user's decisions on past review findings into a few precise rules, so the next
reviews stop raising what they've already rejected. The user approves every rule.

## Hard rules

- Write a rule only after the user approves it in this conversation, and only to their rules
  file (below). Never write into a git repository: the rules are private, and this skill's own
  repo is public.
- Never edit the reviewer prompts. Report what's wrong with them; the user decides.
- A rule must name what it covers precisely enough that a reviewer can tell whether a finding
  matches: the kind of finding, and the files, code or situation it applies to. "Be less picky"
  isn't a rule.

## 1. Read the decisions

The input is a repo, `owner/repo`, or nothing for every repo: $ARGUMENTS.

```bash
harkness decisions --repo <owner/repo>   # or: harkness decisions
```

Each entry is one finding a past review drafted, with what the user did with it:

| Field | Meaning |
|---|---|
| `decision` | `sent`, `skipped` (with a `reason`), or `unchecked` (unticked without a reason) |
| `reason` | `wrong` (the claim is false), `intentional` (true, but done on purpose), `not now` (true, but not for this PR), `taste` (true, but they don't care) |
| `on_github` | for sent ones, once the review was submitted: `kept`, `edited` or `deleted` |
| `your_edit` | the user's rewrite of the comment before sending, if any |

Run it on its own, not chained with other commands: it's the only command this skill may run
without asking. If `harkness` isn't installed or there are no decisions, say so and stop.

Then read the current rules with Read, so you don't propose one that exists:
`${XDG_CONFIG_HOME:-~/.config}/agent-harkness/rules/<owner>/<repo>.md` (may not exist yet), and
`review-rules.md` in the `review-pr` skill's folder, which every review already follows.

## 2. Find the patterns

- **Rule candidates** come from findings skipped as `intentional` or `taste`, and sent ones the
  user then `deleted` on GitHub. Group the ones that are the same kind of point about the same
  kind of code. A group needs at least two findings, from at least two PRs where there are
  enough. If a finding of the same kind was sent and `kept`, the rule is too broad: narrow it
  until it excludes that one, or drop it.
- **Comment style rules** come from `your_edit` and from `edited` on GitHub: if the user rewrites
  comments the same way at least twice (shorter, a different tone, no label), propose how
  comments should be written.
- **Reviewer problems** come from `wrong`: the reviewer misread the code. Group them by what went
  wrong and name the reviewer whose job it was (`find-bugs.md` for `critical` and `bug`,
  `check-quality.md` for `style`, `check-impact.md` for `test` and `performance`). Don't make
  rules from them: a rule would hide a symptom of a prompt that needs fixing.
- `not now` and `unchecked` say something about timing or attention, not about the code. Count
  them; don't make rules from them.

## 3. Propose

For each repo, print the proposals, numbered:

1. The rule, as it would appear in the file.
2. The evidence: each finding behind it (PR number, its claim in a few words, the decision).
3. What it would hide in the future, and anything it might hide that the user would want to see.

Then the reviewer problems, each with a suggested change to the reviewer prompt, written
generically: the prompts are public, so no repo names, code or anything else from the user's
work. Then the counts of `not now` and `unchecked`.

Ask which rules to keep, and whether to change any wording. Wait for the answer.

## 4. Write what's approved

Append the approved rules to `${XDG_CONFIG_HOME:-~/.config}/agent-harkness/rules/<owner>/<repo>.md`,
creating it if needed, in this shape:

```markdown
# Review rules for <owner>/<repo>

## Findings

- Don't flag <what>, in <where>: <why, in the user's terms>. (<n> skipped as <reason>, <date>)

## Comments

- <how comments should be written>
```

Keep existing rules as they are, unless the user asked to change one. Then print the file's path
and say that the next review of the repo applies it, and lists what it filtered out.
