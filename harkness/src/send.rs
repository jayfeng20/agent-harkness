//! Sends checked draft comments as a *pending* review (visible only to you until you submit it
//! on GitHub), and later reads back what you kept, edited or deleted before submitting.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::db::{self, Finding, Item, Job, Task};
use crate::github;
use crate::util::{first_line, fmt_ts, now, truncate};

/// New-side line numbers each file's patch touches or shows as context. GitHub only accepts
/// review comments on these lines.
pub fn patch_lines(patch: &str) -> HashSet<i64> {
    let mut lines = HashSet::new();
    let mut next: Option<i64> = None;
    for l in patch.lines() {
        if let Some(rest) = l.strip_prefix("@@ ") {
            // "@@ -a,b +c,d @@": the new side starts at c.
            next = rest
                .split_whitespace()
                .find_map(|p| p.strip_prefix('+'))
                .and_then(|p| p.split(',').next())
                .and_then(|n| n.parse().ok());
            continue;
        }
        let Some(n) = next.as_mut() else { continue };
        match l.chars().next() {
            Some('-') => {}
            Some('\\') => {}
            _ => {
                lines.insert(*n);
                *n += 1;
            }
        }
    }
    lines
}

/// Lines GitHub will accept comments on, per file, for the PR as of `head`.
fn commentable(task: &Task, head: &str) -> Result<HashMap<String, HashSet<i64>>> {
    let compare = github::api(
        &task.pr.host,
        &[&format!(
            "repos/{}/compare/{}...{}",
            task.pr.repo, task.pr.base_ref, head
        )],
        None,
    )?;
    Ok(compare["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            Some((
                f["filename"].as_str()?.to_string(),
                patch_lines(f["patch"].as_str().unwrap_or("")),
            ))
        })
        .collect())
}

/// Splits findings into inline comments and ones that must go in the review body.
pub fn split<'a>(findings: &'a [Finding], ok: &HashMap<String, HashSet<i64>>) -> (Vec<&'a Finding>, Vec<&'a Finding>) {
    findings
        .iter()
        .partition(|f| ok.get(&f.path).is_some_and(|lines| lines.contains(&f.line)))
}

fn outside_text(f: &Finding) -> String {
    if f.path.is_empty() {
        format!("- {}", f.body())
    } else {
        format!("- **{}:{}**: {}", f.path, f.line, f.body())
    }
}

fn review_body(outside: &[&Finding]) -> String {
    if outside.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = outside.iter().map(|f| outside_text(f)).collect();
    format!("Comments on lines outside the diff:\n\n{}", lines.join("\n"))
}

/// What would be sent, for the confirmation prompt.
pub fn pending(conn: &Connection, job: &Job) -> Result<Vec<Finding>> {
    Ok(db::job_findings(conn, job.id)?
        .into_iter()
        .filter(|f| f.post && f.sent_at.is_none())
        .collect())
}

/// Creates the pending review. Returns how many comments went in.
pub fn send(conn: &Connection, task: &Task, job: &Job) -> Result<usize> {
    let mut findings = pending(conn, job)?;
    if findings.is_empty() {
        bail!("nothing is checked to send");
    }
    if job.kind == "reply" {
        return send_replies(conn, task, job, findings);
    }
    let ok = commentable(task, &job.head_sha)?;
    let (inline, outside) = split(&findings, &ok);
    let payload = json!({
        "commit_id": job.head_sha,
        "body": review_body(&outside),
        "comments": inline.iter().map(|f| json!({"path": f.path, "line": f.line, "side": "RIGHT", "body": f.body()})).collect::<Vec<_>>(),
    });
    let endpoint = format!("repos/{}/pulls/{}/reviews", task.pr.repo, task.pr.number);
    let review = github::api(&task.pr.host, &["-X", "POST", &endpoint], Some(&payload)).map_err(explain)?;
    let review_id = review["id"].as_i64().context("GitHub returned no review id")?;
    let inline_ids: HashSet<i64> = inline.iter().map(|f| f.id).collect();

    // Match the created comments back to findings, so their fate can be read back later.
    let created = github::api(
        &task.pr.host,
        &[&format!("{endpoint}/{review_id}/comments?per_page=100")],
        None,
    )?;
    let mut created: Vec<&Value> = created.as_array().into_iter().flatten().collect();
    let at = fmt_ts(now());
    let tx = conn.unchecked_transaction()?;
    for f in &mut findings {
        f.sent_review_id = Some(review_id);
        f.sent_at = Some(at.clone());
        if inline_ids.contains(&f.id) {
            f.sent_body = Some(f.body().to_string());
            if let Some(pos) = created
                .iter()
                .position(|c| c["path"] == f.path.as_str() && c["body"] == f.body())
            {
                f.sent_comment_id = created.remove(pos)["id"].as_i64();
            }
        } else {
            f.sent_body = Some(outside_text(f));
        }
        db::update_finding(&tx, f)?;
    }
    mark_pending(
        &tx,
        task,
        job,
        review["node_id"].as_str().unwrap_or_default(),
        review_id,
    )?;
    tx.commit()?;
    Ok(findings.len())
}

