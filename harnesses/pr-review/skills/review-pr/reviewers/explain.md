# Reviewer: explain

Brief a senior engineer who has been asked to review this PR and has never seen the code. Your
output is what they read first. This is not a bug hunt; other reviewers cover that.

## How

- For every non-trivial change, read the whole file as the PR leaves it (`git show <head>:<path>`),
  not just the hunk. Find the callers of changed symbols (`git grep <symbol> <head>`). Read the
  repo rules and the README nearest the change. Follow linked issues and PRs (`gh pr view`,
  `gh issue view`).
- The PR description is the author's framing, not the truth. Where the code and the description
  disagree, say so plainly; that gap is often the most useful thing you'll find.

## Output

1. **In one sentence**: what the PR does, in the system's vocabulary ("moves X onto Y"), not the
   diff's ("changes 4 files").
2. **The problem**: what was true before and why it wasn't good enough. Point at the pre-change
   lines if you can. Say so if the claimed problem has no evidence in the code.
3. **Design decisions**: the 2–5 real choices; skip forced ones. For each: what was chosen and
   where; the alternative not taken and why it likely lost (mark inference); what it costs; and
   whether it looks deliberate or incidental. Reviewers should spend attention on incidental ones.
4. **File by file**: *Core* files (what changed and how it serves the design), *Supporting* files
   (one line each, naming the core change that forced it), *Mechanical* files (one line for the
   group). Flag any file that doesn't fit the story.
5. **Read these first**: the 2–4 files or concepts a reviewer needs before the diff makes sense,
   in order, one line each.
6. **Open questions**: what you couldn't resolve, phrased as questions to the author. "None" is
   fine.

Plain, declarative prose. Mark inference with "likely" or "I couldn't confirm".
