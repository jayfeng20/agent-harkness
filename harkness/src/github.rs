//! All GitHub access goes through the `gh` CLI, so whatever hosts and accounts it's logged into
//! just work, and no token ever passes through this program.

use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::db::{Item, Pr};

/// Runs `gh api` with `body` on stdin and returns parsed stdout.
pub fn api(host: &str, args: &[&str], body: Option<&Value>) -> Result<Value> {
    let mut cmd = Command::new("gh");
    cmd.args(["api", "--hostname", host]).args(args);
    if body.is_some() {
        cmd.args(["--input", "-"]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running gh; is the GitHub CLI installed?")?;
    if let Some(body) = body {
        child.stdin.take().unwrap().write_all(body.to_string().as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("gh auth login") || err.contains("not logged") {
            bail!("gh isn't logged in to {host}; run: gh auth login --hostname {host}");
        }
        // GraphQL errors come back with a non-zero exit but still carry the data we asked for.
        if let Ok(v) = serde_json::from_str::<Value>(&stdout)
            && v.get("data").is_some_and(|d| !d.is_null())
        {
            return Ok(v);
        }
        bail!("gh api {}: {}", args.join(" "), err.trim());
    }
    if stdout.trim().is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(&stdout)?)
}

pub fn graphql(host: &str, query: &str, variables: Value) -> Result<Value> {
    let v = api(
        host,
        &["graphql"],
        Some(&json!({ "query": query, "variables": variables })),
    )?;
    match v.get("data") {
        Some(d) if !d.is_null() => Ok(d.clone()),
        _ => bail!("GitHub GraphQL error: {}", v.get("errors").unwrap_or(&v)),
    }
}

/// A GraphQL mutation. A query may return partial data on purpose; a mutation with any error
/// didn't do what was asked, even though `data` is present.
pub fn mutate(host: &str, query: &str, variables: Value) -> Result<Value> {
    let v = api(
        host,
        &["graphql"],
        Some(&json!({ "query": query, "variables": variables })),
    )?;
    if let Some(errors) = v["errors"].as_array().filter(|e| !e.is_empty()) {
        let msgs: Vec<&str> = errors.iter().filter_map(|e| e["message"].as_str()).collect();
        bail!("GitHub: {}", msgs.join("; "));
    }
    Ok(v["data"].clone())
}

const SEARCH: &str = "query($direct: String!, $any: String!, $mine: String!, $involved: String!, $reviewed: String!) {
  viewer { login }
  direct: search(query: $direct, type: ISSUE, first: 100) { nodes { ... on PullRequest { id } } }
  any: search(query: $any, type: ISSUE, first: 100) { nodes { ... on PullRequest { id } } }
  mine: search(query: $mine, type: ISSUE, first: 100) { nodes { ... on PullRequest { id } } }
  involved: search(query: $involved, type: ISSUE, first: 100) { nodes { ... on PullRequest { id } } }
  reviewed: search(query: $reviewed, type: ISSUE, first: 100) { nodes { ... on PullRequest { id } } }
}";

/// Open PRs that concern the viewer, by how they concern them.
#[derive(Debug, Default)]
pub struct Found {
    pub viewer: String,
    /// Review requested from the viewer directly.
    pub direct: HashSet<String>,
    /// Review requested from the viewer or one of their teams.
    pub any: HashSet<String>,
    pub mine: HashSet<String>,
    pub involved: HashSet<String>,
    pub reviewed: HashSet<String>,
}

pub fn search(host: &str) -> Result<Found> {
    let q = |s: &str| format!("is:pr is:open archived:false {s}");
    let d = graphql(
        host,
        SEARCH,
        json!({
            "direct": q("user-review-requested:@me"),
            "any": q("review-requested:@me"),
            "mine": q("author:@me"),
            "involved": q("involves:@me"),
            "reviewed": q("reviewed-by:@me"),
        }),
    )?;
    let ids = |key: &str| -> HashSet<String> {
        d[key]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["id"].as_str().map(String::from))
            .collect()
    };
    Ok(Found {
        viewer: d["viewer"]["login"].as_str().unwrap_or_default().to_string(),
        direct: ids("direct"),
        any: ids("any"),
        mine: ids("mine"),
        involved: ids("involved"),
        reviewed: ids("reviewed"),
    })
}

