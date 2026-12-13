//! Turns what GitHub says about a PR, plus local state, into what the queue shows: your part
//! (`Status`), the agent's draft (`Draft`) and the PR's own state (`pr_state`).
//!
//! A PR is a task only while something needs you: a review request, comments addressed to you,
//! or a draft you asked for. For a PR you review, a review request opens a cycle and your
//! submitted review closes it; new commits alone change nothing, and only a new request reopens
//! it (`re-review`).

use std::collections::HashSet;

use crate::config::Config;
use crate::db::{Item, Job, Pr, Task};
use crate::util::{Ts, ago_phrase, ts};
use crate::watch::{self, SkipReason};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Review requested from you directly, or you reviewed it before.
    Reviewer,
    /// Review requested from a team you're on.
    Team,
    Author,
    /// You commented or were mentioned.
    Involved,
    /// You added it by hand (`prq add`).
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

/// Why there's no draft to ask for on your own PR, and where it'll be when there is.
pub const NOTHING_TO_ANSWER: &str = "nothing to answer on your PR yet; it shows up when someone comments";

/// Your part in a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Review requested; you haven't reviewed it yet.
    New,
    /// Your review was requested again after you reviewed.
    ReReview,
    /// Comments addressed to you since you last answered.
    ToAnswer(usize),
    /// Your review is pending on GitHub; submit it there.
    Pending,
    Snoozed,
    /// Your review was requested, then the request was withdrawn before you reviewed.
    Withdrawn,
    /// Nothing left for you.
    Done,
}

impl Status {
    pub fn label(self) -> String {
        match self {
            Status::New => "new".into(),
            Status::ReReview => "re-review".into(),
            Status::ToAnswer(n) => format!("to answer ({n})"),
            Status::Pending => "pending".into(),
            Status::Snoozed => "snoozed".into(),
            Status::Withdrawn => "withdrawn".into(),
            Status::Done => "done".into(),
        }
    }
}

/// The agent's draft for the current request or comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Draft {
    /// Auto-run won't draft it (`Facts::auto_skip` says why); `a` still does.
    Skipped,
    Queued,
    Drafting,
    Ready,
    /// Made for an older commit; the author pushed since.
    Stale,
    Failed,
}

