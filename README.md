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

## Use

```
/review-pr 412                 # Claude Code
/review-pr https://github.com/org/repo/pull/412 focus on the retry logic
```

In Codex, ask it to use the `review-pr` skill on a PR.

## harkness

The queue for all of it, in the terminal. It reads GitHub through `gh`, so it works with every
host you've run `gh auth login` for.

```bash
cargo install --path harkness   # needs Rust; puts `harkness` on your PATH
harkness                        # open the queue; ? shows the keys
harkness sync                   # fetch once and print the queue
harkness add <PR url>           # add any PR to review
```

Settings go in `~/.config/agent-harkness/config.toml`; every key is optional:

```toml
hosts = ["github.com"]
poll_seconds = 60
title_max = 48              # longer titles are cut in the list
snooze_hours = 4
ignore_authors = []         # besides bots, whose activity never counts as new
```

## Your data stays local

This repo holds only generic rules, skills and tools. Everything the harness learns or stores
(findings, decisions, personal rules) lives on your machine under `~/.local/share/agent-harkness/`
and `~/.config/agent-harkness/`. Installer backups go to `~/.local/state/agent-harkness/`.

## Credits

Sections 1–4 of `global-rules/AGENTS.md` come from
[andrej-karpathy-skills](https://github.com/multica-ai/andrej-karpathy-skills) (MIT), based on
Andrej Karpathy's notes on LLM coding pitfalls.
