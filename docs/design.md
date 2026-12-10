# Design

**harkness** = a harness led by the user. Agents do the preparation (reading, reviewing,
drafting); the user makes every decision. Nothing reaches GitHub or anyone else without the
user's explicit yes.

## Goals

- Always know what's next on your plate: review requests, replies, comments, CI on your PRs.
- Have the work drafted before you look at it.
- Decide quickly, where the context is, and have those decisions teach the reviewer.
- Work in Claude Code (primary) and Codex.

## Pieces

| Piece | What it is | Status |
|---|---|---|
| `global-rules/AGENTS.md` | Personal rules for every project | done |
| `harnesses/pr-review/` skills | `/review-pr`, later `/respond-to-review`, `/learn-rules` | `/review-pr` done |
| `harkness` | One Rust binary: TUI, background watcher, CLI | planned (M2) |

Skills do judgment (reviewing, drafting replies, proposing rules). `harkness` does everything
that needs no judgment and costs no tokens: building the queue, storing findings and decisions,
sending to GitHub, merging rules.

## A day with it

1. Keep `harkness` open in a terminal tab. The **Needs you** tab lists review requests, replies
   on your PRs, failing CI and re-reviews, most urgent first, each with a status.
2. When a new event arrives, the watcher runs the matching job in the background. The status
   moves `new` → `queued` → `drafting` → `draft ready`.
3. Open an item: the PR explanation and numbered draft comments are already there. Toggle,
   edit or reject each comment with keys.
4. Press `S`, then answer `y` to "Send 3 comments to api#412 as a pending review? (y/n)". Review
   them on GitHub and click Submit yourself. Approving and requesting changes stay on GitHub.
5. `harkness` reads back what you kept, edited or deleted, and records it.

## TUI

Tabs: **Needs you**, **Waiting on others**, **FYI**, **Done today**. Columns: #, Type, PR,
Title, From, Waiting, Status. A header shows the watcher, `gh` login, today's spend and the last
sync.

| Status | Color | Meaning |
|---|---|---|
| `new` | blue | Just arrived |
| `queued` | gray | Waiting for quiet, or for a free job slot |
| `drafting` | yellow | Agent running |
| `draft ready` | green | Ready for you |
| `stale` | orange | New activity since the draft; re-drafting |
| `skipped` | dim | Filtered by your rules; `a` runs it anyway |
| `failed` | red | `l` shows the log |
| `pending on GitHub` | cyan | Sent; you still need to Submit |
| `waiting on author` | dim | Submitted; their turn |

| Key | Action |
|---|---|
| `j`/`k`, `↓`/`↑` | Move the cursor |
| `J`/`K`, `⌥↓`/`⌥↑` | Move a task down or up |
| `dd`, then `p`/`P` | Cut a task, paste below or above |
| `gg`/`G`, `u` | Top or bottom, undo |
| `Tab`, `Shift-Tab` | Switch tabs |
| `Enter`, `space` | Open details, toggle a comment between post and skip |
| `e` | Edit a comment in `$EDITOR` |
| `r` | Rejection reason: **w**rong, **i**ntentional, **n**ot now, **t**aste |
| `S` | Send checked comments as a pending review, only after a `y` to the confirmation prompt |
| `o`, `yy` | Open in browser, copy link |
| `x`, `s` | Done, snooze |
| `a`, `c` | Run the agent now, continue in Claude (`claude --resume <session>`) |
| `/`, `?`, `q` | Filter, help, quit |

Any action that sends something off the machine asks for `y`/`n` first.

## Automatic jobs

| Event | Default job |
|---|---|
| Review requested from you | Full draft review |
| Review requested from your team | Off |
| New commits after your review | Re-review of only the new commits |
| New comments on your PR | Draft replies and proposed fixes (in a separate worktree, never applied) |
| New comments on PRs you're involved in | Summary, plus "needs your reply?" yes or no |
| CI failed on your PR | Summary of the failure |

```toml
# ~/.config/agent-harkness/config.toml
[auto_run]
review_requested            = "full-review"
team_review_requested       = "off"
new_commits_after_my_review = "re-review"
comments_on_my_pr           = "draft-replies"
comments_where_involved     = "summary"
ci_failed_on_my_pr          = "summary"

[limits]
wait_for_quiet_minutes = 5
max_parallel_jobs      = 2
max_cost_per_run_usd   = 3      # placeholder until real runs are measured
max_cost_per_day_usd   = 20
max_changed_lines      = 1500   # larger PRs run only on demand

[[skip]]
repo = "org/huge-monorepo"
[[skip]]
author = "dependabot[bot]"

[engine]
command     = "claude"          # or "codex"
model       = "claude-opus-5-5"
use_api_key = false             # default: the agent's own login
```

- **Engine.** Jobs run the same skills headlessly: `claude -p "/review-pr <url>"
  --output-format json --json-schema <findings schema> --max-budget-usd <cap> --allowedTools
  <read-only list>`. Jobs never get write or posting tools.
- **Auth.** Jobs use the agent's own login by default. `harkness` removes `ANTHROPIC_API_KEY`
  from the job's environment unless `use_api_key = true`. GitHub access always goes through `gh`,
  on whatever hosts it's logged into; if a host isn't, `harkness` asks you to run `gh auth login`.
- **Staleness.** Each draft is tied to the PR's head commit and latest comment. New activity marks
  it `stale` and queues a re-draft after the quiet period.
- **Untrusted input.** PR text can contain instructions aimed at the agent. Read-only tools and
  no posting rights limit what such text can do.

## Review memory

- Every finding and your decision on it is stored in SQLite at
  `~/.local/share/agent-harkness/harkness.db`. Decisions come from TUI keys and from what you kept,
  edited or deleted in the pending review on GitHub.
- Rules have layers: universal (`review-rules.md`, public), then personal rules per repo
  (`~/.config/agent-harkness/rules/<owner>/<repo>.md`, private), then the repo's own `REVIEW.md` /
  `AGENTS.md`.
- `/learn-rules` proposes new rules from repeated rejections; you approve each one. Only
  `intentional` and `taste` rejections become rules; `wrong` points to a reviewer prompt that
  needs fixing.
- Findings that match a rule are shown in a collapsed **Suppressed** section, never silently
  dropped.

## Privacy

This repo is public and holds only generic rules, skills and code. All data (findings,
decisions, personal rules, repo names) lives on the machine in `~/.local/share/agent-harkness/`
and `~/.config/agent-harkness/`. Anything a tool must write inside the repo goes under a
gitignored path.

## To check before relying on them (M3)

- Does GitHub keep a pending comment's ID when the review is submitted? That's how kept versus
  deleted is detected. Fallback: match by file, line and text.
- Does `claude -p --output-format json` report the cost and the session ID? The `$` column and the
  `c` key need them.

## Milestones

| # | Deliverable | Done when |
|---|---|---|
| M1 | Repo, global rules, `/review-pr`, `install.sh` | Claude and Codex load the rules and the skill through links |
| M2 | Read-only TUI: tabs, statuses, reorder, done, snooze, undo, open, copy | It replaces checking GitHub notifications |
| M3 | Run `/review-pr` from the TUI; findings panel; toggle, edit, reason; `S` + `y`; read back | One real PR goes through end to end from the TUI |
| M4 | Automatic jobs, quiet period, cost caps, `stale`, notifications | A new review request reaches `draft ready` untouched |
| M5 | `/respond-to-review`: replies and fixes on your PRs; `c` to continue in Claude | |
| M6 | `/learn-rules` and a stats view | |
| M7 | Background service via launchd | Drafts are ready when you sit down |
