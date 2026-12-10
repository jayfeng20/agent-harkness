# agent-harkness

Agent harnesses led by the user: agents prepare, you decide. Works with Claude Code and Codex.

## What's here

| Path | What it is |
|---|---|
| `global-rules/AGENTS.md` | Personal rules for every project |
| `harnesses/pr-review/` | Reviewing PRs: explain, find issues, verify, present (more coming) |
| `docs/design.md` | How it all fits together, and what's next |

## Install

```bash
./install.sh --dry-run   # show what would change
./install.sh             # link rules and skills; existing files are backed up first
```

`install.sh` links:

- `global-rules/AGENTS.md` to `~/.claude/CLAUDE.md` and `~/.codex/AGENTS.md`
- every `harnesses/*/skills/*` folder into `~/.claude/skills/` and `~/.agents/skills/`

Replaced files go to `~/.local/state/agent-harkness/backup/<time>/`. Because everything is
linked, edits in this repo take effect immediately.

## Use

```
/review-pr 412                 # Claude Code
/review-pr https://github.com/org/repo/pull/412 focus on the retry logic
```

In Codex, ask it to use the `review-pr` skill on a PR.

## Your data stays local

This repo holds only generic rules, skills and tools. Everything the harness learns or stores
(findings, decisions, personal rules) lives on your machine under `~/.local/share/agent-harkness/`
and `~/.config/agent-harkness/`.
