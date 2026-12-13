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
| `global-rules/AGENTS.md` | Rules for every project (public) | done |
| `harnesses/pr-review/` skills | `/review-pr`, `/respond-to-review`, `/learn-rules` | done |
| `harnesses/pr-review/prq/` | One Rust binary: TUI, background service, CLI | done (M2–M7) |

Skills do judgment (reviewing, drafting replies, proposing rules). `prq` does everything
that needs no judgment and costs no tokens: building the queue, storing findings and decisions,
sending to GitHub, merging rules.

## A day with it

1. Keep `prq` open in a terminal tab. The **Waiting on you** tab lists everything that needs
   you: review requests, re-reviews, and comments addressed to you, in your order.
2. When one arrives, you get a notification, and the service runs the matching job in the
   background. The agent column moves `review queued` → `drafting review` → `review ready`.
3. Open an item: the PR explanation and numbered draft comments are already there. Toggle,
   edit or reject each comment with keys.
4. Press `S`, then answer `y` to "Send 3 comments to api#412 as a pending review? (y/n)". Review
   them on GitHub and click Submit yourself. Approving and requesting changes stay on GitHub.
5. `prq` reads back what you kept, edited or deleted, and records it.

## TUI

**One task per PR** (host + repo + number). Syncing again never duplicates it; everything that
happens on the PR (review requests, reviews, comments, replies, commits) becomes an item on that
task. A PR is listed only while something there is, or was, for you: a review request, comments
addressed to you, or a draft you asked for. Your own PR with nothing to answer isn't a task.

Tabs: **Waiting on you** and **Done**. Columns: #, Type, PR, Title, From, Waiting, Status, New,
Agent, State. Titles are cut at `title_max` (48) characters; expand the row or press `w` to see
them whole. A header shows the account, the last sync, any sync error, and whether the service
is paused. While something is in progress (a sync, drafts, or a send or `:add` you started), a
spinner in the bottom-right corner says what. `theme` in the config, or `prq --theme`, picks the colours: `default`, `gruvbox-dark` or
`catppuccin-frappe`.

- `space` expands a task in place: the whole title, why it has its status, and its latest items,
  with ● on anything new since you last looked.
- `Enter` opens it full screen, k9s style: **overview**, **draft** (the agent's verdict and
  numbered comments, each checked to send or skipped), **explanation** (what the PR does and why),
  **activity** (every comment in full), **history** (requests, reviews, commits, agent runs) and
  **log** (every agent run and what it did, step by step). Leaving marks it all seen.

For a PR you review, a review request opens a cycle and your submitted review closes it; new
commits alone change nothing, and only a new review request reopens the cycle (`re-review`).
Comments are addressed to you when they're on your PR, replies in a review thread you've written
in, or mention you. Bots never count.

Each column has one source, so nothing hides anything else:

| Column | Source | Values |
|---|---|---|
| Status | Your part; decides the tab | `new`, `re-review` (blue): review requested. `to answer (n)` (magenta): n comments for you since you last answered; looking doesn't clear it, replying or `x` does. `pending` (cyan): your pending review is on GitHub; submit it there. `snoozed`, `withdrawn` (the request was withdrawn before you reviewed), `done` (dim) |
| New | Others, since you last looked | `2c 1r`: comments, and replies (later comments in a review thread) |
| Agent | prq's draft, named by what it's for | `review queued`, `drafting replies` (yellow), `re-review ready` (green), `review stale` (orange: new commits since), `review failed` (red), `skipped: too big` (gray: auto-run left it to you; `a` drafts it anyway) |
| State | The PR on GitHub, for information | `ci failed`, `changes requested` (red), `approved` (green), `ci running`, `draft`, `merged`, `closed` |

A task is **done** when you've submitted your review or answered, marked it done with `x`
(which also drops its draft), or the PR closed. It comes back when something newer needs you.

| Key | Action |
|---|---|
| `j`/`k`, `↓`/`↑` | Move the cursor |
| `J`/`K`, `⌥↓`/`⌥↑` | Move a task down or up |
| `dd`, then `p`/`P` | Cut a task, paste below or above |
| `gg`/`G`, `u` | Top or bottom, undo |
| `Tab`, `Shift-Tab` | Switch tabs |
| `space`, `l`/`h` | Expand or collapse a task's items |
| `Enter` | Open details; `1`-`6` or `Tab` switch sections, `Esc` goes back |
| `w` | Show whole titles |
| `o`, `yy` | Open in browser, copy link |
| `x`, `s` | Done, snooze |
| `R`, `/`, `?`, `q` | Sync now, filter, help, quit |
| `:add <url>`, `:sync`, `:pause`, `:resume` | Add any PR to review, sync, pause or resume the service |
| `j`/`k`, `space`, `e`, `r` (in a draft) | Select a comment, check or uncheck it for sending, edit it in `$EDITOR`, skip it with a reason: **w**rong, **i**ntentional, **n**ot now, **t**aste |
| `S` | Send checked comments as a pending review, only after a `y` to the confirmation prompt |
| `a`, `c` | Run the agent now, continue its session in Claude Code (`claude --resume <session>`) |

