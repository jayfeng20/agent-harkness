//! How the agent's drafts fared and what they cost, from the local database: `decisions` is what
//! `/learn-rules` reads, and `report` is `prq stats` and `:stats`.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use chrono::Local;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::db::{self, Finding, Job, Task};
use crate::util::{Ts, ts};

/// What you did with a finding, or `None` while it's still checked and unsent.
pub fn decision(f: &Finding) -> Option<&'static str> {
    if f.sent_at.is_some() {
        Some("sent")
    } else if f.reason.is_some() {
        Some("skipped")
    } else if !f.post {
        Some("unchecked")
    } else {
        None
    }
}

struct Data {
    tasks: HashMap<i64, Task>,
    jobs: Vec<Job>,
    /// With the kind of job that drafted each.
    findings: Vec<(Finding, String)>,
}

fn load(conn: &Connection) -> Result<Data> {
    let tasks: HashMap<i64, Task> = db::tasks(conn)?.into_iter().map(|t| (t.id, t)).collect();
    let mut jobs: Vec<Job> = db::jobs(conn)?.into_values().flatten().collect();
    jobs.sort_by_key(|j| j.id);
    let kinds: HashMap<i64, String> = jobs.iter().map(|j| (j.id, j.kind.clone())).collect();
    let mut findings: Vec<(Finding, String)> = db::findings(conn)?
        .into_values()
        .flatten()
        .map(|f| {
            let kind = kinds.get(&f.job_id).cloned().unwrap_or_default();
            (f, kind)
        })
        .collect();
    findings.sort_by_key(|(f, _)| (f.job_id, f.n));
    Ok(Data { tasks, jobs, findings })
}

/// Your decision on every review finding, oldest first, optionally for one repo. Replies on your
/// own PRs are left out: they're your answers, not the agent's review.
pub fn decisions(conn: &Connection, repo: Option<&str>) -> Result<Vec<Value>> {
    let d = load(conn)?;
    let mut out = vec![];
    for (f, kind) in &d.findings {
        let Some(task) = d.tasks.get(&f.task_id) else { continue };
        if kind == "reply" || repo.is_some_and(|r| !task.pr.repo.eq_ignore_ascii_case(r)) {
            continue;
        }
        let Some(decision) = decision(f) else { continue };
        out.push(json!({
            "repo": task.pr.repo,
            "pr": task.pr.number,
            "severity": f.severity,
            "label": f.label,
            "confidence": f.confidence,
            "path": f.path,
            "claim": f.claim,
            "comment": f.comment,
            "your_edit": f.edited,
            "decision": decision,
            "reason": f.reason,
            "on_github": f.outcome,
        }));
    }
    Ok(out)
}

#[derive(Default)]
struct Tally {
    runs: usize,
    cost: f64,
    findings: usize,
    sent: usize,
}

