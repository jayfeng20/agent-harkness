use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// Tables are only ever added with `IF NOT EXISTS`; changing a column needs a migration.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS tasks (
    id              INTEGER PRIMARY KEY,
    host            TEXT NOT NULL,
    repo            TEXT NOT NULL,
    number          INTEGER NOT NULL,
    node_id         TEXT NOT NULL,
    title           TEXT NOT NULL,
    url             TEXT NOT NULL,
    author          TEXT NOT NULL,
    state           TEXT NOT NULL,
    is_draft        INTEGER NOT NULL,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    head_sha        TEXT NOT NULL,
    head_at         TEXT,
    base_ref        TEXT NOT NULL,
    additions       INTEGER NOT NULL,
    deletions       INTEGER NOT NULL,
    changed_files   INTEGER NOT NULL,
    ci              TEXT,
    review_decision TEXT,
    role            TEXT NOT NULL,
    requested       INTEGER NOT NULL,
    rank            REAL NOT NULL,
    done_at         TEXT,
    snooze_until    TEXT,
    seen_at         TEXT,
    first_seen      TEXT NOT NULL,
    UNIQUE (host, repo, number)
);
CREATE TABLE IF NOT EXISTS items (
    id      INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    gh_id   TEXT NOT NULL,
    kind    TEXT NOT NULL,
    author  TEXT NOT NULL,
    at      TEXT NOT NULL,
    body    TEXT NOT NULL,
    path    TEXT,
    line    INTEGER,
    ref_id  INTEGER,
    extra   TEXT NOT NULL,
    UNIQUE (task_id, gh_id)
);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(path)?;
    // WAL lets the TUI read while the watcher writes from another thread or process.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

/// What GitHub says about a PR. The rest of `Task` is local state.
#[derive(Debug, Clone, Default)]
pub struct Pr {
    pub host: String,
    pub repo: String,
    pub number: i64,
    pub node_id: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub state: String,
    pub is_draft: bool,
    pub created_at: String,
    pub updated_at: String,
    pub head_sha: String,
    pub head_at: Option<String>,
    pub base_ref: String,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    pub ci: Option<String>,
    pub review_decision: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Task {
    pub id: i64,
    pub pr: Pr,
    pub role: String,
    /// Currently in GitHub's review-requested search for the viewer (directly or via a team).
    pub requested: bool,
    pub rank: f64,
    pub done_at: Option<String>,
    pub snooze_until: Option<String>,
    pub seen_at: Option<String>,
    pub first_seen: String,
}

impl Task {
    pub fn key(&self) -> String {
        format!("{}#{}", self.pr.repo, self.pr.number)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub gh_id: String,
    /// requested | review | comment | review_comment | head
    pub kind: String,
    pub author: String,
    pub at: String,
    pub body: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// GitHub's numeric id, needed by the REST API (replies, review comments).
    pub ref_id: Option<i64>,
    /// Kind-specific JSON: `{"reviewer", "team"}`, `{"state", "commit"}`, `{"reply_to"}`.
    pub extra: serde_json::Value,
}

impl Item {
    pub fn extra_str(&self, key: &str) -> Option<&str> {
        self.extra.get(key).and_then(|v| v.as_str())
    }
}

const TASK_COLS: &str = "id, host, repo, number, node_id, title, url, author, state, is_draft,
    created_at, updated_at, head_sha, head_at, base_ref, additions, deletions, changed_files, ci,
    review_decision, role, requested, rank, done_at, snooze_until, seen_at, first_seen";

fn task_from_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        pr: Pr {
            host: r.get(1)?,
            repo: r.get(2)?,
            number: r.get(3)?,
            node_id: r.get(4)?,
            title: r.get(5)?,
            url: r.get(6)?,
            author: r.get(7)?,
            state: r.get(8)?,
            is_draft: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
            head_sha: r.get(12)?,
            head_at: r.get(13)?,
            base_ref: r.get(14)?,
            additions: r.get(15)?,
            deletions: r.get(16)?,
            changed_files: r.get(17)?,
            ci: r.get(18)?,
            review_decision: r.get(19)?,
        },
        role: r.get(20)?,
        requested: r.get(21)?,
        rank: r.get(22)?,
        done_at: r.get(23)?,
        snooze_until: r.get(24)?,
        seen_at: r.get(25)?,
        first_seen: r.get(26)?,
    })
}