fn explain(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().contains("one pending review") {
        anyhow::anyhow!("you already have a pending review on this PR; submit or discard it on GitHub first")
    } else {
        e
    }
}

/// Records your new pending review locally, so the queue shows `sent` before the next sync.
fn mark_pending(conn: &Connection, task: &Task, job: &Job, node_id: &str, review_id: i64) -> Result<()> {
    let me = db::get_meta(conn, &format!("login:{}", task.pr.host))?.unwrap_or_default();
    db::upsert_item(
        conn,
        task.id,
        &Item {
            gh_id: node_id.to_string(),
            kind: "review".into(),
            author: me,
            at: fmt_ts(now()),
            ref_id: Some(review_id),
            extra: json!({ "state": "PENDING", "commit": job.head_sha }),
            ..Item::default()
        },
    )
}

const ADD_REVIEW: &str = "mutation($pr: ID!, $commit: GitObjectID!, $body: String) {
  addPullRequestReview(input: {pullRequestId: $pr, commitOID: $commit, body: $body}) {
    pullRequestReview { id databaseId } } }";

const ADD_REPLY: &str = "mutation($review: ID!, $thread: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {pullRequestReviewId: $review, pullRequestReviewThreadId: $thread, body: $body}) {
    comment { databaseId } } }";

/// The review thread a reply belongs in, when it answers a comment on a line. Replies to anything
/// else (a top-level comment, a review's summary) go in the review's body.
fn thread_of<'a>(f: &Finding, items: &'a [Item]) -> Option<&'a str> {
    let i = items.iter().find(|i| Some(&i.gh_id) == f.reply_to.as_ref())?;
    (i.kind == "review_comment").then(|| i.extra_str("thread")).flatten()
}

/// A reply in the review's body, under a quote of what it answers.
fn quoted(f: &Finding, items: &[Item]) -> String {
    let quote = match items.iter().find(|i| Some(&i.gh_id) == f.reply_to.as_ref()) {
        Some(i) => format!("{}: {}", i.author, first_line(&i.body)),
        None => f.claim.clone(),
    };
    format!("> {}\n\n{}", truncate(&quote, 200), f.body())
}

