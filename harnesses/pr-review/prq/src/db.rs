use std::collections::HashMap;
use std::path::Path;

use anyhow::{Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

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
CREATE TABLE IF NOT EXISTS jobs (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL REFERENCES tasks(id),
    kind        TEXT NOT NULL,
    status      TEXT NOT NULL,
    head_sha    TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    started_at  TEXT,
    finished_at TEXT,
    pid         INTEGER,
    cost_usd    REAL,
    session_id  TEXT,
    clone_dir   TEXT,
    error       TEXT,
    output      TEXT
);
CREATE TABLE IF NOT EXISTS findings (
    id              INTEGER PRIMARY KEY,
    job_id          INTEGER NOT NULL REFERENCES jobs(id),
    task_id         INTEGER NOT NULL REFERENCES tasks(id),
    n               INTEGER NOT NULL,
    severity        TEXT NOT NULL,
    label           TEXT NOT NULL,
    confidence      INTEGER NOT NULL,
    path            TEXT NOT NULL,
    line            INTEGER NOT NULL,
    claim           TEXT NOT NULL,
    detail          TEXT NOT NULL,
    comment         TEXT NOT NULL,
    post            INTEGER NOT NULL,
    edited          TEXT,
    reason          TEXT,
    sent_review_id  INTEGER,
    sent_comment_id INTEGER,
    sent_body       TEXT,
    sent_at         TEXT,
    outcome         TEXT,
    reply_to        TEXT,
    patch           TEXT
);
";

/// For commands that only read (`prq list`, `stats`, `decisions`): SQLite refuses any write on
/// it. It neither creates nor migrates the database; the service does.
pub fn open_read_only(path: &Path) -> Result<Connection> {
    if !path.exists() {
        bail!("no queue yet: the service makes it on its first sync (prq start)");
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(path)?;
    // WAL lets the TUI read while the watcher writes from another thread or process.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    migrate(&conn)?;
    Ok(conn)
}

/// Columns added after a table was first created; `CREATE TABLE IF NOT EXISTS` doesn't add them.
fn migrate(conn: &Connection) -> Result<()> {
    for (table, column, kind) in [("findings", "reply_to", "TEXT"), ("findings", "patch", "TEXT")] {
        let has: bool = conn.query_row(
            &format!("SELECT count(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
            [column],
            |r| r.get(0),
        )?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
        }
    }
    Ok(())
}

/// What GitHub says about a PR. The rest of `Task` is local state.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
#[derive(Debug, Serialize, Deserialize)]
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

pub fn delete_meta(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    Ok(())
}

/// Everything the queue shows, as one value the service can send to the TUI.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Data {
    pub tasks: Vec<Task>,
    /// By task id.
    pub items: HashMap<i64, Vec<Item>>,
    /// By task id.
    pub jobs: HashMap<i64, Vec<Job>>,
    /// By job id.
    pub findings: HashMap<i64, Vec<Finding>>,
    pub meta: HashMap<String, String>,
}

pub fn data(conn: &Connection) -> Result<Data> {
    let mut stmt = conn.prepare("SELECT key, value FROM meta")?;
    let meta = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Data {
        tasks: tasks(conn)?,
        items: items(conn)?,
        jobs: jobs(conn)?,
        findings: findings(conn)?,
        meta,
    })
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// One agent run on a task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Job {
    pub id: i64,
    pub task_id: i64,
    /// review | re-review
    pub kind: String,
    /// queued | running | done | failed
    pub status: String,
    /// The PR head the agent read; a draft is stale once the PR moves past it.
    pub head_sha: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub pid: Option<i64>,
    pub cost_usd: Option<f64>,
    pub session_id: Option<String>,
    pub clone_dir: Option<String>,
    pub error: Option<String>,
    /// The agent's structured output (see `jobs::REVIEW_SCHEMA`).
    pub output: Option<serde_json::Value>,
}

const JOB_COLS: &str = "id, task_id, kind, status, head_sha, created_at, started_at, finished_at, pid,
    cost_usd, session_id, clone_dir, error, output";

