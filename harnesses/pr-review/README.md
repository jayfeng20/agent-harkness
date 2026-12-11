# pr-review

Reviewing other people's PRs, and later answering reviews on your own.

| Skill | Does | Status |
|---|---|---|
| `review-pr` | Explains a PR, runs reviewer passes, verifies findings, presents a numbered list. Read-only. | ready |
| `respond-to-review` | Drafts replies to the reviews of your PRs, with fixes as patches. Read-only. | ready |
| `learn-rules` | Proposes review rules from your accept and reject decisions | planned (M6) |

## How `review-pr` works

1. Reads the PR, its discussion, CI, and the repo's own rules.
2. Runs four reviewers, in parallel where the agent supports subagents:
   `explain`, `find-bugs`, `check-quality`, `check-impact`.
3. Verifies every finding against the code and drops anything that breaks
   [`review-rules.md`](skills/review-pr/review-rules.md).
4. Prints the explanation, a verdict, numbered findings with ready-to-post comments, and what to
   check yourself.

## How `respond-to-review` works

1. Reads your PR and every point others raised that isn't resolved or answered yet.
2. Checks each against the code at the PR's head and decides: agree (with a patch), done
   (fixed in a later commit), disagree (with the evidence), answer (a question), or ask you.
3. Prints the replies, ready to post as you, and the questions only you can answer. You post
   them and apply the patches yourself; `harkness` can send them as a pending review.

`review-rules.md` holds the universal rules every review follows. Personal rules, kept outside
this repo, will layer on top (see `docs/design.md`).