/// Sends replies on your own PR as one pending review: GitHub's REST API can't put a reply to a
/// thread into a pending review, so this uses GraphQL. Each reply is recorded as soon as it's on
/// GitHub. If one fails, discard or submit the pending review, then send the rest: the ones
/// already sent aren't sent twice.
fn send_replies(conn: &Connection, task: &Task, job: &Job, findings: Vec<Finding>) -> Result<usize> {
    let items = db::items(conn)?.remove(&task.id).unwrap_or_default();
    let mut threaded = vec![];
    let mut general = vec![];
    for f in findings {
        match thread_of(&f, &items) {
            Some(t) => threaded.push((f, t)),
            None => general.push(f),
        }
    }
    let body: Vec<String> = general.iter().map(|f| quoted(f, &items)).collect();
    let host = &task.pr.host;
    let data = github::mutate(
        host,
        ADD_REVIEW,
        json!({ "pr": task.pr.node_id, "commit": job.head_sha, "body": body.join("\n\n") }),
    )
    .map_err(explain)?;
    let review = &data["addPullRequestReview"]["pullRequestReview"];
    let node_id = review["id"].as_str().context("GitHub returned no review id")?;
    let review_id = review["databaseId"].as_i64().context("GitHub returned no review id")?;
    mark_pending(conn, task, job, node_id, review_id)?;
    let at = fmt_ts(now());
    let mut sent = 0;
    for (mut f, text) in general.into_iter().zip(body) {
        f.sent_review_id = Some(review_id);
        f.sent_at = Some(at.clone());
        f.sent_body = Some(text);
        db::update_finding(conn, &f)?;
        sent += 1;
    }
    for (mut f, thread) in threaded {
        let reply = github::mutate(
            host,
            ADD_REPLY,
            json!({ "review": node_id, "thread": thread, "body": f.body() }),
        )
        .with_context(|| {
            format!(
                "sent {sent}, then reply {} failed; discard or submit the pending review on GitHub, then send the rest",
                f.n
            )
        })?;
        f.sent_review_id = Some(review_id);
        f.sent_comment_id = reply["addPullRequestReviewThreadReply"]["comment"]["databaseId"].as_i64();
        f.sent_at = Some(at.clone());
        f.sent_body = Some(f.body().to_string());
        db::update_finding(conn, &f)?;
        sent += 1;
    }
    Ok(sent)
}

/// A sent finding's fate once the review is submitted.
pub fn outcome(f: &Finding, comments: &[(i64, String, String)], review_body: &str) -> &'static str {
    let sent = f.sent_body.as_deref().unwrap_or("").trim();
    // GitHub keeps a pending comment's id when the review is submitted; path + text is the fallback.
    // Findings sent in the review body have neither, so they fall through to the body check.
    let found = f
        .sent_comment_id
        .and_then(|id| comments.iter().find(|c| c.0 == id))
        .or_else(|| comments.iter().find(|c| c.1 == f.path && c.2.trim() == sent));
    match found {
        Some(c) if c.2.trim() == sent => "kept",
        Some(_) => "edited",
        None if review_body.contains(sent) => "kept",
        None => "deleted",
    }
}

