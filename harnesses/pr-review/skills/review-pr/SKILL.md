---
name: review-pr
description: Review someone else's pull request. Explains the PR (problem, design, file by file), runs focused reviewer passes for bugs, quality and impact, verifies every finding, and presents a numbered list. Read-only; never posts to GitHub. Use when the user asks to review a PR or gives a PR number or URL to review.
argument-hint: <PR number | PR URL> [focus notes]
allowed-tools: Read, Grep, Glob, Agent, Bash(gh pr view *), Bash(gh pr diff *), Bash(gh pr checks *), Bash(gh auth status *), Bash(git fetch *), Bash(git diff *), Bash(git show *), Bash(git log *), Bash(git rev-parse *), Bash(git remote *), Bash(git ls-files *), Bash(git grep *)
---

# Review a pull request

You help the **reviewer**, not the author. The reviewer must finish knowing what the PR does
and why, and the few things worth commenting on. Both halves matter equally.

## Hard rules

- Read-only. Never post, comment, approve or request changes on GitHub.
- Never change the user's working tree: no checkout, stash, reset or commit. Read the PR's code
  with `git show <sha>:<path>`.
- `review-rules.md` (in this skill's folder) decides what counts as a finding. Repo rules add to
  it and win on conflict.

## 1. Resolve the PR

The input is a PR number or URL, optionally followed by focus notes: $ARGUMENTS. With no number,
use the current branch's PR (`gh pr view --json number`). If that fails, ask.

```bash
gh pr view <PR> --json number,title,url,state,isDraft,author,baseRefName,headRefOid,additions,deletions,changedFiles,body
```

- If `gh` says you're not logged in for this host, stop and ask the user to run
  `gh auth login --hostname <host>`.
- Stop if the PR is merged or closed. For drafts, say so and continue.
- Work from a clone of the PR's repo. If the current directory isn't one, ask where it is.
- `git fetch origin <baseRefName> pull/<number>/head`, then `BASE=origin/<baseRefName>` and
  `HEAD=<headRefOid>`. The change is `git diff $BASE...$HEAD`.

## 2. Gather context

Keep this light; reviewers read what they need.

- `git diff --stat $BASE...$HEAD` and `git log --oneline $BASE..$HEAD`
- `gh pr view <PR> --comments` (don't repeat points already made) and `gh pr checks <PR>`
- Repo rules: `AGENTS.md`, `CLAUDE.md`, `REVIEW.md` and `CONTRIBUTING.md` at the root and in each
  directory above a changed file; style, testing and known-issues docs; formatter and linter
  configs (what they cover is never a finding). List only files that exist.

Print a 3-line orientation (title, author, size, areas touched) so the user sees progress.

## 3. Run the reviewers

Instructions for each pass are in `reviewers/` in this skill's folder:

| File | Question |
|---|---|
| `explain.md` | What does this PR do, and why? |
| `find-bugs.md` | Will it behave wrongly? |
| `check-quality.md` | Is it written well for this repo? |
| `check-impact.md` | What else does it touch, and is that tested? |

If you can run subagents, start one per reviewer, in parallel and read-only. Give each the PR
metadata, `BASE`/`HEAD` and the read commands above, the diffstat, the list of repo rules, the
path of `review-rules.md`, the user's focus notes, and the path of its reviewer file. Each
returns its report as its final message. If you can't run subagents, do each pass yourself, in
order.

For small PRs (under about 50 changed lines in one area), run only `explain` and `find-bugs`,
and say so.

## 4. Verify and combine

Follow `reviewers/summarize.md`.

## 5. Present

Print, in this order:

1. The explanation, in full. It's what the reviewer reads first; don't compress it.
2. The verdict and the numbered findings from `summarize.md`.
3. Check yourself, Ask the author, Not blocking, and Filtered out.
4. One line saying that nothing was posted to GitHub.

Then stop. Don't offer to fix the code; it's not the user's branch.
