#!/usr/bin/env bash
# Links this repo's global rules and skills into Claude Code and Codex.
# Anything already at a target path is moved to a backup folder first.
# Usage: ./install.sh [--dry-run]
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BACKUP="$HOME/.local/state/agent-harkness/backup/$(date +%Y%m%d-%H%M%S)"
case "$*" in
  "") DRY_RUN=0 ;;
  --dry-run) DRY_RUN=1 ;;
  *) echo "Usage: ./install.sh [--dry-run]" >&2; exit 2 ;;
esac

run() {
  if ((DRY_RUN)); then echo "          would run: $*"; else "$@"; fi
}

# link SRC DEST: back up whatever is at DEST, then point DEST at SRC.
link() {
  local src="$1" dest="$2"
  if [[ -L "$dest" && "$(readlink "$dest")" == "$src" ]]; then
    echo "ok        $dest"
    return
  fi
  if [[ -e "$dest" || -L "$dest" ]]; then
    local saved="$BACKUP${dest#"$HOME"}"
    echo "backup    $dest -> $saved"
    run mkdir -p "$(dirname "$saved")"
    run mv "$dest" "$saved"
  fi
  echo "link      $dest -> $src"
  run mkdir -p "$(dirname "$dest")"
  run ln -s "$src" "$dest"
}

link_skills() {
  local dir="$1" skill
  for skill in "$REPO"/harnesses/*/skills/*/; do
    skill="${skill%/}"
    link "$skill" "$dir/$(basename "$skill")"
  done
}

echo "== Claude Code"
link "$REPO/global-rules/AGENTS.md" "$HOME/.claude/CLAUDE.md"
link_skills "$HOME/.claude/skills"

if [[ -d "$HOME/.codex" ]] || command -v codex >/dev/null 2>&1; then
  echo "== Codex"
  link "$REPO/global-rules/AGENTS.md" "$HOME/.codex/AGENTS.md"
  link_skills "$HOME/.agents/skills"
else
  echo "== Codex: not found, skipped"
fi

if ((DRY_RUN)); then echo "Dry run: nothing changed."; fi
