# agent-harkness

Agent harnesses led by the user: agents prepare, you decide. Works with Claude Code and Codex.

## What's here

| Path | What it is |
|---|---|
| `global-rules/AGENTS.md` | Rules for every project |
| `harnesses/pr-review/` | Reviewing PRs and answering reviews: skills, and `prq`, a terminal queue that runs them |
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
only the rules you approve, to `~/.config/prq/rules/`.

## prq

`prq` is a terminal queue for your PR work that runs these skills in the background: drafts
waiting when you sit down, sent only after you confirm. See
[`harnesses/pr-review/prq/`](harnesses/pr-review/prq/README.md).

## Your data stays local

This repo holds only generic rules, skills and tools. Everything the harness learns or stores
(findings, decisions, personal rules) lives on your machine under `~/.local/share/prq/`
and `~/.config/prq/`. Installer backups go to `~/.local/state/agent-harkness/`.

## Credits

Sections 1–4 of `global-rules/AGENTS.md` come from
[andrej-karpathy-skills](https://github.com/multica-ai/andrej-karpathy-skills) (MIT), based on
Andrej Karpathy's notes on LLM coding pitfalls.
