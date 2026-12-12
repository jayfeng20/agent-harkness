//! Starts drafts nobody asked for yet: the `[auto_run]` triggers, within `[limits]`. Runs in
//! `prq watch` (the background service) or, when no service is watching, in the TUI.

use std::fs::{File, TryLockError};
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use rusqlite::Connection;

use crate::config::{self, Config, Skip};
use crate::db::{self, Pr};
use crate::jobs;
use crate::queue::{self, Row};
use crate::status::{Draft, Role, Status};
use crate::sync;
use crate::util::{Ts, first_line, fmt_ts, now, ts};

/// Why a PR is never drafted automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    Rule,
    DraftPr,
    TooBig { lines: i64, max: i64 },
}

impl SkipReason {
    /// For the queue's AGENT column.
    pub fn short(&self) -> &'static str {
        match self {
            SkipReason::Rule => "skip rule",
            SkipReason::DraftPr => "draft PR",
            SkipReason::TooBig { .. } => "too big",
        }
    }
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            SkipReason::Rule => write!(f, "a [[skip]] rule matches it"),
            SkipReason::DraftPr => write!(f, "it's a draft PR"),
            SkipReason::TooBig { lines, max } => {
                write!(f, "{lines} changed lines is over max_changed_lines ({max})")
            }
        }
    }
}

/// Why a PR is never drafted automatically, if it isn't.
pub fn skip_reason(pr: &Pr, cfg: &Config) -> Option<SkipReason> {
    if cfg.skip.iter().any(|s| matches(s, pr)) {
        return Some(SkipReason::Rule);
    }
    if pr.is_draft {
        return Some(SkipReason::DraftPr);
    }
    let lines = pr.additions + pr.deletions;
    let max = cfg.limits.max_changed_lines;
    (lines > max).then_some(SkipReason::TooBig { lines, max })
}

fn matches(s: &Skip, pr: &Pr) -> bool {
    (s.repo.is_some() || s.author.is_some())
        && s.repo.as_deref().is_none_or(|r| r.eq_ignore_ascii_case(&pr.repo))
        && s.author.as_deref().is_none_or(|a| a == pr.author)
}

/// A task to draft now, and the kind of job (`Facts::job_kind`).
#[derive(Debug, PartialEq)]
pub struct Due {
    pub task_id: i64,
    pub kind: &'static str,
}

/// What to draft now, in your order, within the parallel and daily limits. `since` is when
/// prq first watched: older review requests wait for you to press `a`.
pub fn due(rows: &[Row], cfg: &Config, now: Ts, since: Ts) -> Vec<Due> {
    if queue::spent_today(rows, now) >= cfg.limits.max_cost_per_day_usd {
        return vec![];
    }
    let busy = rows.iter().flat_map(|r| &r.jobs).filter(|j| j.active()).count();
    let quiet = chrono::Duration::minutes(cfg.limits.wait_for_quiet_minutes);
    rows.iter()
        .filter(|r| wanted(r, cfg, since))
        .filter(|r| ts(&r.task.pr.updated_at).is_none_or(|u| now - u >= quiet))
        .take(cfg.limits.max_parallel_jobs.saturating_sub(busy))
        .map(|r| Due {
            task_id: r.task.id,
            kind: r.facts.job_kind(),
        })
        .collect()
}

fn wanted(r: &Row, cfg: &Config, since: Ts) -> bool {
    let f = &r.facts;
    let a = &cfg.auto_run;
    let after_start = |t: Option<Ts>| t.is_some_and(|t| t >= since);
    if r.jobs.iter().any(|j| j.active()) {
        return false;
    }
    match (r.status, r.draft, f.role) {
        // Comments waiting for your answer. Pending and snoozed are other statuses, and a
        // current draft is `Some`, so neither gets drafted again.
        (Status::ToAnswer(_), None, role) => {
            (if role == Role::Author {
                a.comments_on_my_pr
            } else {
                a.replies_to_me
            }) && after_start(f.unanswered().last().map(|c| c.at))
                && skip_reason(&r.task.pr, cfg).is_none()
        }
        (Status::New | Status::ReReview, ..) if !after_start(f.request_at) => false,
        (Status::New, None, Role::Reviewer) => a.review_requested,
        (Status::ReReview, None, Role::Reviewer) => a.re_review_requested,
        (Status::New | Status::ReReview, None, Role::Team) => a.team_review_requested,
        (Status::New | Status::ReReview, Some(Draft::Stale), Role::Reviewer | Role::Team) => a.redraft_stale,
        _ => false,
    }
}