/// Sizes are bounded so 20 PRs stay well under GitHub's per-query node limit.
const PR_FIELDS: &str = "fragment pr on PullRequest {
  id number title url state isDraft createdAt updatedAt
  additions deletions changedFiles reviewDecision
  author { login __typename } repository { nameWithOwner } baseRefName headRefOid
  commits(last: 1) { nodes { commit { oid committedDate statusCheckRollup { state } } } }
  timelineItems(last: 50, itemTypes: [REVIEW_REQUESTED_EVENT]) { nodes { ... on ReviewRequestedEvent {
    id createdAt actor { login __typename } requestedReviewer { __typename ... on User { login } ... on Team { slug } } } } }
  reviews(last: 30) { nodes { id databaseId author { login __typename } state submittedAt createdAt commit { oid } body } }
  comments(last: 50) { nodes { id databaseId author { login __typename } body createdAt } }
  reviewThreads(last: 50) { nodes { id isResolved comments(last: 30) { nodes {
    id databaseId author { login __typename } body createdAt path line originalLine
    replyTo { databaseId } pullRequestReview { databaseId } } } } }
}";

pub fn prs_by_id(host: &str, ids: &[String]) -> Result<Vec<(Pr, Vec<Item>)>> {
    let mut out = vec![];
    for chunk in ids.chunks(20) {
        let query = format!("query($ids: [ID!]!) {{ nodes(ids: $ids) {{ ...pr }} }}\n{PR_FIELDS}");
        let d = graphql(host, &query, json!({ "ids": chunk }))?;
        for node in d["nodes"].as_array().into_iter().flatten() {
            if node.is_null() {
                continue; // deleted, or no longer visible to this account
            }
            out.push(convert(host, serde_json::from_value(node.clone())?));
        }
    }
    Ok(out)
}

pub fn pr_by_number(host: &str, repo: &str, number: i64) -> Result<(Pr, Vec<Item>)> {
    let (owner, name) = repo.split_once('/').context("repo must be owner/name")?;
    let query = format!(
        "query($owner: String!, $name: String!, $number: Int!) {{
           repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ ...pr }} }} }}\n{PR_FIELDS}"
    );
    let d = graphql(host, &query, json!({ "owner": owner, "name": name, "number": number }))?;
    let node = &d["repository"]["pullRequest"];
    if node.is_null() {
        bail!("{repo}#{number} not found on {host}");
    }
    Ok(convert(host, serde_json::from_value(node.clone())?))
}

/// `https://github.com/owner/repo/pull/12` → `("github.com", "owner/repo", 12)`.
pub fn parse_pr_url(url: &str) -> Option<(String, String, i64)> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        [host, owner, repo, "pull", number, ..] => {
            Some((host.to_string(), format!("{owner}/{repo}"), number.parse().ok()?))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
    #[serde(rename = "__typename", default)]
    typename: String,
}

