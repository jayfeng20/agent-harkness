//! The list the user works from: every task with its computed status, in their order.

use anyhow::Result;
use rusqlite::Connection;

use crate::config::Config;
use crate::db::{self, Data, Finding, Item, Job, Task};
use crate::jobs;
use crate::status::{self, Draft, Facts, Role, Status, Tab};
use crate::util::{Ts, ts};

pub struct Row {
    pub task: Task,
    pub items: Vec<Item>,
    pub facts: Facts,
    pub status: Status,
    pub draft: Option<Draft>,
    /// `None` when nothing here is for you; such PRs aren't listed.
    pub tab: Option<Tab>,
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
        let draft = status::draft(&facts, status);
        let tab = status::tab(&facts, status, draft);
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
            draft,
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
        match self.facts.role {
            Role::Reviewer => "review",
            Role::Team => "team",
            Role::Author => "my PR",
            Role::Added => "added",
            Role::Involved => "involved",
        }
    }

    /// Unseen comments and replies, as `2c 1r`. A reply is a later comment in a review thread;
    /// everything else (conversation comments, review summaries, a thread's first comment) is a
    /// comment.
    pub fn new_label(&self) -> String {
        let (replies, comments): (Vec<&Item>, Vec<&Item>) = self
            .unseen_items()
            .into_iter()
            .partition(|i| i.kind == "review_comment" && !i.extra["reply_to"].is_null());
        let part = |n: usize, s: &str| (n > 0).then(|| format!("{n}{s}"));
        [part(comments.len(), "c"), part(replies.len(), "r")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn draft_label(&self) -> String {
        let kind = self.facts.current_job().map(|j| j.kind.as_str()).unwrap_or("review");
        self.draft
            .map(|d| d.label(kind, self.facts.auto_skip.as_ref()))
            .unwrap_or_default()
    }

    /// Activity from others you haven't seen, oldest first.
    pub fn unseen_items(&self) -> Vec<&Item> {
        self.unseen.iter().map(|&n| &self.items[n]).collect()
    }

    pub fn is_unseen(&self, item: &Item) -> bool {
        self.unseen.iter().any(|&n| std::ptr::eq(&self.items[n], item))
    }

    /// Who this is from: the latest comment for you, else the PR's author.
    pub fn from(&self) -> String {
        match self.status {
            Status::ToAnswer(_) => self
                .facts
                .unanswered()
                .last()
                .map(|c| c.author.clone())
                .unwrap_or_default(),
            _ if self.facts.role == Role::Author => String::new(),
            _ => self.task.pr.author.clone(),
        }
    }

    /// When the thing the status is about happened.
    pub fn since(&self) -> Option<Ts> {
        let f = &self.facts;
        match self.status {
            Status::New | Status::ReReview | Status::Withdrawn => f.request_at,
            Status::ToAnswer(_) => f.unanswered().next().map(|c| c.at),
            Status::Pending => f.my_pending,
            Status::Done if self.draft.is_some() => self.latest_job().and_then(|j| ts(&j.created_at)),
            Status::Done => f
                .done_at
                .or(f.my_review_at)
                .or(f.my_last_activity)
                .or(ts(&self.task.pr.updated_at)),
            Status::Snoozed => ts(&self.task.pr.updated_at),
        }
    }
}

/// Reads the queue from the database, ending jobs whose runner died on the way.
pub fn load(conn: &Connection, cfg: &Config, now: Ts) -> Result<Vec<Row>> {
    let data = db::data(conn)?;
    jobs::reap_orphans(conn, &data.jobs.values().flatten().cloned().collect::<Vec<_>>())?;
    Ok(rows(data, cfg, now))
}

/// The queue, from what the service sent or `load` read.
pub fn rows(mut data: Data, cfg: &Config, now: Ts) -> Vec<Row> {
    let mut rows = vec![];
    for task in data.tasks {
        let me = data
            .meta
            .get(&format!("login:{}", task.pr.host))
            .cloned()
            .unwrap_or_default();
        let its = data.items.remove(&task.id).unwrap_or_default();
        let js = data.jobs.remove(&task.id).unwrap_or_default();
        let fs = js
            .iter()
            .rev()
            .find(|j| j.status == "done")
            .and_then(|j| data.findings.remove(&j.id))
            .unwrap_or_default();
        rows.push(Row::new(task, its, js, fs, me, cfg, now));
    }
    rows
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