/// Records what you kept, edited or deleted of sent findings once their review is submitted.
pub fn read_back(conn: &Connection, host: &str) -> Result<()> {
    let mut by_review: HashMap<i64, Vec<Finding>> = HashMap::new();
    for f in db::findings(conn)?.into_values().flatten() {
        if let (Some(r), None) = (f.sent_review_id, &f.outcome) {
            by_review.entry(r).or_default().push(f);
        }
    }
    for (review_id, mut fs) in by_review {
        let Some(task) = db::task(conn, fs[0].task_id)? else {
            continue;
        };
        if task.pr.host != host {
            continue;
        }
        let endpoint = format!("repos/{}/pulls/{}/reviews/{review_id}", task.pr.repo, task.pr.number);
        let (review_body, comments) = match github::api(host, &[&endpoint], None) {
            // Matching "404" alone would also match PR and review numbers in the endpoint.
            Err(e) if e.to_string().contains("(HTTP 404)") => (None, vec![]),
            Err(e) => return Err(e),
            Ok(r) if r["state"] == "PENDING" => continue,
            Ok(r) => {
                let cs = github::api(host, &[&format!("{endpoint}/comments?per_page=100")], None)?;
                let cs = cs
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| {
                        let s = |k: &str| c[k].as_str().unwrap_or_default().to_string();
                        (c["id"].as_i64().unwrap_or(0), s("path"), s("body"))
                    })
                    .collect();
                (Some(r["body"].as_str().unwrap_or_default().to_string()), cs)
            }
        };
        for f in &mut fs {
            match &review_body {
                // You discarded the pending review: nothing was decided, so the comments can be sent again.
                None => {
                    f.sent_review_id = None;
                    f.sent_comment_id = None;
                    f.sent_body = None;
                    f.sent_at = None;
                }
                Some(body) => f.outcome = Some(outcome(f, &comments, body).into()),
            }
            db::update_finding(conn, f)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_go_in_their_thread_or_the_body() {
        let items = vec![
            Item {
                gh_id: "PRRC_1".into(),
                kind: "review_comment".into(),
                author: "rev".into(),
                body: "Why a loop?".into(),
                extra: json!({"thread": "PRRT_9"}),
                ..Item::default()
            },
            Item {
                gh_id: "IC_2".into(),
                kind: "comment".into(),
                author: "rev".into(),
                body: "Needs a test.\nAlso docs.".into(),
                ..Item::default()
            },
        ];
        let reply = |to: &str| Finding {
            reply_to: Some(to.into()),
            claim: "rev: needs a test".into(),
            comment: "Added one.".into(),
            ..Finding::default()
        };
        assert_eq!(thread_of(&reply("PRRC_1"), &items), Some("PRRT_9"));
        assert_eq!(thread_of(&reply("IC_2"), &items), None);
        assert_eq!(quoted(&reply("IC_2"), &items), "> rev: Needs a test.\n\nAdded one.");
        assert_eq!(quoted(&reply("gone"), &items), "> rev: needs a test\n\nAdded one.");
    }

    #[test]
    fn patch_lines_follow_the_new_side() {
        let patch = "@@ -1,3 +1,4 @@\n a\n-b\n+c\n+d\n e\n@@ -10,2 +11,2 @@ fn x\n f\n+g\n\\ No newline at end of file";
        let mut got: Vec<i64> = patch_lines(patch).into_iter().collect();
        got.sort();
        assert_eq!(got, [1, 2, 3, 4, 11, 12]);
    }

    fn finding(id: i64, path: &str, line: i64) -> Finding {
        Finding {
            id,
            path: path.into(),
            line,
            comment: format!("c{id}"),
            ..Finding::default()
        }
    }

    #[test]
    fn comments_outside_the_diff_go_in_the_body() {
        let fs = [finding(1, "a.rs", 2), finding(2, "a.rs", 50), finding(3, "", 0)];
        let ok = HashMap::from([("a.rs".to_string(), HashSet::from([1, 2, 3]))]);
        let (inline, outside) = split(&fs, &ok);
        assert_eq!(inline.iter().map(|f| f.id).collect::<Vec<_>>(), [1]);
        assert_eq!(
            review_body(&outside),
            "Comments on lines outside the diff:\n\n- **a.rs:50**: c2\n- c3"
        );
    }

    #[test]
    fn outcomes() {
        let sent = |id: Option<i64>, path: &str, body: &str| Finding {
            sent_comment_id: id,
            path: path.into(),
            sent_body: Some(body.into()),
            ..Finding::default()
        };
        let comments = vec![
            (10, "a.rs".to_string(), "same".to_string()),
            (11, "b.rs".to_string(), "changed!".to_string()),
        ];
        assert_eq!(outcome(&sent(Some(10), "a.rs", "same"), &comments, ""), "kept");
        assert_eq!(outcome(&sent(Some(11), "b.rs", "orig"), &comments, ""), "edited");
        assert_eq!(outcome(&sent(Some(12), "a.rs", "gone"), &comments, ""), "deleted");
        assert_eq!(
            outcome(&sent(None, "a.rs", "same"), &comments, ""),
            "kept",
            "falls back to path and text"
        );
        assert_eq!(
            outcome(
                &sent(None, "c.rs", "- **c.rs:9**: x"),
                &comments,
                "...\n- **c.rs:9**: x"
            ),
            "kept"
        );
        assert_eq!(outcome(&sent(None, "", "- general"), &comments, "nothing"), "deleted");
        // In the body, on a file that also has inline comments.
        assert_eq!(
            outcome(&sent(None, "a.rs", "- **a.rs:50**: y"), &comments, "- **a.rs:50**: y"),
            "kept"
        );
    }
}
