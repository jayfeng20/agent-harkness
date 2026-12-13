# prq

Your PR work in one terminal queue: review requests, and comments waiting for your answer. It
runs the `pr-review` skills in the background with Claude Code, so drafts are waiting when you
look, and nothing reaches GitHub until you confirm. It reads GitHub through `gh`, so it works with
every host you've run `gh auth login` for.

From the repo root, after `./install.sh` has linked the skills:

```bash
cargo install --path harnesses/pr-review/prq  # needs Rust; puts `prq` on your PATH
prq                                           # open the queue; ? shows the keys
prq sync                                      # fetch now and print the queue
prq add <PR url>                              # add any PR to review
prq review <PR url>                           # draft a review now, or replies to comments for you
prq send <PR url>                             # send the checked draft comments, after you answer y
prq service install                           # run the background service at login (macOS)
prq pause                                     # no automatic syncs or drafts until `prq resume`
prq status                                    # whether the service is running or paused
prq stats                                     # what the agent cost and how its findings fared
```

In the queue, `a` asks the agent for a draft and `Enter` shows it. On your own PRs the draft is
replies to your reviewers, with fixes as patches you apply yourself. Check, edit or skip each
comment, then `S` sends the checked ones as a pending review once you answer `y`. Only you can
see a pending review; submit it on GitHub.

A background service syncs and drafts new review requests and comments; the queue is its window,
and the first `prq` offers to install it with launchd. `prq pause` stops the automatic part
until `prq resume`, which drafts what arrived meanwhile; `prq stop` stops the service until `prq
start` or the next login. Elsewhere than macOS, run `prq daemon` under your own supervisor. Only
requests that arrive after prq first ran are drafted; `a` drafts older ones. The commands that
change something (`sync`, `add`, `review`, `send`) ask the service to do it; `list`, `stats` and
`decisions` only read, so they work with it stopped.

Settings go in `~/.config/prq/config.toml`; every key is optional:

```toml
hosts = ["github.com"]
poll_seconds = 60
title_max = 48              # longer titles are cut in the list
theme = "default"           # or gruvbox-dark, catppuccin-frappe; `prq --theme` overrides it
snooze_hours = 4
ignore_authors = []         # besides bots, whose activity never counts as new
notify = true               # desktop notification when a task arrives or a draft is ready

[auto_run]
review_requested = true
re_review_requested = true
team_review_requested = false
comments_on_my_pr = true    # draft replies when others comment on your PR
replies_to_me = true        # draft replies to your comments, and mentions, on others' PRs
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