impl Draft {
    /// `kind` is the job's (`review`, `re-review` or `reply`).
    pub fn label(self, kind: &str, skip: Option<&SkipReason>) -> String {
        let what = match kind {
            "reply" => "replies",
            "re-review" => "re-review",
            _ => "review",
        };
        match self {
            Draft::Skipped => format!("skipped: {}", skip.map(SkipReason::short).unwrap_or("settings")),
            Draft::Queued => format!("{what} queued"),
            Draft::Drafting => format!("drafting {what}"),
            Draft::Ready => format!("{what} ready"),
            Draft::Stale => format!("{what} stale"),
            Draft::Failed => format!("{what} failed"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    WaitingOnYou,
    Done,
}

impl Tab {
    pub const ALL: [Tab; 2] = [Tab::WaitingOnYou, Tab::Done];

    pub fn title(self) -> &'static str {
        match self {
            Tab::WaitingOnYou => "Waiting on you",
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
    /// When you started the pending review you have on GitHub, if any.
    pub my_pending: Option<Ts>,
    /// Comments, replies and reviews with text by others (bots excluded) that are addressed to
    /// you, oldest first: on your PR all of them; elsewhere replies in threads you've written in,
    /// and mentions of you.
    pub to_you: Vec<Comment>,
    pub my_last_activity: Option<Ts>,
    pub seen_at: Option<Ts>,
    pub done_at: Option<Ts>,
    pub snooze_until: Option<Ts>,
    pub head_sha: String,
    /// The latest job on this task.
    pub job: Option<JobFacts>,
    /// Why auto-run won't draft this review request, when it would otherwise.
    pub auto_skip: Option<SkipReason>,
    pub now: Ts,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Comment {
    pub at: Ts,
    pub author: String,
    /// GitHub's node id, as in the comments file a job gets.
    pub gh_id: String,
}

#[derive(Debug, Clone)]
pub struct JobFacts {
    /// review | re-review | reply
    pub kind: String,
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
        let my_threads: HashSet<&str> = items
            .iter()
            .filter(|i| i.kind == "review_comment" && mine(i) && !pending(i))
            .filter_map(|i| i.extra_str("thread"))
            .collect();
        let mut to_you: Vec<Comment> = items
            .iter()
            .filter(talk)
            .filter(|i| !mine(i) && !cfg.ignores(&i.author) && !pending(i))
            .filter(|i| {
                role == Role::Author
                    || i.extra_str("thread").is_some_and(|t| my_threads.contains(t))
                    || mentions(&i.body, me)
            })
            .filter_map(|i| {
                Some(Comment {
                    at: at(i)?,
                    author: i.author.clone(),
                    gh_id: i.gh_id.clone(),
                })
            })
            .collect();
        to_you.sort();
        Facts {
            role,
            state: task.pr.state.clone(),
            requested: task.requested,
            request_at,
            my_review_at,
            my_pending: reviews().filter(|i| mine(i) && pending(i)).filter_map(at).max(),
            to_you,
            my_last_activity: items
                .iter()
                .filter(talk)
                .filter(|i| mine(i) && !pending(i))
                .filter_map(at)
                .max(),
            seen_at: task.seen_at.as_deref().and_then(ts),
            done_at: task.done_at.as_deref().and_then(ts),
            snooze_until: task.snooze_until.as_deref().and_then(ts),
            head_sha: task.pr.head_sha.clone(),
            job: jobs.iter().max_by_key(|j| j.id).map(|j| JobFacts {
                kind: j.kind.clone(),
                status: j.status.clone(),
                head_sha: j.head_sha.clone(),
                created_at: ts(&j.created_at),
            }),
            auto_skip: triggered.then(|| watch::skip_reason(&task.pr, cfg)).flatten(),
            now,
        }
    }

    /// What the agent drafts here: a review while one is requested, else replies when comments
    /// wait for your answer, else a review. Nothing on your own PR until someone comments.
    pub fn job_kind(&self) -> Option<&'static str> {
        if !self.cycle_open() && self.unanswered().next().is_some() {
            Some("reply")
        } else if self.role == Role::Author {
            None
        } else if self.my_review_at.is_some() {
            Some("re-review")
        } else {
            Some("review")
        }
    }

    /// The latest job, unless something newer has superseded it: a request, your own submitted
    /// review, marking the task done, or, for replies, a newer comment they don't answer.
    pub fn current_job(&self) -> Option<&JobFacts> {
        let job = self.job.as_ref()?;
        let mut since = self.request_at.max(self.my_review_at).max(self.done_at);
        if job.kind == "reply" {
            since = since.max(self.to_you.last().map(|c| c.at));
        }
        since
            .is_none_or(|s| job.created_at.is_some_and(|c| c >= s))
            .then_some(job)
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

    /// Something here is, or was, for you. Other PRs aren't listed.
    pub fn is_task(&self) -> bool {
        self.request_at.is_some()
            || self.my_review_at.is_some()
            || self.my_pending.is_some()
            || !self.to_you.is_empty()
            || self.job.is_some()
            || self.done_at.is_some()
    }

    fn pr_open(&self) -> bool {
        !matches!(self.state.as_str(), "MERGED" | "CLOSED")
    }

    fn withdrawn(&self) -> bool {
        matches!(self.role, Role::Reviewer | Role::Team)
            && self.request_at.is_some()
            && self.my_review_at.is_none()
            && !self.cycle_open()
    }

    /// Comments addressed to you after you last commented, reviewed or marked the task done.
    /// Unlike `unseen`, looking at them doesn't answer them.
    pub fn unanswered(&self) -> impl Iterator<Item = &Comment> {
        let since = self.my_last_activity.max(self.my_review_at).max(self.done_at);
        self.to_you.iter().filter(move |c| since.is_none_or(|s| c.at > s))
    }

    /// Activity is "new" after you last spoke, reviewed, or looked.
    fn unseen_since(&self) -> Option<Ts> {
        let spoke = match self.role {
            r if r.reviews() => self.my_review_at.max(self.my_last_activity),
            _ => self.my_last_activity,
        };
        spoke.max(self.seen_at)
    }

    /// You've reviewed, commented or looked at least once.
    pub fn engaged(&self) -> bool {
        self.unseen_since().is_some()
    }

    pub fn is_unseen(&self, t: Ts) -> bool {
        self.unseen_since().is_none_or(|s| t > s)
    }
}

/// `@login` in `body`, as GitHub links it: not inside an email address or a longer login.
fn mentions(body: &str, login: &str) -> bool {
    if login.is_empty() {
        return false;
    }
    let body = body.to_lowercase();
    let needle = format!("@{}", login.to_lowercase());
    let login_char = |c: char| c.is_alphanumeric() || c == '-';
    body.match_indices(&needle).any(|(i, _)| {
        body[..i].chars().next_back().is_none_or(|c| !login_char(c))
            && body[i + needle.len()..].chars().next().is_none_or(|c| !login_char(c))
    })
}

pub fn status(f: &Facts) -> Status {
    let open = f.pr_open();
    // Marking a task done holds until something newer than that needs you.
    let after_done = |t: Option<Ts>| f.done_at.is_none_or(|d| t.is_some_and(|t| t > d));
    let to_answer = f.unanswered().count();
    let yours = if f.my_pending.is_some() {
        Some(Status::Pending)
    } else if !open {
        None
    } else if f.cycle_open() && after_done(f.request_at) {
        Some(if f.my_review_at.is_some() {
            Status::ReReview
        } else {
            Status::New
        })
    } else if to_answer > 0 {
        Some(Status::ToAnswer(to_answer))
    } else {
        None
    };
    match yours {
        Some(_) if f.snooze_until.is_some_and(|s| s > f.now) => Status::Snoozed,
        Some(s) => s,
        None if open && f.withdrawn() => Status::Withdrawn,
        None => Status::Done,
    }
}

pub fn draft(f: &Facts, s: Status) -> Option<Draft> {
    // A draft for a merged or closed PR has nothing left to do.
    if !f.pr_open() && s != Status::Pending {
        return None;
    }
    if let Some(j) = f.current_job() {
        return match j.status.as_str() {
            "queued" => Some(Draft::Queued),
            "running" => Some(Draft::Drafting),
            "failed" => Some(Draft::Failed),
            _ if j.head_sha != f.head_sha => Some(Draft::Stale),
            // Once sent, the pending review stands for the draft.
            _ if s == Status::Pending => None,
            _ => Some(Draft::Ready),
        };
    }
    (matches!(s, Status::New | Status::ReReview) && f.auto_skip.is_some()).then_some(Draft::Skipped)
}

/// Which list the task is in; `None` if it isn't a task.
pub fn tab(f: &Facts, s: Status, d: Option<Draft>) -> Option<Tab> {
    if !f.is_task() {
        return None;
    }
    Some(match s {
        Status::Pending => Tab::WaitingOnYou,
        _ if !f.pr_open() => Tab::Done,
        Status::New | Status::ReReview | Status::ToAnswer(_) | Status::Snoozed => Tab::WaitingOnYou,
        Status::Withdrawn => Tab::Done,
        // A draft you asked for on a finished task.
        Status::Done if d.is_some_and(|d| d != Draft::Skipped) => Tab::WaitingOnYou,
        Status::Done => Tab::Done,
    })
}

/// The PR's own state on GitHub. It's for information only and never moves a task between tabs.
pub fn pr_state(pr: &Pr) -> &'static str {
    match (pr.state.as_str(), pr.ci.as_deref(), pr.review_decision.as_deref()) {
        ("MERGED", ..) => "merged",
        ("CLOSED", ..) => "closed",
        _ if pr.is_draft => "draft",
        (_, Some("FAILURE" | "ERROR"), _) => "ci failed",
        (_, _, Some("CHANGES_REQUESTED")) => "changes requested",
        (_, _, Some("APPROVED")) => "approved",
        (_, Some("PENDING" | "EXPECTED"), _) => "ci running",
        _ => "",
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
        Status::ToAnswer(n) => format!("{n} comment(s) for you since you last answered; replying or x clears it."),
        Status::Pending => "Your pending review is on GitHub; submit it there to finish.".into(),
        Status::Snoozed => format!(
            "Snoozed; back {}.",
            f.snooze_until
                .map(|t| t.format("%a %H:%M UTC").to_string())
                .unwrap_or_default()
        ),
        Status::Withdrawn => "Your review was requested, then the request was withdrawn.".into(),
        Status::Done => match f.state.as_str() {
            "MERGED" => "Merged.".into(),
            "CLOSED" => "Closed without merging.".into(),
            _ if f.done_at.is_some() => "You marked it done; it comes back when something new needs you.".into(),
            _ => "Nothing needs you: you've reviewed or answered everything.".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                head_sha: "h1".into(),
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
        item("comment", author, at, json!({}))
    }

    fn in_thread(author: &str, at: &str, thread: &str) -> Item {
        item("review_comment", author, at, json!({"thread": thread}))
    }

    fn head(at: &str) -> Item {
        item("head", "author", at, json!({}))
    }

    fn job(status: &str, head: &str, created: &str) -> Job {
        Job {
            id: 1,
            kind: "review".into(),
            status: status.into(),
            head_sha: head.into(),
            created_at: t(created),
            ..Job::default()
        }
    }

    fn facts(task: &Task, items: &[Item], jobs: &[Job], cfg: &Config) -> Facts {
        Facts::new(task, items, jobs, ME, cfg, ts(&t("20T00:00")).unwrap())
    }

    /// Status, draft and tab.
    fn eval(task: &Task, items: &[Item], jobs: &[Job]) -> (Status, Option<Draft>, Option<Tab>) {
        let f = facts(task, items, jobs, &Config::default());
        let s = status(&f);
        let d = draft(&f, s);
        (s, d, tab(&f, s, d))
    }

    fn run(task: &Task, items: &[Item]) -> Status {
        eval(task, items, &[]).0
    }

    #[test]
    fn reviewer_cycle() {
        let req = requested("02T10:00");
        let base = task("reviewer");
        assert_eq!(eval(&base, std::slice::from_ref(&req), &[]).2, Some(Tab::WaitingOnYou));
        assert_eq!(run(&base, std::slice::from_ref(&req)), Status::New);
        assert_eq!(
            run(&base, &[req.clone(), review(ME, "02T11:00", "PENDING")]),
            Status::Pending
        );

        let reviewed = Task {
            requested: false,
            ..base.clone()
        };
        let mut items = vec![
            req.clone(),
            review(ME, "02T12:00", "COMMENTED"),
            in_thread(ME, "02T12:00", "T1"),
        ];
        assert_eq!(eval(&reviewed, &items, &[]).0, Status::Done);
        assert_eq!(eval(&reviewed, &items, &[]).2, Some(Tab::Done));

        // New commits change nothing, nor do comments that aren't to you.
        items.push(head("03T09:00"));
        items.push(comment("other", "03T09:10"));
        items.push(in_thread("author", "03T09:20", "T2"));
        assert_eq!(run(&reviewed, &items), Status::Done);

        // Replies in your thread are, except from bots; so are mentions.
        items.push(in_thread("dependabot[bot]", "03T09:30", "T1"));
        assert_eq!(run(&reviewed, &items), Status::Done);
        items.push(in_thread("author", "03T10:00", "T1"));
        items.push(Item {
            body: "what do you think, @Me?".into(),
            ..comment("other", "03T10:05")
        });
        assert_eq!(run(&reviewed, &items), Status::ToAnswer(2));

        // Looking doesn't answer them; replying does.
        let seen = Task {
            seen_at: Some(t("03T11:00")),
            ..reviewed.clone()
        };
        assert_eq!(run(&seen, &items), Status::ToAnswer(2));
        items.push(in_thread(ME, "03T12:00", "T1"));
        assert_eq!(run(&seen, &items), Status::Done);

        // The author asks again: a new cycle, which reviewing closes.
        items.push(requested("04T08:00"));
        let asked = Task {
            requested: true,
            ..seen.clone()
        };
        assert_eq!(run(&asked, &items), Status::ReReview);
        items.push(review(ME, "04T09:00", "APPROVED"));
        assert_eq!(run(&seen, &items), Status::Done);
    }

    #[test]
    fn request_older_than_the_timeline_window_still_counts() {
        assert_eq!(run(&task("reviewer"), &[]), Status::New);
    }

    #[test]
    fn withdrawn_requests_are_done() {
        let gone = Task {
            requested: false,
            ..task("reviewer")
        };
        assert_eq!(
            eval(&gone, &[requested("02T10:00")], &[]),
            (Status::Withdrawn, None, Some(Tab::Done))
        );
        assert_eq!(eval(&gone, &[], &[]).2, None, "never requested: not a task");
    }

    #[test]
    fn team_requests_wait_on_you() {
        let team_req = item("requested", "a", "02T10:00", json!({"reviewer": "core", "team": true}));
        assert_eq!(
            eval(&task("team"), &[team_req], &[]),
            (Status::New, None, Some(Tab::WaitingOnYou))
        );
    }

    #[test]
    fn added_by_hand_opens_a_cycle() {
        let added = task("added");
        assert_eq!(run(&added, &[]), Status::New);
        assert_eq!(run(&added, &[review(ME, "02T00:00", "COMMENTED")]), Status::Done);
    }

    #[test]
    fn my_pr_is_a_task_only_while_comments_wait() {
        let mine = Task {
            pr: Pr {
                ci: Some("FAILURE".into()),
                ..task("author").pr
            },
            ..task("author")
        };
        assert_eq!(eval(&mine, &[], &[]).2, None, "nothing to answer: not listed");
        let items = [
            comment("rev", "02T10:00"),
            comment(ME, "02T11:00"),
            in_thread("rev", "02T12:00", "T9"),
            review("rev", "02T12:00", "CHANGES_REQUESTED"),
        ];
        assert_eq!(
            eval(&mine, &items, &[]),
            (Status::ToAnswer(2), None, Some(Tab::WaitingOnYou)),
            "only what came after my reply; ci doesn't matter"
        );
        let looked = Task {
            seen_at: Some(t("03T00:00")),
            ..mine.clone()
        };
        assert_eq!(run(&looked, &items), Status::ToAnswer(2));
        let answered = [&items[..], &[review(ME, "03T00:00", "COMMENTED")]].concat();
        assert_eq!(eval(&mine, &answered, &[]), (Status::Done, None, Some(Tab::Done)));
    }

    #[test]
    fn done_and_snooze() {
        let reviewed = Task {
            requested: false,
            done_at: Some(t("05T00:00")),
            ..task("reviewer")
        };
        let mut items = vec![
            requested("02T10:00"),
            review(ME, "02T12:00", "COMMENTED"),
            in_thread(ME, "02T12:00", "T1"),
            in_thread("author", "04T00:00", "T1"),
        ];
        assert_eq!(run(&reviewed, &items), Status::Done, "done answers what came before");
        items.push(comment("other", "06T00:00"));
        assert_eq!(run(&reviewed, &items), Status::Done, "not to you");
        items.push(in_thread("author", "06T00:00", "T1"));
        assert_eq!(
            run(&reviewed, &items),
            Status::ToAnswer(1),
            "comes back for something new"
        );

        // Rejecting a review request holds until you're asked again.
        let rejected = Task {
            done_at: Some(t("03T00:00")),
            ..task("reviewer")
        };
        assert_eq!(run(&rejected, &[requested("02T10:00")]), Status::Done);
        assert_eq!(
            run(&rejected, &[requested("02T10:00"), requested("04T00:00")]),
            Status::New
        );

        let snoozed = Task {
            snooze_until: Some(t("25T00:00")),
            ..task("reviewer")
        };
        assert_eq!(eval(&snoozed, &[], &[]).0, Status::Snoozed);
        assert_eq!(eval(&snoozed, &[], &[]).2, Some(Tab::WaitingOnYou));
        let woke = Task {
            snooze_until: Some(t("19T00:00")),
            ..task("reviewer")
        };
        assert_eq!(run(&woke, &[]), Status::New);
    }

    #[test]
    fn drafts_follow_the_job_and_the_head() {
        let base = task("reviewer");
        let req = [requested("02T10:00")];
        let d = |items: &[Item], j: Job| eval(&base, items, &[j]).1;
        assert_eq!(d(&req, job("queued", "h1", "02T11:00")), Some(Draft::Queued));
        assert_eq!(d(&req, job("running", "h1", "02T11:00")), Some(Draft::Drafting));
        assert_eq!(d(&req, job("failed", "h1", "02T11:00")), Some(Draft::Failed));
        assert_eq!(d(&req, job("done", "h1", "02T11:00")), Some(Draft::Ready));
        assert_eq!(d(&req, job("done", "h0", "02T11:00")), Some(Draft::Stale));

        // A draft from before the latest request belongs to the old cycle.
        let again = [
            requested("02T10:00"),
            review(ME, "03T00:00", "COMMENTED"),
            requested("04T00:00"),
        ];
        assert_eq!(d(&again, job("done", "h1", "02T11:00")), None);
        assert_eq!(d(&again, job("done", "h1", "04T01:00")), Some(Draft::Ready));

        // Once sent, the pending review stands for it, unless the author pushed since.
        let sent = [requested("02T10:00"), review(ME, "02T12:00", "PENDING")];
        assert_eq!(eval(&base, &sent, &[job("done", "h1", "02T11:00")]).1, None);
        assert_eq!(
            eval(&base, &sent, &[job("done", "h0", "02T11:00")]).1,
            Some(Draft::Stale)
        );

        // A draft you ask for on a finished task puts it back in front of you.
        let done = Task {
            requested: false,
            ..base.clone()
        };
        let reviewed = [requested("02T10:00"), review(ME, "03T00:00", "COMMENTED")];
        assert_eq!(
            eval(&done, &reviewed, &[job("running", "h1", "03T01:00")]),
            (Status::Done, Some(Draft::Drafting), Some(Tab::WaitingOnYou))
        );
        assert_eq!(
            eval(&done, &reviewed, &[job("done", "h1", "02T11:00")]),
            (Status::Done, None, Some(Tab::Done))
        );

        // Marking it done drops the draft.
        let dropped = Task {
            done_at: Some(t("03T00:00")),
            ..base.clone()
        };
        assert_eq!(
            eval(&dropped, &req, &[job("done", "h1", "02T11:00")]),
            (Status::Done, None, Some(Tab::Done))
        );

        // Replies are superseded by a newer comment they don't answer.
        let mine = task("author");
        let reply = Job {
            kind: "reply".into(),
            ..job("done", "h1", "02T11:00")
        };
        let asked = [comment("rev", "02T10:00")];
        assert_eq!(eval(&mine, &asked, std::slice::from_ref(&reply)).1, Some(Draft::Ready));
        let more = [comment("rev", "02T10:00"), comment("rev", "02T12:00")];
        assert_eq!(eval(&mine, &more, &[reply]).1, None);
    }

    #[test]
    fn auto_run_skips_are_shown() {
        let draft_pr = Task {
            pr: Pr {
                is_draft: true,
                ..task("reviewer").pr
            },
            ..task("reviewer")
        };
        let req = [requested("02T10:00")];
        let (s, d, _) = eval(&draft_pr, &req, &[]);
        assert_eq!((s, d), (Status::New, Some(Draft::Skipped)));
        let f = facts(&draft_pr, &req, &[], &Config::default());
        assert_eq!(d.unwrap().label("review", f.auto_skip.as_ref()), "skipped: draft PR");

        let mut cfg = Config::default();
        cfg.auto_run.review_requested = false;
        let f = facts(&draft_pr, &req, &[], &cfg);
        assert_eq!(draft(&f, status(&f)), None, "with auto-run off nothing is skipped");
    }

    #[test]
    fn merged_is_done() {
        let merged = Task {
            pr: Pr {
                state: "MERGED".into(),
                ..task("reviewer").pr
            },
            ..task("reviewer")
        };
        assert_eq!(
            eval(&merged, &[requested("02T10:00")], &[job("done", "h0", "02T11:00")]),
            (Status::Done, None, Some(Tab::Done))
        );
        assert_eq!(pr_state(&merged.pr), "merged");
    }

    #[test]
    fn pr_states() {
        let pr = |ci: Option<&str>, decision: Option<&str>| Pr {
            state: "OPEN".into(),
            ci: ci.map(Into::into),
            review_decision: decision.map(Into::into),
            ..Pr::default()
        };
        assert_eq!(pr_state(&pr(Some("FAILURE"), Some("APPROVED"))), "ci failed");
        assert_eq!(
            pr_state(&pr(Some("SUCCESS"), Some("CHANGES_REQUESTED"))),
            "changes requested"
        );
        assert_eq!(pr_state(&pr(Some("PENDING"), Some("APPROVED"))), "approved");
        assert_eq!(pr_state(&pr(Some("PENDING"), None)), "ci running");
        assert_eq!(pr_state(&pr(Some("SUCCESS"), None)), "");
    }

    #[test]
    fn mention_rules() {
        assert!(mentions("@me please look", "me"));
        assert!(mentions("cc @ME.", "me"));
        assert!(!mentions("@meg please look", "me"));
        assert!(!mentions("mail me@me.com", "me"));
        assert!(!mentions("@me-bot", "me"));
        assert!(!mentions("anything", ""));
    }

    #[test]
    fn draft_labels_name_the_kind() {
        assert_eq!(Draft::Drafting.label("reply", None), "drafting replies");
        assert_eq!(Draft::Ready.label("re-review", None), "re-review ready");
        assert_eq!(Draft::Stale.label("review", None), "review stale");
    }
}