/// Starts what's due. Returns a line per job started.
pub fn tick(conn: &Connection, cfg: &Config) -> Result<Vec<String>> {
    let now = now();
    let since = match db::get_meta(conn, "auto_since")?.as_deref().and_then(ts) {
        Some(t) => t,
        None => {
            db::set_meta(conn, "auto_since", &fmt_ts(now))?;
            now
        }
    };
    let rows = queue::load(conn, cfg, now)?;
    let mut started = vec![];
    let mut drafting = vec![];
    for d in due(&rows, cfg, now, since) {
        let Some(row) = rows.iter().find(|r| r.task.id == d.task_id) else {
            continue;
        };
        let id = jobs::enqueue(conn, &row.task, d.kind)?;
        jobs::spawn(id)?;
        started.push(format!("{} of {} (job {id})", d.kind, row.task.key()));
        drafting.push(row.task.id);
    }
    if cfg.notify {
        notify_arrivals(conn, &rows, &drafting, since)?;
    }
    Ok(started)
}

/// When what made this a task arrived: the request, or the latest comment for you.
fn arrived(r: &Row) -> Option<Ts> {
    match r.status {
        Status::New | Status::ReReview => r.facts.request_at,
        Status::ToAnswer(_) => r.facts.unanswered().last().map(|c| c.at),
        _ => None,
    }
}

/// Tells you about tasks that arrived since prq last told you, and which the agent is now
/// drafting. Like auto-run, it ignores what arrived before `since`, so the first run doesn't
/// announce every old request.
fn notify_arrivals(conn: &Connection, rows: &[Row], drafting: &[i64], since: Ts) -> Result<()> {
    let mut lines = vec![];
    for r in rows {
        let Some(t) = arrived(r).filter(|t| *t >= since) else {
            continue;
        };
        let key = format!("notified:{}", r.task.id);
        if db::get_meta(conn, &key)?
            .as_deref()
            .and_then(ts)
            .is_some_and(|n| n >= t)
        {
            continue;
        }
        db::set_meta(conn, &key, &fmt_ts(t))?;
        let what = match r.status {
            Status::ToAnswer(n) => format!("{n} comment(s) for you"),
            Status::ReReview => "Re-review requested".into(),
            _ => "Review requested".into(),
        };
        let and = if drafting.contains(&r.task.id) {
            " · drafting"
        } else {
            ""
        };
        lines.push(format!("{what}: {}{and}", r.task.key()));
    }
    // A burst (the first sync after a while) gets one notification, not a stack of them.
    match lines.len() {
        0 => {}
        1..=3 => lines.iter().for_each(|l| notify("prq", l)),
        n => notify("prq", &format!("{n} new tasks are waiting on you")),
    }
    Ok(())
}

/// Only one process starts automatic jobs; it holds this lock for as long as the file stays open.
/// Returns `None` if another process holds it.
pub fn try_lock() -> Result<Option<File>> {
    let f = lock_file()?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

fn lock_file() -> Result<File> {
    std::fs::create_dir_all(config::data_dir())?;
    Ok(File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config::data_dir().join("watch.lock"))?)
}

