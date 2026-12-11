use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::db;
use crate::github::{self, Found};
use crate::send;
use crate::status::Role;
use crate::util::{fmt_ts, now};

/// Which role GitHub's searches give this PR, if any.
fn role_from(found: &Found, id: &str) -> Option<Role> {
    if found.mine.contains(id) {
        Some(Role::Author)
    } else if found.direct.contains(id) || found.reviewed.contains(id) {
        Some(Role::Reviewer)
    } else if found.any.contains(id) {
        Some(Role::Team)
    } else if found.involved.contains(id) {
        Some(Role::Involved)
    } else {
        None
    }
}

/// A PR added by hand stays "added" unless GitHub gives it a role that owes more.
fn merge_role(found: Option<Role>, existing: Option<Role>) -> Role {
    match (found, existing) {
        (Some(Role::Involved) | None, Some(Role::Added)) => Role::Added,
        (Some(r), _) => r,
        (None, Some(r)) => r,
        (None, None) => Role::Involved,
    }
}

/// Refreshes every open PR that concerns you on `host`, plus every open task already known.
/// Returns how many PRs were synced.
pub fn sync_host(conn: &Connection, host: &str) -> Result<usize> {
    let found = github::search(host)?;
    db::set_meta(conn, &format!("login:{host}"), &found.viewer)?;

    let mut ids: Vec<String> = vec![];
    for set in [&found.mine, &found.any, &found.direct, &found.reviewed, &found.involved] {
        ids.extend(set.iter().cloned());
    }
    // Known open tasks may have dropped out of every search (merged, closed, request withdrawn).
    for t in db::tasks(conn)? {
        if t.pr.host == host && t.pr.state == "OPEN" {
            ids.push(t.pr.node_id);
        }
    }
    ids.sort();
    ids.dedup();

    let prs = github::prs_by_id(host, &ids)?;
    let now = fmt_ts(now());
    let tx = conn.unchecked_transaction()?;
    for (pr, items) in &prs {
        let existing = db::task_by_key(&tx, host, &pr.repo, pr.number)?.map(|t| Role::parse(&t.role));
        let role = merge_role(role_from(&found, &pr.node_id), existing);
        let requested = found.any.contains(&pr.node_id);
        let task_id = db::upsert_task(&tx, pr, role.as_str(), requested, &now)?;
        for item in items {
            db::upsert_item(&tx, task_id, item)?;
        }
        let gh_ids: Vec<String> = items.iter().map(|i| i.gh_id.clone()).collect();
        db::drop_vanished_pending(&tx, task_id, &gh_ids)?;
    }
    db::set_meta(&tx, &format!("synced:{host}"), &now)?;
    tx.commit()?;
    send::read_back(conn, host)?;
    Ok(prs.len())
}

/// Adds any PR by URL as something to review. Adding a known PR brings it back if done.
pub fn add(conn: &Connection, url: &str) -> Result<i64> {
    let (host, repo, number) =
        github::parse_pr_url(url).context("expected a PR URL like https://github.com/owner/repo/pull/12")?;
    if db::get_meta(conn, &format!("login:{host}"))?.is_none() {
        let d = github::graphql(&host, "query { viewer { login } }", serde_json::json!({}))?;
        db::set_meta(
            conn,
            &format!("login:{host}"),
            d["viewer"]["login"].as_str().unwrap_or_default(),
        )?;
    }
    let (pr, items) = github::pr_by_number(&host, &repo, number)?;
    let existing = db::task_by_key(conn, &host, &repo, number)?;
    let me = db::get_meta(conn, &format!("login:{host}"))?.unwrap_or_default();
    let role = match &existing {
        Some(t) => Role::parse(&t.role),
        // Your own PR gets replies drafted, not a review, even before sync has classified it.
        None if pr.author == me => Role::Author,
        None => Role::Added,
    };
    let requested = existing.as_ref().is_some_and(|t| t.requested);
    let tx = conn.unchecked_transaction()?;
    let id = db::upsert_task(&tx, &pr, role.as_str(), requested, &fmt_ts(now()))?;
    for item in &items {
        db::upsert_item(&tx, id, item)?;
    }
    db::set(&tx, id, &db::Field::DoneAt(None))?;
    db::set(&tx, id, &db::Field::SnoozeUntil(None))?;
    tx.commit()?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        let mut f = Found::default();
        f.mine.insert("a".into());
        f.any.insert("b".into());
        f.direct.insert("c".into());
        f.any.insert("c".into());
        f.reviewed.insert("d".into());
        f.involved.insert("a".into());
        f.involved.insert("e".into());
        assert_eq!(role_from(&f, "a"), Some(Role::Author));
        assert_eq!(role_from(&f, "b"), Some(Role::Team));
        assert_eq!(role_from(&f, "c"), Some(Role::Reviewer));
        assert_eq!(
            role_from(&f, "d"),
            Some(Role::Reviewer),
            "still yours after you reviewed"
        );
        assert_eq!(role_from(&f, "e"), Some(Role::Involved));
        assert_eq!(role_from(&f, "z"), None);
    }

    #[test]
    fn added_is_sticky_unless_github_says_more() {
        assert_eq!(merge_role(Some(Role::Involved), Some(Role::Added)), Role::Added);
        assert_eq!(merge_role(None, Some(Role::Added)), Role::Added);
        assert_eq!(merge_role(Some(Role::Reviewer), Some(Role::Added)), Role::Reviewer);
        assert_eq!(merge_role(None, Some(Role::Author)), Role::Author);
        assert_eq!(merge_role(None, None), Role::Involved);
    }
}
