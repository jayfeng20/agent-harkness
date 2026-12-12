# pr-review

Reviewing other people's PRs, and answering reviews on your own.

| Skill | Does | Status |
|---|---|---|
| `review-pr` | Explains a PR, runs reviewer passes, verifies findings, presents a numbered list. Read-only. | ready |
| `respond-to-review` | Drafts replies to the comments addressed to you: reviews of your PRs, with fixes as patches, and replies to your reviews. Read-only. | ready |
| `learn-rules` | Proposes review rules from your decisions on past findings; writes the ones you approve | ready |

The skills work on their own in Claude Code or Codex. [`prq/`](prq/README.md) is a terminal queue
that runs them in the background as PRs come in, and sends only what you approve.

## How `review-pr` works

1. Reads the PR, its discussion, CI, and the repo's own rules.
2. Runs four reviewers, in parallel where the agent supports subagents:
   `explain`, `find-bugs`, `check-quality`, `check-impact`.
3. Verifies every finding against the code and drops anything that breaks
   [`review-rules.md`](skills/review-pr/review-rules.md).
4. Prints the explanation, a verdict, numbered findings with ready-to-post comments, and what to
   check yourself.

## How `respond-to-review` works

1. Reads the comments waiting for your answer: on your PR, every point others raised that
   isn't resolved or answered yet; on someone else's, replies to your review comments and
   mentions of you.
2. Checks each against the code at the PR's head and decides: fix (with a patch, on your PR),
   reply (an answer, a pushback, or a "fixed" the code doesn't bear out), no reply (with why;
   for a "fixed", what it checked), or ask you.
3. Prints the replies, ready to post as you, and the questions only you can answer. You post
   them and apply the patches yourself; `prq` can send them as a pending review.

## How `learn-rules` works

1. Reads your decisions on past findings with `prq decisions`: sent and then kept, edited
   or deleted on GitHub, or skipped as wrong, intentional, not now or taste.
2. Groups repeated `intentional` and `taste` skips (and deletions) into precise rules, and
   repeated edits into rules for how comments are written. `wrong` skips point at a reviewer
   prompt that needs fixing, so they're reported instead.
3. Writes the rules you approve to `~/.config/prq/rules/<owner>/<repo>.md`, which
   `review-pr` applies, listing what each rule filtered out.

`review-rules.md` holds the universal rules every review follows. Personal rules, kept outside
this repo, layer on top (see `docs/design.md`).