/// GraphQL gives bots their bare name ("codecov"); add the "[bot]" suffix REST and the web UI
/// use, so bot activity can be told apart and ignored.
fn login(l: &Option<Login>) -> String {
    match l {
        Some(l) if l.typename == "Bot" && !l.login.ends_with("[bot]") => format!("{}[bot]", l.login),
        Some(l) => l.login.clone(),
        None => "ghost".into(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlPr {
    id: String,
    number: i64,
    title: String,
    url: String,
    state: String,
    is_draft: bool,
    created_at: String,
    updated_at: String,
    additions: i64,
    deletions: i64,
    changed_files: i64,
    review_decision: Option<String>,
    author: Option<Login>,
    repository: GqlRepo,
    base_ref_name: String,
    head_ref_oid: String,
    commits: Nodes<GqlCommitNode>,
    timeline_items: Nodes<GqlRequest>,
    reviews: Nodes<GqlReview>,
    comments: Nodes<GqlComment>,
    review_threads: Nodes<GqlThread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlRepo {
    name_with_owner: String,
}

#[derive(Deserialize)]
struct GqlCommitNode {
    commit: GqlCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlCommit {
    oid: String,
    committed_date: String,
    status_check_rollup: Option<GqlRollup>,
}

#[derive(Deserialize)]
struct GqlRollup {
    state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlRequest {
    id: String,
    created_at: String,
    actor: Option<Login>,
    requested_reviewer: Option<GqlReviewer>,
}

#[derive(Deserialize)]
struct GqlReviewer {
    #[serde(rename = "__typename")]
    typename: String,
    login: Option<String>,
    slug: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlReview {
    id: String,
    database_id: Option<i64>,
    author: Option<Login>,
    state: String,
    submitted_at: Option<String>,
    created_at: String,
    commit: Option<GqlOid>,
    body: String,
}

#[derive(Deserialize)]
struct GqlOid {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlComment {
    id: String,
    database_id: Option<i64>,
    author: Option<Login>,
    body: String,
    created_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlThread {
    id: String,
    is_resolved: bool,
    comments: Nodes<GqlThreadComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlThreadComment {
    id: String,
    database_id: Option<i64>,
    author: Option<Login>,
    body: String,
    created_at: String,
    path: String,
    line: Option<i64>,
    original_line: Option<i64>,
    reply_to: Option<GqlDbId>,
    pull_request_review: Option<GqlDbId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlDbId {
    database_id: Option<i64>,
}

fn convert(host: &str, p: GqlPr) -> (Pr, Vec<Item>) {
    let head = p.commits.nodes.into_iter().next().map(|n| n.commit);
    let pr = Pr {
        host: host.to_string(),
        repo: p.repository.name_with_owner,
        number: p.number,
        node_id: p.id,
        title: p.title,
        url: p.url,
        author: login(&p.author),
        state: p.state,
        is_draft: p.is_draft,
        created_at: p.created_at,
        updated_at: p.updated_at,
        head_sha: p.head_ref_oid,
        head_at: head.as_ref().map(|c| c.committed_date.clone()),
        base_ref: p.base_ref_name,
        additions: p.additions,
        deletions: p.deletions,
        changed_files: p.changed_files,
        ci: head
            .as_ref()
            .and_then(|c| c.status_check_rollup.as_ref().map(|r| r.state.clone())),
        review_decision: p.review_decision,
    };

    let mut items = vec![];
    for r in p.timeline_items.nodes {
        let who = r.requested_reviewer.as_ref();
        items.push(Item {
            gh_id: r.id,
            kind: "requested".into(),
            author: login(&r.actor),
            at: r.created_at,
            extra: json!({
                "reviewer": who.and_then(|w| w.login.clone().or(w.slug.clone())).unwrap_or_default(),
                "team": who.is_some_and(|w| w.typename == "Team"),
            }),
            ..Item::default()
        });
    }
    let mut pending_reviews = HashSet::new();
    for r in p.reviews.nodes {
        if r.state == "PENDING" {
            pending_reviews.extend(r.database_id);
        }
        items.push(Item {
            gh_id: r.id,
            kind: "review".into(),
            author: login(&r.author),
            at: r.submitted_at.unwrap_or(r.created_at),
            body: r.body,
            ref_id: r.database_id,
            extra: json!({ "state": r.state, "commit": r.commit.map(|c| c.oid) }),
            ..Item::default()
        });
    }
    for c in p.comments.nodes {
        items.push(Item {
            gh_id: c.id,
            kind: "comment".into(),
            author: login(&c.author),
            at: c.created_at,
            body: c.body,
            ref_id: c.database_id,
            ..Item::default()
        });
    }
    for t in p.review_threads.nodes {
        for c in t.comments.nodes {
            let review = c.pull_request_review.and_then(|r| r.database_id);
            let mut extra = json!({
                "reply_to": c.reply_to.and_then(|r| r.database_id),
                "review": review,
                "resolved": t.is_resolved,
                "thread": t.id,
            });
            // Comments inside an unsubmitted review are only visible to you; treat them as pending.
            if review.is_some_and(|r| pending_reviews.contains(&r)) {
                extra["state"] = json!("PENDING");
            }
            items.push(Item {
                gh_id: c.id,
                kind: "review_comment".into(),
                author: login(&c.author),
                at: c.created_at,
                body: c.body,
                path: Some(c.path),
                line: c.line.or(c.original_line),
                ref_id: c.database_id,
                extra,
            });
        }
    }
    if let Some(c) = head {
        items.push(Item {
            gh_id: format!("head:{}", c.oid),
            kind: "head".into(),
            at: c.committed_date,
            extra: json!({ "sha": c.oid }),
            ..Item::default()
        });
    }
    (pr, items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pr_urls() {
        assert_eq!(
            parse_pr_url("https://github.com/sharkdp/fd/pull/2128/files"),
            Some(("github.com".into(), "sharkdp/fd".into(), 2128))
        );
        assert_eq!(
            parse_pr_url("https://ghe.example.com/a/b/pull/7").unwrap().0,
            "ghe.example.com"
        );
        assert_eq!(parse_pr_url("https://github.com/a/b/issues/7"), None);
    }

    #[test]
    fn converts_a_pr() {
        let node = json!({
            "id": "PR_1", "number": 5, "title": "T", "url": "u", "state": "OPEN", "isDraft": false,
            "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-02T00:00:00Z",
            "additions": 3, "deletions": 1, "changedFiles": 1, "reviewDecision": null,
            "author": {"login": "alice"}, "repository": {"nameWithOwner": "o/r"},
            "baseRefName": "main", "headRefOid": "abc",
            "commits": {"nodes": [{"commit": {"oid": "abc", "committedDate": "2026-01-02T00:00:00Z",
                "statusCheckRollup": {"state": "FAILURE"}}}]},
            "timelineItems": {"nodes": [{"id": "RRE_1", "createdAt": "2026-01-01T01:00:00Z",
                "actor": {"login": "alice"}, "requestedReviewer": {"__typename": "Team", "slug": "core"}}]},
            "reviews": {"nodes": [{"id": "PRR_1", "databaseId": 9, "author": {"login": "me"},
                "state": "PENDING", "submittedAt": null, "createdAt": "2026-01-03T00:00:00Z",
                "commit": {"oid": "abc"}, "body": ""}]},
            "comments": {"nodes": [{"id": "IC_1", "databaseId": 10, "author": null, "body": "hi",
                "createdAt": "2026-01-02T00:00:00Z"}, {"id": "IC_2", "databaseId": 12,
                "author": {"login": "codecov", "__typename": "Bot"}, "body": "report",
                "createdAt": "2026-01-02T00:00:00Z"}]},
            "reviewThreads": {"nodes": [{"id": "PRRT_1", "isResolved": false, "comments": {"nodes": [{
                "id": "PRRC_1", "databaseId": 11, "author": {"login": "me"}, "body": "nit",
                "createdAt": "2026-01-03T00:00:00Z", "path": "a.rs", "line": null, "originalLine": 4,
                "replyTo": null, "pullRequestReview": {"databaseId": 9}}]}}]}
        });
        let (pr, items) = convert("github.com", serde_json::from_value(node).unwrap());
        assert_eq!((pr.repo.as_str(), pr.ci.as_deref()), ("o/r", Some("FAILURE")));
        let kinds: Vec<&str> = items.iter().map(|i| i.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["requested", "review", "comment", "comment", "review_comment", "head"]
        );
        assert_eq!(items[0].extra["team"], true);
        assert_eq!(items[2].author, "ghost");
        assert_eq!(items[3].author, "codecov[bot]");
        assert_eq!(
            items[4].line,
            Some(4),
            "falls back to the original line on outdated comments"
        );
        assert_eq!(items[4].extra_str("state"), Some("PENDING"));
    }
}
