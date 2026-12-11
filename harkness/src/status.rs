//! Turns what GitHub says about a PR, plus local state, into one status per task.
//!
//! The rules, for a PR you review:
//! - A review request opens a cycle; your submitted review closes it.
//! - Once reviewed, new comments or replies from others show `new replies`.
//!   New commits alone change nothing; only a new review request reopens the cycle (`re-review`).
//! - A pending review of yours on GitHub shows `sent` until you submit it there.

use crate::config::Config;
use crate::db::{Item, Job, Task};
use crate::util::{Ts, ago_phrase, ts};
use crate::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Review requested from you directly, or you reviewed it before.
    Reviewer,
    /// Review requested from a team you're on.
    Team,
    Author,
    /// You commented or were mentioned.
    Involved,
    /// You added it by hand (`harkness add`).
    Added,
}

impl Role {
    pub fn parse(s: &str) -> Role {
        match s {
            "reviewer" => Role::Reviewer,
            "team" => Role::Team,
            "author" => Role::Author,
            "added" => Role::Added,
            _ => Role::Involved,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Reviewer => "reviewer",
            Role::Team => "team",
            Role::Author => "author",
            Role::Involved => "involved",
            Role::Added => "added",
        }
    }

    /// Roles where you owe a review.
    pub fn reviews(self) -> bool {
        matches!(self, Role::Reviewer | Role::Team | Role::Added)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    New,
    ReReview,
    Queued,
    Drafting,
    DraftReady,
    /// The draft was made for an older head; the author pushed since.
    Stale,
    Failed,
    /// Your review is wanted, but auto-run left it to you (a skip rule, a draft PR, too big).
    Skipped,
    Sent,
    Reviewed,
    NewReplies(usize),
    NewComments(usize),
    CiFailed,
    ChangesRequested,
    Approved,
    Waiting,
    Fyi,
    Snoozed,
    Merged,
    Closed,
    Done,
}

impl Status {
    pub fn label(self) -> String {
        match self {
            Status::New => "new".into(),
            Status::ReReview => "re-review".into(),
            Status::Queued => "queued".into(),
            Status::Drafting => "drafting".into(),
            Status::DraftReady => "draft ready".into(),
            Status::Stale => "stale".into(),
            Status::Failed => "failed".into(),
            Status::Skipped => "skipped".into(),
            Status::Sent => "sent".into(),
            Status::Reviewed => "reviewed".into(),
            Status::NewReplies(n) => format!("new replies ({n})"),
            Status::NewComments(n) => format!("new comments ({n})"),
            Status::CiFailed => "ci failed".into(),
            Status::ChangesRequested => "changes requested".into(),
            Status::Approved => "approved".into(),
            Status::Waiting => "waiting".into(),
            Status::Fyi => "fyi".into(),
            Status::Snoozed => "snoozed".into(),
            Status::Merged => "merged".into(),
            Status::Closed => "closed".into(),
            Status::Done => "done".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    NeedsYou,
    Waiting,
    Fyi,
    Done,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::NeedsYou, Tab::Waiting, Tab::Fyi, Tab::Done];

    pub fn title(self) -> &'static str {
        match self {
            Tab::NeedsYou => "Needs you",
            Tab::Waiting => "Waiting on others",
            Tab::Fyi => "FYI",
            Tab::Done => "Done",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Facts {
    pub role: Role,
    pub state: String,
    /// GitHub currently lists you (or your team) as a requested reviewer.
    pub requested: bool,
    /// Start of the current review cycle: the latest request for your review (or when you added it).
    pub request_at: Option<Ts>,
    /// Your latest submitted review.
    pub my_review_at: Option<Ts>,
    pub my_pending: bool,
    /// Times of comments, replies and reviews with text by others, bots excluded.
    pub others: Vec<Ts>,
    pub my_last_activity: Option<Ts>,
    pub ci_failed: bool,
    pub review_decision: Option<String>,
    pub seen_at: Option<Ts>,
    pub done_at: Option<Ts>,
    pub snooze_until: Option<Ts>,
    pub head_sha: String,
    /// The latest review job on this task.
    pub job: Option<JobFacts>,
    /// Why auto-run won't draft this review request, when it would otherwise.
    pub auto_skip: Option<String>,
    pub now: Ts,
}

#[derive(Debug, Clone)]
pub struct JobFacts {
    /// queued | running | done | failed
    pub status: String,
    pub head_sha: String,
    pub created_at: Option<Ts>,
}

impl Facts {
    pub fn new(task: &Task, items: &[Item], jobs: &[Job], me: &str, cfg: &Config, now: Ts) -> Facts {
        let role = Role::parse(&task.role);
        let at = |i: &Item| ts(&i.at);
        let pending = |i: &Item| i.extra_str("state") == Some("PENDING");
        let mine = |i: &Item| i.author == me;

        let requests = items.iter().filter(|i| i.kind == "requested");
        let request_event = match role {
            Role::Reviewer | Role::Added => requests
                .filter(|i| i.extra_str("reviewer") == Some(me))
                .filter_map(at)
                .max(),
            Role::Team => requests.filter(|i| i.extra["team"] == true).filter_map(at).max(),
            _ => None,
        };
        // A request older than the timeline window has no event; fall back to the PR's creation.
        let request_at = match role {
            Role::Added => request_event.max(ts(&task.first_seen)),
            Role::Reviewer | Role::Team if task.requested => request_event.or(ts(&task.pr.created_at)),
            _ => request_event,
        };

        let reviews = || items.iter().filter(|i| i.kind == "review");
        let talk = |i: &&Item| {
            matches!(i.kind.as_str(), "comment" | "review_comment")
                || (i.kind == "review" && !pending(i) && !i.body.trim().is_empty())
        };
        let my_review_at = reviews().filter(|i| mine(i) && !pending(i)).filter_map(at).max();
        let auto = &cfg.auto_run;
        let triggered = match role {
            Role::Reviewer if my_review_at.is_some() => auto.re_review_requested,
            Role::Reviewer => auto.review_requested,
            Role::Team => auto.team_review_requested,
            _ => false,
        };
        Facts {
            role,
            state: task.pr.state.clone(),
            requested: task.requested,
            request_at,
            my_review_at,
            my_pending: reviews().any(|i| mine(i) && pending(i)),
            others: items
                .iter()
                .filter(talk)
                .filter(|i| !mine(i) && !cfg.ignores(&i.author) && !pending(i))
                .filter_map(at)
                .collect(),
            my_last_activity: items
                .iter()
                .filter(talk)
                .filter(|i| mine(i) && !pending(i))
                .filter_map(at)
                .max(),
            ci_failed: matches!(task.pr.ci.as_deref(), Some("FAILURE" | "ERROR")),
            review_decision: task.pr.review_decision.clone(),
            seen_at: task.seen_at.as_deref().and_then(ts),
            done_at: task.done_at.as_deref().and_then(ts),
            snooze_until: task.snooze_until.as_deref().and_then(ts),
            head_sha: task.pr.head_sha.clone(),
            job: jobs.iter().max_by_key(|j| j.id).map(|j| JobFacts {
                status: j.status.clone(),
                head_sha: j.head_sha.clone(),
                created_at: ts(&j.created_at),
            }),
            auto_skip: triggered.then(|| watch::skip_reason(&task.pr, cfg)).flatten(),
            now,
        }
    }

    /// What the agent drafts here: replies on your own PR when someone's waiting for an answer,
    /// else a review (of your own PR too, if you ask for one).
    pub fn job_kind(&self) -> &'static str {
        match self.role {
            Role::Author if self.unanswered().is_some() => "reply",
            _ if self.my_review_at.is_some() => "re-review",
            _ => "review",
        }
    }

    /// The latest job, unless a newer request or your own submitted review has superseded it. On
    /// your PR, a newer comment from someone else does too: the replies don't answer it.
    pub fn current_job(&self) -> Option<&JobFacts> {
        let mut since = self.request_at.max(self.my_review_at);
        if self.role == Role::Author {
            since = since.max(self.others.iter().max().copied());
        }
        self.job
            .as_ref()
            .filter(|j| since.is_none_or(|s| j.created_at.is_some_and(|c| c >= s)))
    }

    fn others_after(&self, t: Option<Ts>) -> usize {
        self.others.iter().filter(|x| t.is_none_or(|t| **x > t)).count()
    }

    /// The review cycle is open: requested (again) and not reviewed since.
    pub fn cycle_open(&self) -> bool {
        let requested_since_review = match (self.request_at, self.my_review_at) {
            (Some(req), Some(rev)) => req > rev,
            (Some(_), None) => true,
            (None, _) => false,
        };
        match self.role {
            // Submitting a review removes you from GitHub's requested list and a re-request adds
            // you back, so for direct requests that list is the truth.
            Role::Reviewer => self.requested,
            // A team request can outlive one member's review, so compare times.
            Role::Team => self.requested && requested_since_review,
            Role::Added => requested_since_review,
            _ => false,
        }
    }

    /// Activity is "new" after you last spoke, reviewed, or looked.
    fn unseen_since(&self) -> Option<Ts> {
        let spoke = match self.role {
            r if r.reviews() => self.my_review_at.max(self.my_last_activity),
            _ => self.my_last_activity,
        };
        spoke.max(self.seen_at)
    }

    /// The latest comment from someone else since you last commented or reviewed. Unlike
    /// `unseen`, looking at the PR doesn't answer it.
    pub fn unanswered(&self) -> Option<Ts> {
        let latest = self.others.iter().max().copied()?;
        (self.my_last_activity.max(self.my_review_at) < Some(latest)).then_some(latest)
    }

    /// You've reviewed, commented or looked at least once.
    pub fn engaged(&self) -> bool {
        self.unseen_since().is_some()
    }

    pub fn unseen(&self) -> usize {
        self.others_after(self.unseen_since())
    }

    pub fn is_unseen(&self, t: Ts) -> bool {
        self.unseen_since().is_none_or(|s| t > s)
    }
}

pub fn status(f: &Facts) -> Status {
    match f.state.as_str() {
        "MERGED" => return Status::Merged,
        "CLOSED" => return Status::Closed,
        _ => {}
    }
    if let Some(done) = f.done_at {
        let reopened = f.others_after(Some(done)) > 0 || f.request_at.is_some_and(|r| r > done);
        if !reopened {
            return Status::Done;
        }
    }
    if f.snooze_until.is_some_and(|s| s > f.now) {
        return Status::Snoozed;
    }
    // What you started (a pending review, an agent run) comes before what others did, whatever
    // your role: you can ask for a draft of any PR, your own included.
    if f.my_pending {
        return Status::Sent;
    }
    if let Some(j) = f.current_job() {
        return match j.status.as_str() {
            "queued" => Status::Queued,
            "running" => Status::Drafting,
            "failed" => Status::Failed,
            _ if j.head_sha != f.head_sha => Status::Stale,
            _ => Status::DraftReady,
        };
    }
    let unseen = f.unseen();
    match f.role {
        r if r.reviews() => {
            if f.cycle_open() {
                if f.auto_skip.is_some() {
                    Status::Skipped
                } else if f.my_review_at.is_some() {
                    Status::ReReview
                } else {
                    Status::New
                }
            } else if f.my_review_at.is_none() {
                // Reviewer role with no open request and no review: the request was withdrawn.
                Status::Fyi
            } else if unseen > 0 {
                Status::NewReplies(unseen)
            } else {
                Status::Reviewed
            }
        }
        Role::Author => {
            if unseen > 0 {
                Status::NewComments(unseen)
            } else if f.ci_failed {
                Status::CiFailed
            } else {
                match f.review_decision.as_deref() {
                    Some("CHANGES_REQUESTED") => Status::ChangesRequested,
                    Some("APPROVED") => Status::Approved,
                    _ => Status::Waiting,
                }
            }
        }
        _ => {
            if unseen > 0 {
                Status::NewReplies(unseen)
            } else {
                Status::Fyi
            }
        }
    }
}

pub fn tab(role: Role, s: Status) -> Tab {
    match s {
        Status::Merged | Status::Closed | Status::Done => Tab::Done,
        Status::Reviewed | Status::Waiting | Status::Approved | Status::Snoozed => Tab::Waiting,
        Status::Fyi => Tab::Fyi,
        Status::New if role == Role::Team => Tab::Fyi,
        _ => Tab::NeedsYou,
    }
}

/// One sentence on why the task has this status, for the detail view.
pub fn reason(f: &Facts, s: Status) -> String {
    let when = |t: Option<Ts>| t.map(|t| ago_phrase(t, f.now)).unwrap_or_else(|| "a while ago".into());
    match s {
        Status::New => format!("Review requested {}; you haven't reviewed it yet.", when(f.request_at)),
        Status::ReReview => format!(
            "You reviewed {}; review requested again {}.",
            when(f.my_review_at),
            when(f.request_at)
        ),
        Status::Queued => "The agent will start on it shortly.".into(),
        Status::Drafting => "The agent is reviewing it now.".into(),
        Status::DraftReady => "The agent's draft is ready: check the comments, then S sends the checked ones.".into(),
        Status::Stale => "New commits since the draft; a sends it to the agent again.".into(),
        Status::Failed => "The agent run failed; the Log view says why. a tries again.".into(),
        Status::Skipped => format!(
            "Review requested {}; not drafted automatically because {}. a drafts it anyway.",
            when(f.request_at),
            f.auto_skip.as_deref().unwrap_or("of your settings")
        ),
        Status::Sent => "Your pending review is on GitHub; submit it there to finish.".into(),
        Status::Reviewed => format!("You reviewed {}; nothing new from others since.", when(f.my_review_at)),
        Status::NewReplies(n) | Status::NewComments(n) => {
            format!("{n} new comment(s) or replies since you last reviewed, replied or looked.")
        }
        Status::CiFailed => "CI is failing on the latest commit.".into(),
        Status::ChangesRequested => "A reviewer requested changes.".into(),
        Status::Approved => "Approved; nothing new since.".into(),
        Status::Waiting => "Waiting on reviewers.".into(),
        Status::Fyi => "Nothing needs you here.".into(),
        Status::Snoozed => format!(
            "Snoozed; back {}.",
            f.snooze_until
                .map(|t| t.format("%a %H:%M UTC").to_string())
                .unwrap_or_default()
        ),
        Status::Merged => "Merged.".into(),
        Status::Closed => "Closed without merging.".into(),
        Status::Done => "You marked it done; it comes back if anything new arrives.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Pr;
    use serde_json::json;

    const ME: &str = "me";

    fn t(s: &str) -> String {
        format!("2026-01-{s}:00Z")
    }

    fn task(role: &str) -> Task {
        Task {
            role: role.into(),
            requested: role == "reviewer" || role == "team",
            first_seen: t("01T00:00"),
            pr: Pr {
                state: "OPEN".into(),
                created_at: t("01T00:00"),
                ..Pr::default()
            },
            ..Task::default()
        }
    }

    fn item(kind: &str, author: &str, at: &str, extra: serde_json::Value) -> Item {
        Item {
            kind: kind.into(),
            author: author.into(),
            at: t(at),
            extra,
            body: "text".into(),
            ..Item::default()
        }
    }

    fn requested(at: &str) -> Item {
        item("requested", "author", at, json!({"reviewer": ME, "team": false}))
    }

    fn review(author: &str, at: &str, state: &str) -> Item {
        item("review", author, at, json!({"state": state}))
    }

    fn comment(author: &str, at: &str) -> Item {
        item("review_comment", author, at, json!({}))
    }

    fn head(at: &str) -> Item {
        item("head", "author", at, json!({}))
    }

    fn run(task: &Task, items: &[Item]) -> Status {
        let cfg = Config::default();
        status(&Facts::new(task, items, &[], ME, &cfg, ts(&t("20T00:00")).unwrap()))
    }

    #[test]
    fn reviewer_cycle() {
        let req = requested("02T10:00");
        let base = task("reviewer");
        assert_eq!(run(&base, std::slice::from_ref(&req)), Status::New);
        assert_eq!(
            run(&base, &[req.clone(), review(ME, "02T11:00", "PENDING")]),
            Status::Sent
        );

        let reviewed = Task {
            requested: false,
            ..base.clone()
        };
        let mut items = vec![req.clone(), review(ME, "02T12:00", "COMMENTED")];
        assert_eq!(run(&reviewed, &items), Status::Reviewed);

        // New commits alone don't matter.
        items.push(head("03T09:00"));
        assert_eq!(run(&reviewed, &items), Status::Reviewed);

        // Replies by others do; bots and my own comments don't.
        items.push(comment("dependabot[bot]", "03T09:30"));
        items.push(comment(ME, "03T09:40"));
        assert_eq!(run(&reviewed, &items), Status::Reviewed);
        items.push(comment("author", "03T10:00"));
        items.push(comment("other", "03T10:05"));
        assert_eq!(run(&reviewed, &items), Status::NewReplies(2));

        // Looking at them clears it.
        let seen = Task {
            seen_at: Some(t("03T11:00")),
            ..reviewed.clone()
        };
        assert_eq!(run(&seen, &items), Status::Reviewed);

        // The author asks again: a new cycle.
        items.push(requested("04T08:00"));
        assert_eq!(
            run(
                &Task {
                    requested: true,
                    ..seen.clone()
                },
                &items
            ),
            Status::ReReview
        );

        // Reviewing again closes it.
        items.push(review(ME, "04T09:00", "APPROVED"));
        assert_eq!(run(&seen, &items), Status::Reviewed);
    }

    #[test]
    fn request_older_than_the_timeline_window_still_counts() {
        assert_eq!(run(&task("reviewer"), &[]), Status::New);
    }

    #[test]
    fn withdrawn_request_is_fyi() {
        let gone = Task {
            requested: false,
            ..task("reviewer")
        };
        assert_eq!(run(&gone, &[requested("02T10:00")]), Status::Fyi);
        assert_eq!(run(&gone, &[]), Status::Fyi);
    }

    #[test]
    fn team_requests_land_in_fyi_until_worked() {
        let team = task("team");
        let s = run(
            &team,
            &[item(
                "requested",
                "a",
                "02T10:00",
                json!({"reviewer": "core", "team": true}),
            )],
        );
        assert_eq!(s, Status::New);
        assert_eq!(tab(Role::Team, s), Tab::Fyi);
        assert_eq!(tab(Role::Reviewer, s), Tab::NeedsYou);
    }

    #[test]
    fn added_by_hand_opens_a_cycle() {
        let added = task("added");
        assert_eq!(run(&added, &[]), Status::New);
        assert_eq!(run(&added, &[review(ME, "02T00:00", "COMMENTED")]), Status::Reviewed);
    }

    #[test]
    fn author_view() {
        let mine = task("author");
        assert_eq!(run(&mine, &[]), Status::Waiting);
        let ci = Task {
            pr: Pr {
                ci: Some("FAILURE".into()),
                ..mine.pr.clone()
            },
            ..mine.clone()
        };
        assert_eq!(run(&ci, &[]), Status::CiFailed);
        let items = [
            comment("rev", "02T10:00"),
            comment(ME, "02T11:00"),
            comment("rev", "02T12:00"),
        ];
        assert_eq!(
            run(&ci, &items),
            Status::NewComments(1),
            "only what came after my reply"
        );
        let approved = Task {
            pr: Pr {
                review_decision: Some("APPROVED".into()),
                ..mine.pr.clone()
            },
            ..mine.clone()
        };
        assert_eq!(run(&approved, &[]), Status::Approved);
    }

    #[test]
    fn done_and_snooze() {
        let reviewed = Task {
            requested: false,
            done_at: Some(t("05T00:00")),
            ..task("reviewer")
        };
        let mut items = vec![requested("02T10:00"), review(ME, "02T12:00", "COMMENTED")];
        assert_eq!(run(&reviewed, &items), Status::Done);
        items.push(comment("author", "06T00:00"));
        assert_eq!(
            run(&reviewed, &items),
            Status::NewReplies(1),
            "new activity reopens a done task"
        );

        let snoozed = Task {
            snooze_until: Some(t("25T00:00")),
            ..task("reviewer")
        };
        assert_eq!(run(&snoozed, &[]), Status::Snoozed);
        let woke = Task {
            snooze_until: Some(t("19T00:00")),
            ..task("reviewer")
        };
        assert_eq!(run(&woke, &[]), Status::New);
    }

    fn with_job(task: &Task, items: &[Item], status: &str, head: &str, created: &str) -> Status {
        let job = Job {
            id: 1,
            status: status.into(),
            head_sha: head.into(),
            created_at: t(created),
            ..Job::default()
        };
        let cfg = Config::default();
        crate::status::status(&Facts::new(task, items, &[job], ME, &cfg, ts(&t("20T00:00")).unwrap()))
    }

    #[test]
    fn drafts_follow_the_job_and_the_head() {
        let base = Task {
            pr: Pr {
                head_sha: "h1".into(),
                ..task("reviewer").pr
            },
            ..task("reviewer")
        };
        let req = [requested("02T10:00")];
        assert_eq!(with_job(&base, &req, "queued", "h1", "02T11:00"), Status::Queued);
        assert_eq!(with_job(&base, &req, "running", "h1", "02T11:00"), Status::Drafting);
        assert_eq!(with_job(&base, &req, "failed", "h1", "02T11:00"), Status::Failed);
        assert_eq!(with_job(&base, &req, "done", "h1", "02T11:00"), Status::DraftReady);
        assert_eq!(with_job(&base, &req, "done", "h0", "02T11:00"), Status::Stale);

        // A draft from before the latest request belongs to the old cycle.
        let again = [
            requested("02T10:00"),
            review(ME, "03T00:00", "COMMENTED"),
            requested("04T00:00"),
        ];
        assert_eq!(with_job(&base, &again, "done", "h1", "02T11:00"), Status::ReReview);
        assert_eq!(with_job(&base, &again, "done", "h1", "04T01:00"), Status::DraftReady);

        // Asking for a draft on a PR you already reviewed shows it too.
        let reviewed = [requested("02T10:00"), review(ME, "03T00:00", "COMMENTED")];
        let done = Task {
            requested: false,
            ..base.clone()
        };
        assert_eq!(
            with_job(&done, &reviewed, "running", "h1", "03T01:00"),
            Status::Drafting
        );
        assert_eq!(with_job(&done, &reviewed, "done", "h1", "02T11:00"), Status::Reviewed);

        // On your own PR too.
        let mine = Task {
            role: "author".into(),
            ..base.clone()
        };
        assert_eq!(with_job(&mine, &[], "done", "h1", "02T11:00"), Status::DraftReady);

        // Sending wins over the draft.
        let sent = [requested("02T10:00"), review(ME, "02T12:00", "PENDING")];
        assert_eq!(with_job(&base, &sent, "done", "h1", "02T11:00"), Status::Sent);
    }

    #[test]
    fn auto_run_skips_are_shown() {
        let draft = Task {
            pr: Pr {
                is_draft: true,
                ..task("reviewer").pr
            },
            ..task("reviewer")
        };
        let req = [requested("02T10:00")];
        assert_eq!(run(&draft, &req), Status::Skipped);
        let mut cfg = Config::default();
        cfg.auto_run.review_requested = false;
        let f = Facts::new(&draft, &req, &[], ME, &cfg, ts(&t("20T00:00")).unwrap());
        assert_eq!(status(&f), Status::New, "with auto-run off nothing is skipped");
    }

    #[test]
    fn merged_wins() {
        let merged = Task {
            pr: Pr {
                state: "MERGED".into(),
                ..Pr::default()
            },
            ..task("reviewer")
        };
        assert_eq!(run(&merged, &[]), Status::Merged);
        assert_eq!(tab(Role::Reviewer, Status::Merged), Tab::Done);
    }
}
