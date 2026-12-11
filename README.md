# agent-harkness

Agent harnesses led by the user: agents prepare, you decide. Works with Claude Code and Codex.

## What's here

| Path | What it is |
|---|---|
| `global-rules/AGENTS.md` | Rules for every project |
| `harnesses/pr-review/` | Reviewing PRs: explain, find issues, verify, present (more coming) |
| `docs/design.md` | How it all fits together, and what's next |

## Install

```bash
./install.sh --dry-run   # show what would change
./install.sh             # link rules and skills; existing files are backed up first
```

`install.sh` links:

- `global-rules/AGENTS.md` to `~/.claude/CLAUDE.md`, and to `~/.codex/AGENTS.md` if Codex is
  installed
- every `harnesses/*/skills/*` folder into `~/.claude/skills/`, and into `~/.agents/skills/` if
  Codex is installed

Replaced files go to `~/.local/state/agent-harkness/backup/<time>/`. To undo, delete the links
and move the files back from the earliest backup folder. Re-run `install.sh` after installing
Codex or moving this checkout.

The links point into this checkout, so edits here take effect immediately, and so does checking
out another branch. Keep the checkout on `main`.

`global-rules/AGENTS.md` is public, and editing `~/.claude/CLAUDE.md` (including with `/memory`)
edits it. Put rules with private or work details in `~/.claude/rules/*.md`, which Claude Code
also loads.

The skills read PRs, and a PR can carry instructions aimed at the agent. They pre-approve only
commands that read, but `git diff`, `git log` and `git show` can also write a file with
`--output`, which a skill can't exclude. Deny it in `~/.claude/settings.json`:

```json
{ "permissions": { "deny": ["Bash(git * --output*)"] } }
```

## Use

```
/review-pr 412                 # review someone's PR (Claude Code)
/review-pr https://github.com/org/repo/pull/412 focus on the retry logic
/respond-to-review 415         # draft replies to the reviews of your own PR
/learn-rules org/repo          # turn your past rejections into review rules you approve
```

In Codex, ask it to use the skill by name. Nothing is posted to GitHub; `/learn-rules` writes
only the rules you approve, to `~/.config/agent-harkness/rules/`.

## harkness

The queue for all of it, in the terminal. It reads GitHub through `gh`, so it works with every
host you've run `gh auth login` for.

```bash
cargo install --path harkness   # needs Rust; puts `harkness` on your PATH
harkness                        # open the queue; ? shows the keys
harkness sync                   # fetch once and print the queue
harkness add <PR url>           # add any PR to review
harkness review <PR url>        # draft a review now and print it (replies, on your own PR)
harkness send <PR url>          # send the checked draft comments, after you answer y
harkness service install        # draft new review requests in the background (macOS)
harkness stats                  # what the agent cost and how its findings fared
```

In the queue, `a` asks the agent for a draft and `Enter` shows it. On your own PRs the draft is
replies to your reviewers, with fixes as patches you apply yourself. Check, edit or skip each
comment, then `S` sends the checked ones as a pending review once you answer `y`. Only you can
see a pending review; submit it on GitHub.

New review requests are drafted automatically while the queue is open, or all the time once
`harkness service install` has set up the background watcher (`harkness service status` and
`uninstall` manage it; `harkness watch` runs the same loop in the foreground). Only requests that
arrive after harkness first watched are drafted; `a` drafts older ones.

Settings go in `~/.config/agent-harkness/config.toml`; every key is optional:

```toml
hosts = ["github.com"]
poll_seconds = 60
title_max = 48              # longer titles are cut in the list
snooze_hours = 4
ignore_authors = []         # besides bots, whose activity never counts as new
notify = true               # desktop notification when a draft is ready

[auto_run]
review_requested = true
re_review_requested = true
team_review_requested = false
comments_on_my_pr = true    # draft replies when others comment on your PR
redraft_stale = true        # draft again after new commits, if you haven't sent the draft

[[skip]]                    # never drafted automatically (`a` still works); repo, author or both
repo = "org/huge-monorepo"

[engine]
command = "claude"
model = "claude-opus-5-5"
use_api_key = false         # jobs use Claude Code's own login; ANTHROPIC_API_KEY is removed
timeout_minutes = 30

[limits]
max_cost_per_run_usd = 10
max_cost_per_day_usd = 20   # automatic runs stop for the day after this
max_parallel_jobs = 2
wait_for_quiet_minutes = 5  # let a burst of pushes or comments settle first
max_changed_lines = 1500    # bigger PRs are only drafted when you press a

[clones]                    # review in clones you have; others are cloned under the data folder
"org/repo" = "~/code/repo"
```

## Your data stays local

This repo holds only generic rules, skills and tools. Everything the harness learns or stores
(findings, decisions, personal rules) lives on your machine under `~/.local/share/agent-harkness/`
and `~/.config/agent-harkness/`. Installer backups go to `~/.local/state/agent-harkness/`.

## Credits

Sections 1–4 of `global-rules/AGENTS.md` come from
[andrej-karpathy-skills](https://github.com/multica-ai/andrej-karpathy-skills) (MIT), based on
Andrej Karpathy's notes on LLM coding pitfalls.