pub fn tasks(conn: &Connection) -> Result<Vec<Task>> {
    let mut stmt = conn.prepare(&format!("SELECT {TASK_COLS} FROM tasks ORDER BY rank"))?;
    let rows = stmt.query_map([], task_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
pub fn task(conn: &Connection, id: i64) -> Result<Option<Task>> {
    let sql = format!("SELECT {TASK_COLS} FROM tasks WHERE id = ?1");
    Ok(conn.query_row(&sql, [id], task_from_row).optional()?)
}

pub fn task_by_key(conn: &Connection, host: &str, repo: &str, number: i64) -> Result<Option<Task>> {
    let sql = format!("SELECT {TASK_COLS} FROM tasks WHERE host = ?1 AND repo = ?2 AND number = ?3");
    Ok(conn
        .query_row(&sql, params![host, repo, number], task_from_row)
        .optional()?)
}

/// Inserts or refreshes the task for this PR; one task per host + repo + number, however
/// many times it's synced. New tasks go to the top of the list.
pub fn upsert_task(conn: &Connection, pr: &Pr, role: &str, requested: bool, now: &str) -> Result<i64> {
    let top: f64 = conn.query_row("SELECT COALESCE(MIN(rank), 1.0) FROM tasks", [], |r| r.get(0))?;
    conn.execute(
        "INSERT INTO tasks (host, repo, number, node_id, title, url, author, state, is_draft,
            created_at, updated_at, head_sha, head_at, base_ref, additions, deletions,
            changed_files, ci, review_decision, role, requested, rank, first_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, ?20, ?21, ?22, ?23)
         ON CONFLICT (host, repo, number) DO UPDATE SET
            node_id = excluded.node_id, title = excluded.title, url = excluded.url,
            author = excluded.author, state = excluded.state, is_draft = excluded.is_draft,
            updated_at = excluded.updated_at, head_sha = excluded.head_sha,
            head_at = excluded.head_at, base_ref = excluded.base_ref,
            additions = excluded.additions, deletions = excluded.deletions,
            changed_files = excluded.changed_files, ci = excluded.ci,
            review_decision = excluded.review_decision, role = excluded.role,
            requested = excluded.requested",
        params![
            pr.host,
            pr.repo,
            pr.number,
            pr.node_id,
            pr.title,
            pr.url,
            pr.author,
            pr.state,
            pr.is_draft,
            pr.created_at,
            pr.updated_at,
            pr.head_sha,
            pr.head_at,
            pr.base_ref,
            pr.additions,
            pr.deletions,
            pr.changed_files,
            pr.ci,
            pr.review_decision,
            role,
            requested,
            top - 1.0,
            now
        ],
    )?;
    Ok(conn.query_row(
        "SELECT id FROM tasks WHERE host = ?1 AND repo = ?2 AND number = ?3",
        params![pr.host, pr.repo, pr.number],
        |r| r.get(0),
    )?)
}

pub fn items(conn: &Connection) -> Result<HashMap<i64, Vec<Item>>> {
    let mut stmt = conn.prepare(
        "SELECT task_id, gh_id, kind, author, at, body, path, line, ref_id, extra
         FROM items ORDER BY at, id",
    )?;
    let mut out: HashMap<i64, Vec<Item>> = HashMap::new();
    let rows = stmt.query_map([], |r| {
        let extra: String = r.get(9)?;
        Ok((
            r.get::<_, i64>(0)?,
            Item {
                gh_id: r.get(1)?,
                kind: r.get(2)?,
                author: r.get(3)?,
                at: r.get(4)?,
                body: r.get(5)?,
                path: r.get(6)?,
                line: r.get(7)?,
                ref_id: r.get(8)?,
                extra: serde_json::from_str(&extra).unwrap_or_default(),
            },
        ))
    })?;
    for row in rows {
        let (task_id, item) = row?;
        out.entry(task_id).or_default().push(item);
    }
    Ok(out)
}

/// Idempotent by GitHub id: re-syncing updates edited bodies and review states in place.
pub fn upsert_item(conn: &Connection, task_id: i64, item: &Item) -> Result<()> {
    conn.execute(
        "INSERT INTO items (task_id, gh_id, kind, author, at, body, path, line, ref_id, extra)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT (task_id, gh_id) DO UPDATE SET
            at = excluded.at, body = excluded.body, path = excluded.path, line = excluded.line,
            extra = excluded.extra",
        params![
            task_id,
            item.gh_id,
            item.kind,
            item.author,
            item.at,
            item.body,
            item.path,
            item.line,
            item.ref_id,
            item.extra.to_string()
        ],
    )?;
    Ok(())
}

/// A discarded pending review and its comments simply vanish from GitHub; drop our copies too.
pub fn drop_vanished_pending(conn: &Connection, task_id: i64, seen: &[String]) -> Result<()> {
    let mut stmt =
        conn.prepare("SELECT gh_id FROM items WHERE task_id = ?1 AND json_extract(extra, '$.state') = 'PENDING'")?;
    let pending: Vec<String> = stmt
        .query_map([task_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for gh_id in pending.iter().filter(|id| !seen.contains(id)) {
        conn.execute(
            "DELETE FROM items WHERE task_id = ?1 AND gh_id = ?2",
            params![task_id, gh_id],
        )?;
    }
    Ok(())
}

/// Local-only fields the user changes from the TUI.
pub enum Field {
    Rank(f64),
    DoneAt(Option<String>),
    SnoozeUntil(Option<String>),
    SeenAt(Option<String>),
}

pub fn set(conn: &Connection, task_id: i64, field: &Field) -> Result<()> {
    match field {
        Field::Rank(v) => conn.execute("UPDATE tasks SET rank = ?1 WHERE id = ?2", params![v, task_id]),
        Field::DoneAt(v) => conn.execute("UPDATE tasks SET done_at = ?1 WHERE id = ?2", params![v, task_id]),
        Field::SnoozeUntil(v) => conn.execute("UPDATE tasks SET snooze_until = ?1 WHERE id = ?2", params![v, task_id]),
        Field::SeenAt(v) => conn.execute("UPDATE tasks SET seen_at = ?1 WHERE id = ?2", params![v, task_id]),
    }?;
    Ok(())
}

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
pub fn memory() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(number: i64) -> Pr {
        Pr {
            host: "github.com".into(),
            repo: "o/r".into(),
            number,
            title: "t".into(),
            ..Pr::default()
        }
    }

    #[test]
    fn one_task_per_pr_and_new_ones_go_on_top() {
        let conn = memory();
        let a = upsert_task(&conn, &pr(1), "reviewer", true, "2026-01-01T00:00:00Z").unwrap();
        let b = upsert_task(&conn, &pr(2), "reviewer", true, "2026-01-01T00:00:00Z").unwrap();
        set(&conn, a, &Field::DoneAt(Some("x".into()))).unwrap();
        let again = upsert_task(
            &conn,
            &Pr {
                title: "renamed".into(),
                ..pr(1)
            },
            "author",
            false,
            "later",
        )
        .unwrap();
        assert_eq!(a, again);
        let all = tasks(&conn).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, b, "newest first");
        let t = task(&conn, a).unwrap().unwrap();
        assert_eq!((t.pr.title.as_str(), t.role.as_str()), ("renamed", "author"));
        assert_eq!(t.done_at.as_deref(), Some("x"), "local state survives a sync");
        assert_eq!(t.first_seen, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn items_are_idempotent_and_vanished_pending_reviews_are_dropped() {
        let conn = memory();
        let id = upsert_task(&conn, &pr(1), "reviewer", true, "now").unwrap();
        let pending = Item {
            gh_id: "R1".into(),
            kind: "review".into(),
            extra: serde_json::json!({"state": "PENDING"}),
            ..Item::default()
        };
        let comment = Item {
            gh_id: "C1".into(),
            kind: "comment".into(),
            body: "v1".into(),
            ..Item::default()
        };
        upsert_item(&conn, id, &pending).unwrap();
        upsert_item(&conn, id, &comment).unwrap();
        upsert_item(
            &conn,
            id,
            &Item {
                body: "v2".into(),
                ..comment.clone()
            },
        )
        .unwrap();
        drop_vanished_pending(&conn, id, &["C1".into()]).unwrap();
        let got = &items(&conn).unwrap()[&id];
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].body, "v2");
    }
}