fn job_from_row(r: &rusqlite::Row) -> rusqlite::Result<Job> {
    let output: Option<String> = r.get(13)?;
    Ok(Job {
        id: r.get(0)?,
        task_id: r.get(1)?,
        kind: r.get(2)?,
        status: r.get(3)?,
        head_sha: r.get(4)?,
        created_at: r.get(5)?,
        started_at: r.get(6)?,
        finished_at: r.get(7)?,
        pid: r.get(8)?,
        cost_usd: r.get(9)?,
        session_id: r.get(10)?,
        clone_dir: r.get(11)?,
        error: r.get(12)?,
        output: output.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

pub fn create_job(conn: &Connection, task_id: i64, kind: &str, head_sha: &str, now: &str) -> Result<i64> {
    conn.execute(
        "INSERT INTO jobs (task_id, kind, status, head_sha, created_at) VALUES (?1, ?2, 'queued', ?3, ?4)",
        params![task_id, kind, head_sha, now],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn job(conn: &Connection, id: i64) -> Result<Job> {
    Ok(conn.query_row(
        &format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"),
        [id],
        job_from_row,
    )?)
}

/// Every job, oldest first, grouped by task.
pub fn jobs(conn: &Connection) -> Result<HashMap<i64, Vec<Job>>> {
    let mut stmt = conn.prepare(&format!("SELECT {JOB_COLS} FROM jobs ORDER BY id"))?;
    let mut out: HashMap<i64, Vec<Job>> = HashMap::new();
    for job in stmt.query_map([], job_from_row)? {
        let job = job?;
        out.entry(job.task_id).or_default().push(job);
    }
    Ok(out)
}

/// `pid` is the process that will record the result, so a dead pid means nobody will.
pub fn job_started(conn: &Connection, id: i64, pid: u32, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE jobs SET status = 'running', pid = ?2, started_at = ?3 WHERE id = ?1",
        params![id, pid, now],
    )?;
    Ok(())
}

/// The commit the agent reviews (the PR's head when the job started) and where.
pub fn job_checked_out(conn: &Connection, id: i64, head_sha: &str, clone_dir: &str) -> Result<()> {
    conn.execute(
        "UPDATE jobs SET head_sha = ?2, clone_dir = ?3 WHERE id = ?1",
        params![id, head_sha, clone_dir],
    )?;
    Ok(())
}

/// Records how a job ended, unless it has already ended. Returns false if it had.
pub fn job_finished(conn: &Connection, job: &Job, now: &str) -> Result<bool> {
    let n = conn.execute(
        "UPDATE jobs SET status = ?2, cost_usd = ?3, session_id = ?4, error = ?5, output = ?6, finished_at = ?7
         WHERE id = ?1 AND status IN ('queued', 'running')",
        params![
            job.id,
            job.status,
            job.cost_usd,
            job.session_id,
            job.error,
            job.output.as_ref().map(|o| o.to_string()),
            now
        ],
    )?;
    Ok(n == 1)
}

/// One comment the agent drafted, and everything that happened to it since.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub id: i64,
    pub job_id: i64,
    pub task_id: i64,
    pub n: i64,
    pub severity: String,
    pub label: String,
    pub confidence: i64,
    /// Empty when the finding isn't about one line.
    pub path: String,
    pub line: i64,
    pub claim: String,
    pub detail: String,
    pub comment: String,
    /// Checked to be sent.
    pub post: bool,
    pub edited: Option<String>,
    /// wrong | intentional | not now | taste
    pub reason: Option<String>,
    pub sent_review_id: Option<i64>,
    pub sent_comment_id: Option<i64>,
    pub sent_body: Option<String>,
    pub sent_at: Option<String>,
    /// What you did with it on GitHub before submitting: kept | edited | deleted
    pub outcome: Option<String>,
    /// For a reply on your own PR: the node id of the comment it answers.
    pub reply_to: Option<String>,
    /// For a reply: the fix it promises, as a unified diff against the job's head.
    pub patch: Option<String>,
}

impl Job {
    /// Queued or running.
    pub fn active(&self) -> bool {
        self.status == "queued" || self.status == "running"
    }
}

impl Finding {
    /// The text that gets posted: your edit if you made one.
    pub fn body(&self) -> &str {
        self.edited.as_deref().unwrap_or(&self.comment)
    }
}

const FINDING_COLS: &str = "id, job_id, task_id, n, severity, label, confidence, path, line, claim, detail,
    comment, post, edited, reason, sent_review_id, sent_comment_id, sent_body, sent_at, outcome, reply_to, patch";

fn finding_from_row(r: &rusqlite::Row) -> rusqlite::Result<Finding> {
    Ok(Finding {
        id: r.get(0)?,
        job_id: r.get(1)?,
        task_id: r.get(2)?,
        n: r.get(3)?,
        severity: r.get(4)?,
        label: r.get(5)?,
        confidence: r.get(6)?,
        path: r.get(7)?,
        line: r.get(8)?,
        claim: r.get(9)?,
        detail: r.get(10)?,
        comment: r.get(11)?,
        post: r.get(12)?,
        edited: r.get(13)?,
        reason: r.get(14)?,
        sent_review_id: r.get(15)?,
        sent_comment_id: r.get(16)?,
        sent_body: r.get(17)?,
        sent_at: r.get(18)?,
        outcome: r.get(19)?,
        reply_to: r.get(20)?,
        patch: r.get(21)?,
    })
}

pub fn insert_finding(conn: &Connection, f: &Finding) -> Result<i64> {
    conn.execute(
        "INSERT INTO findings (job_id, task_id, n, severity, label, confidence, path, line, claim, detail,
            comment, post, reply_to, patch) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            f.job_id,
            f.task_id,
            f.n,
            f.severity,
            f.label,
            f.confidence,
            f.path,
            f.line,
            f.claim,
            f.detail,
            f.comment,
            f.post,
            f.reply_to,
            f.patch
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Every finding, in order, grouped by job.
pub fn findings(conn: &Connection) -> Result<HashMap<i64, Vec<Finding>>> {
    let mut stmt = conn.prepare(&format!("SELECT {FINDING_COLS} FROM findings ORDER BY job_id, n"))?;
    let mut out: HashMap<i64, Vec<Finding>> = HashMap::new();
    for f in stmt.query_map([], finding_from_row)? {
        let f = f?;
        out.entry(f.job_id).or_default().push(f);
    }
    Ok(out)
}

pub fn job_findings(conn: &Connection, job_id: i64) -> Result<Vec<Finding>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {FINDING_COLS} FROM findings WHERE job_id = ?1 ORDER BY n"
    ))?;
    let rows = stmt.query_map([job_id], finding_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Saves your choices on a finding: whether to send it, your edit, and why you skipped it. A
/// finding already sent is on GitHub, where you change it instead.
pub fn update_choice(conn: &Connection, f: &Finding) -> Result<()> {
    let n = conn.execute(
        "UPDATE findings SET post = ?2, edited = ?3, reason = ?4 WHERE id = ?1 AND sent_at IS NULL",
        params![f.id, f.post, f.edited, f.reason],
    )?;
    if n == 0 {
        bail!("already sent; change it on GitHub");
    }
    Ok(())
}

/// Saves what sending, and reading back, learned about a finding on GitHub. Separate from
/// `update_choice` so neither overwrites the other's columns with a stale copy.
pub fn update_sent(conn: &Connection, f: &Finding) -> Result<()> {
    conn.execute(
        "UPDATE findings SET sent_review_id = ?2, sent_comment_id = ?3, sent_body = ?4, sent_at = ?5,
            outcome = ?6 WHERE id = ?1",
        params![
            f.id,
            f.sent_review_id,
            f.sent_comment_id,
            f.sent_body,
            f.sent_at,
            f.outcome
        ],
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
    fn jobs_and_findings_round_trip() {
        let conn = memory();
        let task = upsert_task(&conn, &pr(1), "reviewer", true, "t0").unwrap();
        let id = create_job(&conn, task, "review", "sha1", "t1").unwrap();
        job_started(&conn, id, 42, "t2").unwrap();
        job_checked_out(&conn, id, "sha2", "/c").unwrap();
        let mut job = job(&conn, id).unwrap();
        assert_eq!(
            (job.status.as_str(), job.pid, job.head_sha.as_str()),
            ("running", Some(42), "sha2")
        );

        job.status = "done".into();
        job.cost_usd = Some(1.5);
        job.output = Some(serde_json::json!({"verdict": {"kind": "looks good"}}));
        assert!(job_finished(&conn, &job, "t3").unwrap());
        assert!(!job_finished(&conn, &job, "t4").unwrap(), "a job ends once");
        let f = Finding {
            job_id: id,
            task_id: task,
            n: 1,
            path: "a.rs".into(),
            comment: "c".into(),
            post: true,
            ..Finding::default()
        };
        let fid = insert_finding(&conn, &f).unwrap();
        let mut got = job_findings(&conn, id).unwrap().remove(0);
        assert_eq!(got, Finding { id: fid, ..f });

        got.edited = Some("mine".into());
        update_choice(&conn, &got).unwrap();
        got.sent_comment_id = Some(9);
        got.sent_at = Some("2026-01-01T00:00:00Z".into());
        update_sent(&conn, &got).unwrap();
        assert_eq!(findings(&conn).unwrap()[&id], [got.clone()]);
        assert_eq!(got.body(), "mine");
        // Sending and choosing write their own columns, so a stale copy can't undo the other.
        let stale = Finding {
            sent_at: None,
            sent_comment_id: None,
            ..got.clone()
        };
        assert!(update_choice(&conn, &stale).is_err(), "it's sent: change it on GitHub");
        assert_eq!(findings(&conn).unwrap()[&id], [got.clone()]);
        let all = jobs(&conn).unwrap();
        assert_eq!(all[&task][0].output.as_ref().unwrap()["verdict"]["kind"], "looks good");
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

    #[test]
    fn read_only_reads_while_the_service_writes() {
        let dir = std::env::temp_dir().join(format!("prq-ro-{}", std::process::id()));
        let path = dir.join("prq.db");
        let service = open(&path).unwrap();
        upsert_task(&service, &pr(1), "reviewer", true, "t0").unwrap();
        let reader = open_read_only(&path).unwrap();
        assert_eq!(data(&reader).unwrap().tasks.len(), 1);
        assert!(set_meta(&reader, "k", "v").is_err(), "the reader can't write");
        upsert_task(&service, &pr(2), "reviewer", true, "t0").unwrap();
        assert_eq!(data(&reader).unwrap().tasks.len(), 2, "it sees the service's writes");
        drop((service, reader));
        let stopped = open_read_only(&path).unwrap();
        assert_eq!(data(&stopped).unwrap().tasks.len(), 2, "and with the service stopped");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