/// `prq watch`: sync and start due drafts every `poll_seconds`, forever. If a TUI is already
/// watching, waits for it to quit.
pub fn run_forever() -> Result<()> {
    let lock = lock_file()?;
    if lock.try_lock().is_err() {
        eprintln!("{} another prq is watching; waiting for it to quit", fmt_ts(now()));
        lock.lock()?;
    }
    let conn = db::open(&config::db_path())?;
    let mut cfg = Config::load()?;
    eprintln!(
        "{} watching {} every {}s",
        fmt_ts(now()),
        cfg.hosts.join(", "),
        cfg.poll_seconds
    );
    loop {
        // Re-read the config each round, so edits apply without a restart.
        match Config::load() {
            Ok(c) => cfg = c,
            Err(e) => eprintln!("{} config: {e:#}; keeping the previous one", fmt_ts(now())),
        }
        for host in &cfg.hosts {
            if let Err(e) = sync::sync_host(&conn, host) {
                eprintln!("{} sync {host}: {e:#}", fmt_ts(now()));
            }
        }
        match tick(&conn, &cfg) {
            Ok(started) => started
                .iter()
                .for_each(|s| eprintln!("{} started a {s}", fmt_ts(now()))),
            Err(e) => eprintln!("{} auto-run: {e:#}", fmt_ts(now())),
        }
        std::thread::sleep(Duration::from_secs(cfg.poll_seconds));
    }
}

/// Tells you a job you didn't start in the foreground has finished.
pub fn notify_job(conn: &Connection, job_id: i64) {
    let Ok(job) = db::job(conn, job_id) else { return };
    let Ok(Some(task)) = db::task(conn, job.task_id) else {
        return;
    };
    let body = match (job.status.as_str(), &job.output) {
        ("done", Some(out)) if job.kind == "reply" => format!(
            "Replies ready: {} · {} to send",
            task.key(),
            out["replies"].as_array().map(|r| r.len()).unwrap_or(0)
        ),
        ("done", Some(out)) => format!(
            "Draft ready: {} · {} · {} comments",
            task.key(),
            out["verdict"]["kind"].as_str().unwrap_or("?"),
            out["findings"].as_array().map(|f| f.len()).unwrap_or(0)
        ),
        _ => format!(
            "Draft failed: {}: {}",
            task.key(),
            first_line(job.error.as_deref().unwrap_or("?"))
        ),
    };
    notify("prq", &body);
}

