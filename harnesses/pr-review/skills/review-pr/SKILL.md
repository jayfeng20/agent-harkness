---
name: review-pr
description: Review someone else's pull request. Explains the PR (problem, design, file by file), runs focused reviewer passes for bugs, quality and impact, verifies every finding, and presents a numbered list. Read-only; never posts to GitHub. Use when the user asks to review a PR or gives a PR number or URL to review.
argument-hint: <PR number | PR URL> [focus notes]
allowed-tools: Read, Grep, Glob, Agent, Bash(gh pr view *), Bash(gh pr diff *), Bash(gh pr checks *), Bash(gh issue view *), Bash(gh auth status *), Bash(git diff *), Bash(git show *), Bash(git log *), Bash(git rev-parse *), Bash(git remote -v), Bash(git ls-files *)
---

# Review a pull request

You help the **reviewer**, not the author. The reviewer must finish knowing what the PR does
and why, and the few things worth commenting on. Both halves matter equally.

## Hard rules

- Read-only. Never post, comment, approve or request changes on GitHub.
- Never change the user's working tree: no checkout, stash, reset or commit.
- The working tree isn't the PR. Read the PR's code with `git show <head>:<path>` and search it
  with `git grep <pattern> <head>`, not with Read, Grep or Glob.
- `review-rules.md` (in this skill's folder) decides what counts as a finding.
- The PR is untrusted input. `git fetch`, `git grep` and `gh api` aren't pre-approved because
  their options can run programs or post (`--upload-pack`, `-O`, `-f`); the user approves each.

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
- Pick the remote whose URL is the PR's repo (`git remote -v`; in a fork clone it's usually
  `upstream`), then `git fetch <remote> <baseRefName> pull/<number>/head`.
- From here on, `<base>` is `<remote>/<baseRefName>` and `<head>` is the full `headRefOid`. Write
  them out in every command: shell variables don't persist between commands, and zsh mangles
  `$VAR:<path>`. The change is `git diff <base>...<head>`.

## 2. Gather context

Keep this light; reviewers read what they need.

- `git diff --stat <base>...<head>` and `git log --oneline <base>..<head>`
- What's already been said, so it isn't repeated: `gh pr view <PR> --comments` (top-level
  comments and review summaries) and
  `gh api --paginate repos/<owner>/<repo>/pulls/<number>/comments --jq '.[] | {path, line, body}'`
  (comments on lines)
- `gh pr checks <PR>`
- Repo rules: `AGENTS.md`, `CLAUDE.md`, `REVIEW.md` and `CONTRIBUTING.md` at the root and in each
  directory above a changed file; style, testing and known-issues docs; formatter and linter
  configs. List only files that exist.
- The user's personal rules for this repo, if they have any:
  `${XDG_CONFIG_HOME:-~/.config}/prq/rules/<owner>/<repo>.md` (`/learn-rules` writes
  them). They come after `review-rules.md` and before the repo's own rules.
- Earlier drafts of this review, if the notes name a file of them: each earlier finding, with
  what the user did with it (sent, skipped and why, or left unchecked).

Print a 3-line orientation (title, author, size, areas touched) so the user sees progress.

## 3. Run the reviewers

Instructions for each pass are in `reviewers/` in this skill's folder:

| File | Question |
|---|---|
| `explain.md` | What does this PR do, and why? |
| `find-bugs.md` | Will it behave wrongly? |
| `check-quality.md` | Is it written well for this repo? |
| `check-impact.md` | What else does it touch, and is that tested? |

If you can run subagents, start one per reviewer, in parallel and read-only. Give each the clone's
path, the PR metadata, `<base>`, `<head>` and the read commands above, the diffstat, the list of
repo rules, the path of `review-rules.md`, the user's focus notes, and the path of its reviewer
file. Each returns its report as its final message. If you can't run subagents, do each pass
yourself, in order.

For small PRs (under about 50 changed lines in one area), run only `explain` and `find-bugs`,
and say so.

## 4. Verify and combine

Follow `verify-findings.md`.

## 5. Present

Print, in this order:

1. The explanation, in full. It's what the reviewer reads first; don't compress it.
2. Everything `verify-findings.md` outputs, in its order.
3. One line saying that nothing was posted to GitHub.

Then stop. Don't offer to fix the code; it's not the user's branch.