/// A few lines of label and value.
pub fn report(conn: &Connection, now: Ts) -> Result<Vec<(String, String)>> {
    let d = load(conn)?;
    let money = |days: i64| -> f64 {
        let from = (now.with_timezone(&Local) - chrono::Duration::days(days)).date_naive();
        d.jobs
            .iter()
            .filter(|j| {
                j.finished_at
                    .as_deref()
                    .and_then(ts)
                    .is_some_and(|t| t.with_timezone(&Local).date_naive() > from)
            })
            .filter_map(|j| j.cost_usd)
            // Not `sum()`: summing no f64s gives -0.0, which prints as $-0.00.
            .fold(0.0, |a, c| a + c)
    };
    let count = |status: &str| d.jobs.iter().filter(|j| j.status == status).count();
    let all = d.jobs.iter().filter_map(|j| j.cost_usd).fold(0.0, |a, c| a + c);
    let mut rows = vec![(
        "Agent runs".to_string(),
        format!(
            "{} ({} done, {} failed) · ${all:.2} in all, ${:.2} today, ${:.2} this week",
            d.jobs.len(),
            count("done"),
            count("failed"),
            money(1),
            money(7)
        ),
    )];

    let (reviews, replies): (Vec<_>, Vec<_>) = d.findings.iter().partition(|(_, k)| k != "reply");
    let reviews: Vec<&Finding> = reviews.into_iter().map(|(f, _)| f).collect();
    let n = |pred: &dyn Fn(&Finding) -> bool| reviews.iter().filter(|f| pred(f)).count();
    let outcome = |o: &str| n(&|f| f.outcome.as_deref() == Some(o));
    let drafts = d
        .jobs
        .iter()
        .filter(|j| j.kind != "reply" && j.status == "done")
        .count();
    rows.push((
        "Reviews".into(),
        format!(
            "{drafts} drafts, {} findings: {} sent ({} kept, {} edited, {} deleted, {} not submitted yet), \
             {} skipped, {} unchecked",
            reviews.len(),
            n(&|f| f.sent_at.is_some()),
            outcome("kept"),
            outcome("edited"),
            outcome("deleted"),
            n(&|f| f.sent_at.is_some() && f.outcome.is_none()),
            n(&|f| decision(f) == Some("skipped")),
            n(&|f| decision(f) == Some("unchecked")),
        ),
    ));

    let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
    for f in &reviews {
        if let Some(r) = &f.reason {
            *reasons.entry(r).or_default() += 1;
        }
    }
    if !reasons.is_empty() {
        let list: Vec<String> = reasons.iter().map(|(r, c)| format!("{r} {c}")).collect();
        rows.push(("Skipped as".into(), list.join(" · ")));
    }

    let mut by_severity: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for f in &reviews {
        let e = by_severity.entry(&f.severity).or_default();
        e.0 += 1;
        e.1 += usize::from(f.sent_at.is_some());
    }
    if !by_severity.is_empty() {
        let list: Vec<String> = by_severity
            .iter()
            .map(|(s, (found, sent))| format!("{s} {sent}/{found}"))
            .collect();
        rows.push(("Sent/found".into(), list.join(" · ")));
    }

    if !replies.is_empty() {
        let sent = replies.iter().filter(|(f, _)| f.sent_at.is_some()).count();
        let drafts = d
            .jobs
            .iter()
            .filter(|j| j.kind == "reply" && j.status == "done")
            .count();
        rows.push((
            "Replies".into(),
            format!("{drafts} drafts, {} replies, {sent} sent", replies.len()),
        ));
    }

    let mut by_repo: BTreeMap<&str, Tally> = BTreeMap::new();
    for j in &d.jobs {
        let Some(t) = d.tasks.get(&j.task_id) else { continue };
        let e = by_repo.entry(&t.pr.repo).or_default();
        e.runs += 1;
        e.cost += j.cost_usd.unwrap_or(0.0);
    }
    for f in &reviews {
        let Some(t) = d.tasks.get(&f.task_id) else { continue };
        let e = by_repo.entry(&t.pr.repo).or_default();
        e.findings += 1;
        e.sent += usize::from(f.sent_at.is_some());
    }
    for (i, (repo, t)) in by_repo.iter().enumerate() {
        rows.push((
            if i == 0 { "By repo".into() } else { String::new() },
            format!(
                "{repo}: {} runs, ${:.2}, {} findings, {} sent",
                t.runs, t.cost, t.findings, t.sent
            ),
        ));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Pr;
    use crate::util::fmt_ts;

    #[test]
    fn decisions_and_report_count_what_you_did() {
        let conn = db::memory();
        let pr = Pr {
            host: "github.com".into(),
            repo: "o/r".into(),
            number: 3,
            ..Pr::default()
        };
        let task = db::upsert_task(&conn, &pr, "reviewer", true, "2026-03-01T00:00:00Z").unwrap();
        let review = db::create_job(&conn, task, "review", "h", "2026-03-01T00:00:00Z").unwrap();
        let reply = db::create_job(&conn, task, "reply", "h", "2026-03-01T00:00:00Z").unwrap();
        let now = ts("2026-03-02T12:00:00Z").unwrap();
        for id in [review, reply] {
            let mut j = db::job(&conn, id).unwrap();
            j.status = "done".into();
            j.cost_usd = Some(1.5);
            db::job_finished(&conn, &j, &fmt_ts(now)).unwrap();
        }
        let add = |job_id: i64, n: i64, severity: &str| {
            let f = Finding {
                job_id,
                task_id: task,
                n,
                severity: severity.into(),
                comment: format!("c{n}"),
                post: true,
                ..Finding::default()
            };
            let id = db::insert_finding(&conn, &f).unwrap();
            Finding { id, ..f }
        };
        let mut sent = add(review, 1, "bug");
        sent.sent_at = Some("2026-03-02T00:00:00Z".into());
        sent.outcome = Some("edited".into());
        db::update_sent(&conn, &sent).unwrap();
        let mut skipped = add(review, 2, "style");
        skipped.post = false;
        skipped.reason = Some("taste".into());
        db::update_choice(&conn, &skipped).unwrap();
        add(review, 3, "style"); // still checked: no decision yet
        add(reply, 1, "agree");

        let ds = decisions(&conn, Some("O/R")).unwrap();
        let got: Vec<(&str, &str)> = ds
            .iter()
            .map(|d| (d["comment"].as_str().unwrap(), d["decision"].as_str().unwrap()))
            .collect();
        assert_eq!(got, [("c1", "sent"), ("c2", "skipped")]);
        assert_eq!(ds[0]["on_github"], "edited");
        assert!(decisions(&conn, Some("other/repo")).unwrap().is_empty());

        let report: HashMap<String, String> = report(&conn, now).unwrap().into_iter().collect();
        assert!(report["Agent runs"].starts_with("2 (2 done, 0 failed) · $3.00 in all, $3.00 today"));
        let later: HashMap<String, String> = super::report(&conn, now + chrono::Duration::days(2))
            .unwrap()
            .into_iter()
            .collect();
        assert!(later["Agent runs"].contains("$0.00 today"), "{}", later["Agent runs"]);
        assert!(report["Reviews"].starts_with("1 drafts, 3 findings: 1 sent (0 kept, 1 edited"));
        assert_eq!(report["Skipped as"], "taste 1");
        assert_eq!(report["Sent/found"], "bug 1/1 · style 0/2");
        assert_eq!(report["Replies"], "1 drafts, 1 replies, 0 sent");
        assert_eq!(report["By repo"], "o/r: 2 runs, $3.00, 3 findings, 1 sent");
    }
}
