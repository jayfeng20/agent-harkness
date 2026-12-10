//! The list the user works from: every task with its computed status, in their order.

use anyhow::Result;
use rusqlite::Connection;

use crate::config::Config;
use crate::db::{self, Finding, Item, Job, Task};
use crate::jobs;
use crate::status::{self, Facts, Role, Status, Tab};
use crate::util::{Ts, ts};

pub struct Row {
    pub task: Task,
    pub items: Vec<Item>,
    pub facts: Facts,
    pub status: Status,
    pub tab: Tab,
    pub me: String,
    /// Every agent run on this task, oldest first.
    pub jobs: Vec<Job>,
    /// The latest finished draft's findings.
    pub findings: Vec<Finding>,
    /// Indexes into `items` of activity from others you haven't seen, oldest first.
    unseen: Vec<usize>,
}

impl Row {
    pub fn new(
        task: Task,
        items: Vec<Item>,
        jobs: Vec<Job>,
        findings: Vec<Finding>,
        me: String,
        cfg: &Config,
        now: Ts,
    ) -> Row {
        let facts = Facts::new(&task, &items, &jobs, &me, cfg, now);
        let status = status::status(&facts);
        let tab = status::tab(facts.role, status);
        let unseen = items
            .iter()
            .enumerate()
            .filter(|(_, i)| matches!(i.kind.as_str(), "comment" | "review_comment" | "review"))
            .filter(|(_, i)| i.author != me && !cfg.ignores(&i.author) && i.extra_str("state") != Some("PENDING"))
            .filter(|(_, i)| i.kind != "review" || !i.body.trim().is_empty())
            .filter(|(_, i)| ts(&i.at).is_some_and(|t| facts.is_unseen(t)))
            .map(|(n, _)| n)
            // Before you've engaged with a PR you review, everything is unread; marking it all is noise.
            .filter(|_| !facts.role.reviews() || facts.engaged())
            .collect();
        Row {
            task,
            items,
            facts,
            status,
            tab,
            me,
            jobs,
            findings,
            unseen,
        }
    }

    pub fn latest_job(&self) -> Option<&Job> {
        self.jobs.last()
    }

    /// The latest job that produced a draft.
    pub fn draft_job(&self) -> Option<&Job> {
        self.jobs.iter().rev().find(|j| j.status == "done")
    }

    pub fn type_label(&self) -> &'static str {
        match (self.facts.role, self.status) {
            (_, Status::ReReview) => "re-review",
            (Role::Reviewer, _) => "review",
            (Role::Team, _) => "team",
            (Role::Author, _) => "my PR",
            (Role::Added, _) => "added",
            (Role::Involved, _) => "involved",
        }
    }

    /// Activity from others you haven't seen, oldest first.
    pub fn unseen_items(&self) -> Vec<&Item> {
        self.unseen.iter().map(|&n| &self.items[n]).collect()
    }

    pub fn is_unseen(&self, item: &Item) -> bool {
        self.unseen.iter().any(|&n| std::ptr::eq(&self.items[n], item))
    }

    /// Who this is from: the latest unseen commenter, else the PR's author.
    pub fn from(&self) -> String {
        match self.status {
            Status::NewReplies(_) | Status::NewComments(_) => {
                self.unseen_items().last().map(|i| i.author.clone()).unwrap_or_default()
            }
            _ if self.facts.role == Role::Author => String::new(),
            _ => self.task.pr.author.clone(),
        }
    }

    /// When the thing the status is about happened.
    pub fn since(&self) -> Option<Ts> {
        let f = &self.facts;
        match self.status {
            Status::New | Status::ReReview | Status::Skipped => f.request_at,
            Status::NewReplies(_) | Status::NewComments(_) => self.unseen_items().first().and_then(|i| ts(&i.at)),
            Status::Reviewed => f.my_review_at,
            Status::Done => f.done_at,
            Status::Queued | Status::Drafting => self.latest_job().and_then(|j| ts(&j.created_at)),
            Status::DraftReady | Status::Stale | Status::Failed => {
                self.latest_job().and_then(|j| j.finished_at.as_deref()).and_then(ts)
            }
            _ => ts(&self.task.pr.updated_at),
        }
    }
}

pub fn load(conn: &Connection, cfg: &Config, now: Ts) -> Result<Vec<Row>> {
    let mut items = db::items(conn)?;
    let mut jobs = db::jobs(conn)?;
    jobs::reap_orphans(conn, &jobs.values().flatten().cloned().collect::<Vec<_>>())?;
    let mut findings = db::findings(conn)?;
    let mut rows = vec![];
    for task in db::tasks(conn)? {
        let me = db::get_meta(conn, &format!("login:{}", task.pr.host))?.unwrap_or_default();
        let its = items.remove(&task.id).unwrap_or_default();
        let js = jobs.remove(&task.id).unwrap_or_default();
        let fs = js
            .iter()
            .rev()
            .find(|j| j.status == "done")
            .and_then(|j| findings.remove(&j.id))
            .unwrap_or_default();
        rows.push(Row::new(task, its, js, fs, me, cfg, now));
    }
    Ok(rows)
}

/// What agent runs that finished today (local time) cost.
pub fn spent_today(rows: &[Row], now: Ts) -> f64 {
    let today = now.with_timezone(&chrono::Local).date_naive();
    rows.iter()
        .flat_map(|r| &r.jobs)
        .filter(|j| {
            j.finished_at
                .as_deref()
                .and_then(ts)
                .is_some_and(|t| t.with_timezone(&chrono::Local).date_naive() == today)
        })
        .filter_map(|j| j.cost_usd)
        .sum()
}