/// A desktop notification. Best effort: nothing happens where none is available.
pub fn notify(title: &str, body: &str) {
    let _ = if cfg!(target_os = "macos") {
        // Passing the text as arguments avoids quoting it into the script.
        Command::new("osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 2 of argv) with title (item 1 of argv)",
            ])
            .args(["-e", "end run", title, body])
            .output()
    } else {
        Command::new("notify-send").args([title, body]).output()
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Item, Job, Task};
    use crate::util::fmt_ts;

    const ME: &str = "me";

    fn at(s: &str) -> String {
        format!("2026-03-{s}:00Z")
    }

    fn row(id: i64, role: &str, requested_at: &str, jobs: Vec<Job>, cfg: &Config) -> Row {
        let task = Task {
            id,
            role: role.into(),
            requested: true,
            first_seen: at("01T00:00"),
            pr: Pr {
                head_sha: "h1".into(),
                updated_at: at(requested_at),
                ..Pr::default()
            },
            ..Task::default()
        };
        let req = Item {
            gh_id: format!("r{id}"),
            kind: "requested".into(),
            author: "al".into(),
            at: at(requested_at),
            extra: serde_json::json!({"reviewer": ME, "team": role == "team"}),
            ..Item::default()
        };
        Row::new(
            task,
            vec![req],
            jobs,
            vec![],
            ME.into(),
            cfg,
            ts(&at("10T00:00")).unwrap(),
        )
    }

    fn run(rows: &[Row], cfg: &Config, since: &str) -> Vec<i64> {
        due(rows, cfg, ts(&at("10T00:00")).unwrap(), ts(&at(since)).unwrap())
            .into_iter()
            .map(|d| d.task_id)
            .collect()
    }

    #[test]
    fn new_requests_after_watching_started() {
        let cfg = Config::default();
        let rows = [
            row(1, "reviewer", "05T00:00", vec![], &cfg),
            row(2, "reviewer", "02T00:00", vec![], &cfg),
        ];
        assert_eq!(run(&rows, &cfg, "03T00:00"), [1], "#2 was requested before prq watched");
    }

    #[test]
    fn team_requests_only_when_turned_on() {
        let mut cfg = Config::default();
        let rows = [row(1, "team", "05T00:00", vec![], &cfg)];
        assert!(run(&rows, &cfg, "03T00:00").is_empty());
        cfg.auto_run.team_review_requested = true;
        let rows = [row(1, "team", "05T00:00", vec![], &cfg)];
        assert_eq!(run(&rows, &cfg, "03T00:00"), [1]);
    }

    #[test]
    fn waits_for_quiet_and_respects_limits() {
        let cfg = Config::default();
        // Requested 2 minutes before "now": still within the 5-minute quiet period.
        let fresh = row(1, "reviewer", "09T23:58", vec![], &cfg);
        assert!(run(&[fresh], &cfg, "03T00:00").is_empty());

        let busy = Job {
            id: 9,
            status: "running".into(),
            created_at: at("05T01:00"),
            ..Job::default()
        };
        let rows = [
            row(1, "reviewer", "05T00:00", vec![busy], &cfg),
            row(2, "reviewer", "05T00:00", vec![], &cfg),
            row(3, "reviewer", "05T00:00", vec![], &cfg),
        ];
        assert_eq!(run(&rows, &cfg, "03T00:00"), [2], "one of two parallel slots is taken");

        let spent = Job {
            id: 8,
            status: "done".into(),
            head_sha: "h1".into(),
            created_at: at("04T00:00"),
            finished_at: Some(fmt_ts(ts(&at("10T00:00")).unwrap())),
            cost_usd: Some(25.0),
            ..Job::default()
        };
        let rows = [
            row(1, "reviewer", "05T00:00", vec![], &cfg),
            row(2, "added", "01T00:00", vec![spent], &cfg),
        ];
        assert!(
            run(&rows, &cfg, "03T00:00").is_empty(),
            "today's spend is over the daily cap"
        );
    }

    #[test]
    fn replies_follow_new_comments_on_my_pr() {
        let cfg = Config::default();
        let mine = |jobs: Vec<Job>, comments: &[&str]| {
            let task = Task {
                id: 1,
                role: "author".into(),
                first_seen: at("01T00:00"),
                pr: Pr {
                    head_sha: "h1".into(),
                    author: ME.into(),
                    updated_at: at("05T00:00"),
                    ..Pr::default()
                },
                ..Task::default()
            };
            let items = comments
                .iter()
                .map(|c| Item {
                    gh_id: c.to_string(),
                    kind: "comment".into(),
                    author: "bob".into(),
                    at: at(c),
                    body: "why?".into(),
                    ..Item::default()
                })
                .collect();
            Row::new(task, items, jobs, vec![], ME.into(), &cfg, ts(&at("10T00:00")).unwrap())
        };
        let due_now = |r: Row| due(&[r], &cfg, ts(&at("10T00:00")).unwrap(), ts(&at("03T00:00")).unwrap());
        assert!(
            due_now(mine(vec![], &["02T00:00"])).is_empty(),
            "before watching started"
        );
        assert_eq!(
            due_now(mine(vec![], &["02T00:00", "04T00:00"])),
            [Due {
                task_id: 1,
                kind: "reply"
            }]
        );
        let replied = Job {
            id: 1,
            kind: "reply".into(),
            status: "done".into(),
            head_sha: "h1".into(),
            created_at: at("04T01:00"),
            ..Job::default()
        };
        let r = mine(vec![replied.clone()], &["04T00:00"]);
        assert_eq!(r.draft, Some(Draft::Ready));
        assert!(due_now(r).is_empty());
        let r = mine(vec![replied], &["04T00:00", "04T02:00"]);
        assert_eq!(
            (r.status, r.draft),
            (Status::ToAnswer(2), None),
            "a newer comment supersedes the replies"
        );
        assert_eq!(due_now(r).len(), 1);

        let unseen = mine(vec![], &["04T00:00"]);
        let mut task = unseen.task.clone();
        task.seen_at = Some(at("04T00:01"));
        let glanced = Row::new(
            task,
            unseen.items.clone(),
            vec![],
            vec![],
            ME.into(),
            &cfg,
            ts(&at("10T00:00")).unwrap(),
        );
        assert_eq!(glanced.status, Status::ToAnswer(1));
        assert_eq!(due_now(glanced).len(), 1, "looking at a comment doesn't answer it");
        let quiet = mine(vec![], &[]);
        assert_eq!(
            quiet.facts.job_kind(),
            "review",
            "a on your PR with nothing to answer self-reviews"
        );
        assert!(due_now(quiet).is_empty());
    }

    #[test]
    fn replies_to_me_on_others_prs() {
        let item = |author: &str, when: &str| Item {
            gh_id: format!("c-{when}"),
            kind: "review_comment".into(),
            author: author.into(),
            at: at(when),
            body: "fixed".into(),
            extra: serde_json::json!({"thread": "T1"}),
            ..Item::default()
        };
        let reviewed = |cfg: &Config| {
            let task = Task {
                id: 1,
                role: "reviewer".into(),
                first_seen: at("01T00:00"),
                pr: Pr {
                    head_sha: "h1".into(),
                    author: "al".into(),
                    updated_at: at("05T00:00"),
                    ..Pr::default()
                },
                ..Task::default()
            };
            let items = vec![item(ME, "04T00:00"), item("al", "05T00:00")];
            Row::new(
                task,
                items,
                vec![],
                vec![],
                ME.into(),
                cfg,
                ts(&at("10T00:00")).unwrap(),
            )
        };
        let due_now = |cfg: &Config| {
            due(
                &[reviewed(cfg)],
                cfg,
                ts(&at("10T00:00")).unwrap(),
                ts(&at("03T00:00")).unwrap(),
            )
        };
        assert_eq!(
            due_now(&Config::default()),
            [Due {
                task_id: 1,
                kind: "reply"
            }]
        );
        let mut off = Config::default();
        off.auto_run.replies_to_me = false;
        assert!(due_now(&off).is_empty());
    }

    #[test]
    fn stale_drafts_are_redrafted_once() {
        let cfg = Config::default();
        let old = Job {
            id: 1,
            status: "done".into(),
            head_sha: "h0".into(),
            created_at: at("05T01:00"),
            ..Job::default()
        };
        assert_eq!(
            run(
                &[row(1, "reviewer", "05T00:00", vec![old.clone()], &cfg)],
                &cfg,
                "03T00:00"
            ),
            [1]
        );
        let redone = Job {
            id: 2,
            head_sha: "h1".into(),
            ..old.clone()
        };
        assert!(
            run(
                &[row(1, "reviewer", "05T00:00", vec![old, redone], &cfg)],
                &cfg,
                "03T00:00"
            )
            .is_empty()
        );
    }

    #[test]
    fn skip_rules() {
        let cfg = Config {
            skip: vec![
                Skip {
                    repo: Some("o/huge".into()),
                    author: None,
                },
                Skip {
                    repo: None,
                    author: Some("bot".into()),
                },
            ],
            ..Config::default()
        };
        let pr = |repo: &str, author: &str| Pr {
            repo: repo.into(),
            author: author.into(),
            ..Pr::default()
        };
        assert!(skip_reason(&pr("O/Huge", "al"), &cfg).is_some());
        assert!(skip_reason(&pr("o/r", "bot"), &cfg).is_some());
        assert!(skip_reason(&pr("o/r", "al"), &cfg).is_none());
        assert!(
            skip_reason(
                &Pr {
                    additions: 1000,
                    deletions: 600,
                    ..pr("o/r", "al")
                },
                &cfg
            )
            .is_some()
        );
        assert!(
            skip_reason(
                &Pr {
                    is_draft: true,
                    ..pr("o/r", "al")
                },
                &cfg
            )
            .is_some()
        );
    }
}