Any action that sends something off the machine asks for `y`/`n` first.

## The service

A background service (`prq daemon`) does all the work: it syncs every `poll_seconds`, starts
automatic drafts, and makes every change, including the ones you ask for. The TUI is its window:
it never opens the database, and asks the service over a Unix socket both for what to show and to
do what you pressed. It keeps one more connection open, on which the service says when anything
changed, so it fetches the queue only then, and once a minute for statuses that change with the
time. The commands that change something (`prq sync`, `add`, `review`, `send`) are
clients too. Only the commands that read (`prq list`, `stats`, `decisions`) open the database,
read-only, so they work with the service stopped; and each agent run writes its own draft, so it
finishes even if the service restarts. Only launchd starts the service (at login, and after a
crash), so there's never a second one; the first `prq` offers to install it.

- `prq pause` (or `:pause`) stops automatic syncs and drafts, and stays paused across restarts.
  What you ask for still runs: `a`, `S`, `R`. `prq resume` syncs at once and drafts what arrived
  while paused, within the limits.
- `prq stop` stops the service until `prq start` or the next login. Running drafts finish.
- `prq status` says whether it's running, paused, or failing.

Sync, sending and your choices each write their own columns, and starting a draft checks for a
running one in the same transaction, so nothing you do is undone by a sync running at the same
time.

## Automatic jobs

The service starts drafts nobody asked for yet, after each sync.

| Event | Default job |
|---|---|
| Review requested from you | Draft review |
| Your review requested again, after you reviewed | Re-review, focused on what changed since |
| Review requested from your team | Off |
| New commits after a draft you haven't sent (`stale`) | Draft again |
| New comments from others on your PR | Draft replies, with fixes as patches prq never applies |
| Replies to you on others' PRs, mentions | Draft replies, checking any "fixed" against the code |

New commits after you've *reviewed* start nothing; only a new review request does. Auto-run counts
only requests that arrive after prq first watched, so the first start doesn't draft every old
request at once; `a` drafts those. A PR is drafted once it has been quiet for
`wait_for_quiet_minutes`, at most `max_parallel_jobs` at a time, and not after the day's finished
runs have cost `max_cost_per_day_usd`. PRs that match a `[[skip]]` rule, drafts and PRs over
`max_changed_lines` show as `skipped` in the agent column, with the reason; `a` still drafts
them. With `notify = true`, a desktop notification tells you when a task arrives (one summary
for more than three at once) and when its draft is ready.

```toml
# ~/.config/prq/config.toml
notify = true

[auto_run]
review_requested      = true
re_review_requested   = true
team_review_requested = false
comments_on_my_pr     = true
replies_to_me         = true
redraft_stale         = true

[limits]
wait_for_quiet_minutes = 5
max_parallel_jobs      = 2
max_cost_per_run_usd   = 10
max_cost_per_day_usd   = 20
max_changed_lines      = 1500   # larger PRs run only on demand

[[skip]]
repo = "org/huge-monorepo"
[[skip]]
author = "dependabot[bot]"

[engine]
command         = "claude"      # Claude Code; a Codex engine may come later
model           = "claude-opus-5-5"
use_api_key     = false         # default: the agent's own login
timeout_minutes = 30

[clones]                        # optional: review in clones you already have
"org/api" = "~/code/api"
```

- **Engine.** Jobs run the same skills headlessly, in a clone of the PR's repo (one you name in
  `[clones]`, else a full clone `prq` keeps under its data folder). Before the agent starts,
  `prq` fetches the PR, pins its current head and checks that commit out into the job folder.
  Then it runs `claude -p "/review-pr <url> (notes)" --output-format stream-json --json-schema
  <findings schema> --max-budget-usd <cap> --allowedTools <list>`. The notes give the clone, the
  base and pinned head, the checkout, a file with the PR's comments, your personal rules for the
  repo, and for a re-review the commit you last reviewed. Once the answer is written, the run gets
  5 seconds to exit before it and anything it started are stopped: `claude -p` otherwise waits for
  background commands and then starts another, paid turn.
- **Sending.** `S` creates a *pending* review on the commit the agent read. Comments on lines
  outside the diff, which GitHub rejects inline, go in the review body. Sync later reads the
  submitted review back and records each comment as kept, edited or deleted. If you discard the
  pending review instead, its comments become sendable again.
