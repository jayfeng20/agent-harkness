# agent-harkness

Agent harnesses led by the user: agents prepare, the user decides. Nothing leaves the machine
without the user's explicit yes.

## Layout

- `global-rules/AGENTS.md`: the owner's rules for every project. Linked to `~/.claude/CLAUDE.md`
  and `~/.codex/AGENTS.md`. It's public: rules with private details go in `~/.claude/rules/`.
- `harnesses/<name>/`: one harness per folder. Skills live in `skills/<skill>/SKILL.md` (Agent
  Skills format) and are linked to `~/.claude/skills/` and `~/.agents/skills/`.
- `harkness/`: the Rust TUI and watcher. Check changes with `cargo test` and
  `cargo clippy --all-targets`; try them in tmux against a throwaway `XDG_DATA_HOME`.
- `docs/design.md`: decisions, UX and milestones. Update it when a decision changes.
- `install.sh`: links everything. `--dry-run` shows what it would do.

## Rules for working here

- This repo is public and holds no personal or work data: no code, repo names, hostnames,
  people, review data, or rules learned from real PRs. App data and memory live on the machine
  (`~/.local/share/agent-harkness/`, `~/.config/agent-harkness/`). If a tool ever has to write
  data inside the repo, put it under a path listed in `.gitignore`.
- Everything must work in Claude Code and Codex. Rely only on what both support: `AGENTS.md`,
  `SKILL.md` with `name` and `description`, and shell commands. Claude-only extras (such as
  `allowed-tools`) are fine, but nothing may depend on them.
- Skills are used through symlinks, so a skill may only reference files inside its own folder.
  `../` paths break.
- Use plain names: the verb-noun a new reader would guess.
- Keep prompts short. Every line in a skill or rule file is read on every run; cut lines that
  don't change behavior.
- GitHub access goes only through `gh`. Never handle tokens in code.
- After changing `install.sh`, run it with a throwaway home (`HOME=$(mktemp -d) ./install.sh`),
  then with `--dry-run` before a real run.