- **Replies.** When comments wait for your answer (on your PR, or replies to you and mentions
  on others'), `a` runs `/respond-to-review`. On your own PR with nothing to answer there's
  nothing to draft: prq doesn't review your own work. prq marks the comments it counts as waiting
  (`to_answer` in the comments file), and for each the agent decides fix, reply, no reply or ask
  you. On someone else's PR it checks any "fixed" against the code. A `no reply` stays in the
  task, with why, so you confirm it with `x`. A fix comes as a patch against the head; prq checks it with
  `git apply --check` and saves it in the job folder for you to apply, but never touches your
  branch. `S` sends the checked replies as one pending review: replies to line comments join
  their threads (through GraphQL, since the REST API can't add a thread reply to a pending
  review), and replies to top-level comments go in the review body under a quote. A newer
  comment from someone else supersedes the draft. Auto-run counts a comment as waiting until you
  comment or review, not merely look.
- **Earlier drafts.** Every run gets the PR's earlier drafts and what you did with each finding
  (sent, skipped and why, unchecked, and what happened on GitHub), so a re-review doesn't raise
  again what you rejected, and checks whether what you sent was addressed.
- **Auth.** Jobs use the agent's own login by default. `prq` removes `ANTHROPIC_API_KEY`
  from the job's environment unless `use_api_key = true`. GitHub access always goes through `gh`,
  on whatever hosts it's logged into; if a host isn't, `prq` asks you to run `gh auth login`.
- **Staleness.** Each draft is tied to the PR's head commit. New commits mark it `stale`, and
  auto-run drafts it again after the quiet period.
- **Untrusted input.** PR text can contain instructions aimed at the agent. Jobs get tools that
  read and nothing that posts. That's a guard, not a sandbox: an allowed command with the wrong
  options can still run programs. So the list leaves out `git grep` (`-O<cmd>` runs a command, in
  more spellings than a deny rule can catch), `git fetch` (`--upload-pack`), `git remote` (`add`)
  and `gh api` (`-f` makes it a POST), and denies `--output`, which makes `git diff`, `log` and
  `show` write files. The agent searches the checkout with Read, Grep and Glob instead, and those
  read only the clone, the job folder, the skill's own files and your review rules (each passed
  with `--add-dir`), not your other files, such as a shell profile with keys in it. The skills'
  own `allowed-tools`, used when you run them yourself, pre-approve the same safe list, and the
  README suggests the `--output` deny rule for your settings. Running jobs in Claude Code's sandbox
  would be the stronger fix.

## Review memory

- Every finding and your decision on it is stored in SQLite at
  `~/.local/share/prq/prq.db`. Decisions come from TUI keys and from what you kept,
  edited or deleted in the pending review on GitHub.
- Rules have layers: universal (`review-rules.md`, public), then personal rules per repo
  (`~/.config/prq/rules/<owner>/<repo>.md`, private), then the repo's own `REVIEW.md` /
  `AGENTS.md`.
- `/learn-rules` reads `prq decisions` and proposes new rules from repeated rejections;
  you approve each one. Only `intentional` and `taste` skips (and comments you deleted on GitHub)
  become rules, and repeated edits become rules for how comments are written; `wrong` points to a
  reviewer prompt that needs fixing.
- Findings a personal rule drops are listed under **Filtered out** with the rule, never silently
  dropped.
- `prq stats` (or `:stats` in the TUI) shows what the agent cost and how its findings fared:
  sent, then kept, edited or deleted; skipped, by reason; by severity and by repo.

## Privacy

This repo is public and holds only generic rules, skills and code. All data (findings,
decisions, personal rules, repo names) lives on the machine in `~/.local/share/prq/`
and `~/.config/prq/`. Anything a tool must write inside the repo goes under a
gitignored path.

## Measured

- A review costs about $0.85 and 2 minutes for a 40-line PR, and $2.20 and 7.5 minutes for a
  2,000-line one, on Opus with the agent's own login. Cost follows how much there is to check,
  not size alone: a 600-line change across 14 files of logic cost $8.64. `max_cost_per_run_usd`
  defaults to 10 so a big review isn't cut off; a run that hits the cap is paid for and returns
  nothing.
- Replies cost about $0.87 and 3 minutes for two points with patches.
- `claude -p` reports the cost and the session ID in its result, which the header's daily total
  and the `c` key use.

## Still to check

- Does GitHub keep a pending comment's ID when the review is submitted? That's how kept versus
  edited versus deleted is detected; the fallback matches by file and text.
- Does a pending review's body survive "Finish your review" on GitHub? Comments outside the diff
  go there.

## Milestones

| # | Deliverable | Done when |
|---|---|---|
| M1 | Repo, global rules, `/review-pr`, `install.sh` | Claude and Codex load the rules and the skill through links |
| M2 | Read-only TUI: tabs, statuses, reorder, done, snooze, undo, open, copy | It replaces checking GitHub notifications |
| M3 | Run `/review-pr` from the TUI; findings panel; toggle, edit, reason; `S` + `y`; read back | One real PR goes through end to end from the TUI |
| M4 | Automatic jobs, quiet period, cost caps, `stale`, notifications | A new review request reaches `draft ready` untouched |
| M5 | `/respond-to-review`: replies and fixes on your PRs; `c` to continue in Claude | Comments on your PR get drafted replies you send as a pending review |
| M6 | `/learn-rules` and a stats view | Your rejections turn into rules you approve, and the next review applies them |
| M7 | Background service via launchd | Drafts are ready when you sit down |
