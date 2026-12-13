//! Runs the review skills headlessly with Claude Code and stores what they drafted: a review of
//! someone else's PR (`/review-pr`), or replies to the reviews of yours (`/respond-to-review`).
//!
//! A job gets a checkout of the PR and tools that read, and nothing that posts. Sending is a
//! separate step the user confirms (`send.rs`). The tool list is a guard, not a sandbox: it also
//! leaves out commands whose options can run programs or write files (see `ALLOWED_TOOLS`), and
//! reading is limited to the folders the job needs (`readable_dirs`).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::config::{self, Config};
use crate::db::{self, Finding, Item, Job, Task};
use crate::github;
use crate::stats;
use crate::status::Facts;
use crate::util::{fmt_ts, now};

/// What `/review-pr` must return; mirrors the sections of its `verify-findings.md`.
pub const REVIEW_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "explanation": {"type": "string", "description": "The explain reviewer's report, in full, as Markdown"},
    "verdict": {
      "type": "object",
      "properties": {
        "kind": {"type": "string", "enum": ["looks good", "minor comments", "needs changes", "needs discussion"]},
        "why": {"type": "string"},
        "confidence": {"type": "integer"}
      },
      "required": ["kind", "why", "confidence"]
    },
    "findings": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "severity": {"type": "string", "enum": ["critical", "bug", "performance", "test", "style", "question"]},
          "label": {"type": "string", "enum": ["blocking", "non-blocking"]},
          "confidence": {"type": "integer"},
          "path": {"type": "string", "description": "File path in the PR, or empty if not about one line"},
          "line": {"type": "integer", "description": "Line in the PR's version of the file, or 0"},
          "claim": {"type": "string"},
          "detail": {"type": "string"},
          "comment": {"type": "string", "description": "Ready to post to the author, with a Conventional Comments label"}
        },
        "required": ["severity", "label", "confidence", "path", "line", "claim", "detail", "comment"]
      }
    },
    "check_yourself": {"type": "array", "items": {"type": "string"}},
    "ask_author": {"type": "array", "items": {"type": "string"}},
    "nits": {"type": "array", "items": {"type": "string"}},
    "done_well": {"type": "array", "items": {"type": "string"}},
    "filtered_out": {"type": "string"}
  },
  "required": ["explanation", "verdict", "findings", "check_yourself", "ask_author", "nits", "done_well", "filtered_out"]
}"#;

/// What `/respond-to-review` must return; mirrors its "Present" section.
pub const REPLY_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "summary": {"type": "string", "description": "What the comments ask for overall, and how many need a fix, a reply, nothing, or the user's call"},
    "replies": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "comment_id": {"type": "string", "description": "The id of the comment answered, from the comments file"},
          "author": {"type": "string"},
          "quote": {"type": "string", "description": "The point, quoted briefly"},
          "path": {"type": "string", "description": "File the point is about, or empty"},
          "line": {"type": "integer", "description": "Line in the PR's version of the file, or 0"},
          "decision": {"type": "string", "enum": ["fix", "reply", "no reply", "ask you"]},
          "reply": {"type": "string", "description": "Ready to post, as the user; empty for no reply and ask you"},
          "note": {"type": "string", "description": "For no reply: why nothing is needed (for a 'fixed', what you checked); otherwise empty"},
          "patch": {"type": "string", "description": "For fix: a unified diff against <head> that git apply accepts; otherwise empty"}
        },
        "required": ["comment_id", "author", "quote", "path", "line", "decision", "reply", "note", "patch"]
      }
    },
    "questions_for_you": {"type": "array", "items": {"type": "string"}}
  },
  "required": ["summary", "replies", "questions_for_you"]
}"#;

/// Tools that only read. Left out because their options can run programs, write or post:
/// `git grep` (`-O<cmd>` runs a command, in spellings no pattern can list: `-nOsh`, `--open=`),
/// `git fetch` (`--upload-pack`), `git remote` (`add`, `set-url`) and `gh api` (`-f` makes it a
/// POST). Instead, prq fetches the PR itself, checks its head out for Read, Grep and Glob,
/// and writes the PR's comments to a file.
///
/// Read, Grep and Glob aren't listed on purpose: listed, they read any file you can, such as a
/// shell profile with keys in it; unlisted, Claude Code allows them only in the working folder
/// and the `--add-dir` folders (`readable_dirs`). It limits git's paths the same way.
const ALLOWED_TOOLS: &[&str] = &[
    "Agent",
    "Bash(gh pr view *)",
    "Bash(gh pr diff *)",
    "Bash(gh pr checks *)",
    "Bash(gh issue view *)",
    "Bash(git diff *)",
    "Bash(git show *)",
    "Bash(git log *)",
    "Bash(git rev-parse *)",
    "Bash(git ls-files *)",
    "Bash(git merge-base *)",
    "Bash(git remote -v)",
];

/// `--output=<file>` makes `git diff`, `git log` and `git show` write anywhere.
const DENIED_TOOLS: &[&str] = &[
    "Write",
    "Edit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Bash(git * --output*)",
];

/// What the agent may read besides the clone it runs in: the job's folder (the PR's checkout, the
/// comments file), the skill's own files, and your review rules. Claude Code checks a symlink and
/// its target both, and skills are usually linked from a clone of this repo, so a linked folder
/// goes in under both paths.
fn readable_dirs(job_dir: &Path, skill: &str) -> Vec<PathBuf> {
    let wanted = [
        job_dir.to_path_buf(),
        config::home().join(".claude/skills").join(skill),
        config::config_dir().join("rules"),
    ];
    let mut dirs = vec![];
    for d in wanted.into_iter().filter(|d| d.exists()) {
        if let Ok(real) = d.canonicalize()
            && real != d
        {
            dirs.push(real);
        }
        dirs.push(d);
    }
    dirs
}

pub fn job_dir(id: i64) -> PathBuf {
    config::data_dir().join("jobs").join(id.to_string())
}

/// Queues a job on the PR's current head. `kind` is review, re-review or reply (`Facts::job_kind`).
/// Queues a job unless one is already queued or running for the task; `None` if one is. The
/// check and the insert are one write transaction, so the service's auto-run and your `a` can't
/// both start one.
pub fn enqueue(conn: &Connection, task: &Task, kind: &str) -> Result<Option<i64>> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let busy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM jobs WHERE task_id = ?1 AND status IN ('queued', 'running'))",
        [task.id],
        |r| r.get(0),
    )?;
    if busy {
        return Ok(None);
    }
    let id = db::create_job(&tx, task.id, kind, &task.pr.head_sha, &fmt_ts(now()))?;
    tx.commit()?;
    Ok(Some(id))
}

/// Runs a queued job in its own process, so it outlives the TUI and the terminal it runs in.
pub fn spawn(job_id: i64) -> Result<()> {
    use std::os::unix::process::CommandExt;
    Command::new(std::env::current_exe()?)
        .args(["run-job", &job_id.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own process group, so closing the terminal (SIGHUP) doesn't kill it.
        .process_group(0)
        .spawn()
        .context("starting the job")?;
    Ok(())
}

/// Where to review `repo`: a clone named in `[clones]`, else one prq keeps under the data
/// folder. That one is a full clone: in a partial one (`--filter=blob:none`), history-wide commands
/// like `git log -S` download file contents one at a time and take many minutes.
pub fn clone_dir(cfg: &Config, host: &str, repo: &str) -> Result<PathBuf> {
    if let Some(dir) = cfg.clones.get(repo) {
        let dir = dir
            .strip_prefix("~/")
            .map(|d| config::home().join(d))
            .unwrap_or_else(|| PathBuf::from(dir));
        if !dir.join(".git").exists() {
            bail!(
                "[clones] says {repo} is at {}, but that isn't a git clone",
                dir.display()
            );
        }
        return Ok(dir);
    }
    let dir = config::data_dir().join("clones").join(host).join(repo);
    if !dir.join(".git").exists() {
        std::fs::create_dir_all(dir.parent().unwrap())?;
        let out = Command::new("gh")
            .args([
                "repo",
                "clone",
                &format!("{host}/{repo}"),
                &dir.to_string_lossy(),
                "--",
                "-q",
            ])
            .output()
            .context("running gh repo clone")?;
        if !out.status.success() {
            bail!(
                "gh repo clone {host}/{repo}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    Ok(dir)
}

/// Personal review rules for a repo, kept outside the public repo (see `/learn-rules`).
pub fn rules_path(repo: &str) -> PathBuf {
    config::config_dir().join("rules").join(format!("{repo}.md"))
}

/// What prq prepared before the agent starts.
struct Prepared {
    clone: PathBuf,
    /// `<remote>/<base branch>`, freshly fetched.
    base: String,
    /// The PR's head when the job started; the agent reviews exactly this commit.
    head: String,
    tree: Checkout,
}

fn prompt(
    task: &Task,
    job: &Job,
    p: &Prepared,
    dir: &Path,
    history: Option<&Path>,
    last_review_commit: Option<&str>,
    me: &str,
) -> String {
    let mut notes = vec![
        format!("local clone: {}", p.clone.display()),
        format!(
            "prq already fetched the PR, so don't fetch: <base> is {} and <head> is {}",
            p.base, p.head
        ),
        format!(
            "a checkout of <head> is at {}: read and search the PR's code there with Read, Grep and Glob, \
             since git grep isn't available",
            p.tree.dir.display()
        ),
        format!(
            "the PR's existing comments are in {}, so don't fetch them with gh api",
            dir.join("comments.json").display()
        ),
    ];
    if let Some(h) = history {
        notes.push(format!(
            "earlier drafts on this PR, and what I did with each, are in {}",
            h.display()
        ));
    }
    if job.kind == "reply" {
        let who = if task.pr.author == me {
            "the PR's author"
        } else {
            "not the PR's author"
        };
        notes.push(format!(
            "I'm {me}, {who}; each comment in the file has its id, its thread and whether that's \
             resolved, and the ones waiting for my answer are marked to_answer"
        ));
        return format!("/respond-to-review {} ({})", task.pr.url, notes.join("; "));
    }
    let rules = rules_path(&task.pr.repo);
    if rules.exists() {
        notes.push(format!(
            "apply my personal review rules for this repo too: {}",
            rules.display()
        ));
    }
    if let (Some(sha), "re-review") = (last_review_commit, job.kind.as_str()) {
        notes.push(format!(
            "this is a re-review: I last reviewed at commit {sha}, so focus on what changed since \
             (git diff {sha}...{}) and on whether my earlier comments were addressed",
            p.head
        ));
    }
    format!("/review-pr {} ({})", task.pr.url, notes.join("; "))
}

/// Runs git in `dir` for prq's own housekeeping.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        // The clone may be the user's own: their hooks and LFS downloads have no business here.
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The remote in `clone` that points at `host/repo`, whether by HTTPS or SSH.
fn remote_for(clone: &Path, host: &str, repo: &str) -> Result<String> {
    let want = format!("{host}/{repo}").to_lowercase();
    git(clone, &["remote", "-v"])?
        .lines()
        .find_map(|l| {
            let mut parts = l.split_whitespace();
            let (name, url) = (parts.next()?, parts.next()?);
            let url = url.trim_end_matches(".git").replace(':', "/").to_lowercase();
            url.ends_with(&want).then(|| name.to_string())
        })
        .with_context(|| format!("no remote in {} points at {host}/{repo}", clone.display()))
}

/// A worktree of the PR's head, removed when dropped.
struct Checkout {
    clone: PathBuf,
    dir: PathBuf,
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = git(
            &self.clone,
            &["worktree", "remove", "--force", &self.dir.to_string_lossy()],
        );
    }
}

/// Fetches the PR as it is on GitHub now and checks its head out into the job folder.
fn prepare(cfg: &Config, task: &Task, dir: &Path) -> Result<Prepared> {
    let clone = clone_dir(cfg, &task.pr.host, &task.pr.repo)?;
    // The queue can be a poll behind; review what's on GitHub now.
    let (pr, _) = github::pr_by_number(&task.pr.host, &task.pr.repo, task.pr.number)?;
    let remote = remote_for(&clone, &task.pr.host, &task.pr.repo)?;
    let base = format!("{remote}/{}", pr.base_ref);
    git(
        &clone,
        &[
            "fetch",
            "-q",
            &remote,
            &format!("+refs/heads/{}:refs/remotes/{base}", pr.base_ref),
            &format!("pull/{}/head", pr.number),
        ],
    )?;
    let tree = Checkout {
        clone: clone.clone(),
        dir: dir.join("tree"),
    };
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            "-f",
            &tree.dir.to_string_lossy(),
            &pr.head_sha,
        ],
    )?;
    Ok(Prepared {
        clone,
        base,
        head: pr.head_sha,
        tree,
    })
}

/// The PR's comments, so the agent doesn't repeat them.
/// The PR's comments for the agent, so it needn't fetch them. `to_answer` marks the ones prq
/// counts as waiting for your answer (`Facts::unanswered`), so the agent answers exactly those.
fn write_comments(items: &[Item], facts: &Facts, dir: &Path) -> Result<()> {
    let comments: Vec<Value> = items
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "comment" | "review_comment" | "review") && !i.body.trim().is_empty())
        .map(|i| {
            json!({
                "id": i.gh_id, "kind": i.kind, "author": i.author, "at": i.at, "path": i.path, "line": i.line,
                "body": i.body, "thread": i.extra["thread"], "resolved": i.extra["resolved"],
                "to_answer": facts.unanswered().any(|c| c.gh_id == i.gh_id),
            })
        })
        .collect();
    std::fs::write(dir.join("comments.json"), serde_json::to_string_pretty(&comments)?)?;
    Ok(())
}

/// Earlier drafts on this task and what you did with each, so a later run doesn't raise again
/// what you rejected or answer again what you sent. `None` when there are none.
fn write_history(conn: &Connection, job: &Job, jobs: &[Job], dir: &Path) -> Result<Option<PathBuf>> {
    let mut findings = db::findings(conn)?;
    let earlier: Vec<Value> = jobs
        .iter()
        .filter(|j| j.id != job.id && j.status == "done")
        .flat_map(|j| {
            findings
                .remove(&j.id)
                .unwrap_or_default()
                .into_iter()
                .map(move |f| (j, f))
        })
        .map(|(j, f)| {
            json!({
                "draft": j.kind, "commit": j.head_sha, "drafted_at": j.created_at,
                "severity": f.severity, "label": f.label, "path": f.path, "line": f.line,
                "claim": f.claim, "comment": f.body(),
                "decision": stats::decision(&f).unwrap_or("undecided"), "reason": f.reason,
                "on_github": f.outcome,
            })
        })
        .collect();
    if earlier.is_empty() {
        return Ok(None);
    }
    let path = dir.join("history.json");
    std::fs::write(&path, serde_json::to_string_pretty(&earlier)?)?;
    Ok(Some(path))
}

/// Runs a queued job to the end and records the result. Errors are stored on the job.
pub fn run(conn: &Connection, cfg: &Config, job_id: i64) -> Result<()> {
    let mut job = db::job(conn, job_id)?;
    let result = run_inner(conn, cfg, &mut job);
    if let Err(e) = &result {
        job.status = "failed".into();
        job.error = Some(format!("{e:#}"));
        db::job_finished(conn, &job, &fmt_ts(now()))?;
    }
    result
}

fn run_inner(conn: &Connection, cfg: &Config, job: &mut Job) -> Result<()> {
    db::job_started(conn, job.id, std::process::id(), &fmt_ts(now()))?;
    let task = db::task(conn, job.task_id)?.context("task is gone")?;
    let dir = job_dir(job.id);
    std::fs::create_dir_all(&dir)?;
    let prepared = prepare(cfg, &task, &dir)?;
    job.head_sha = prepared.head.clone();
    db::job_checked_out(conn, job.id, &prepared.head, &prepared.clone.to_string_lossy())?;
    let me = db::get_meta(conn, &format!("login:{}", task.pr.host))?.unwrap_or_default();
    let items = db::items(conn)?.remove(&task.id).unwrap_or_default();
    let jobs = db::jobs(conn)?.remove(&task.id).unwrap_or_default();
    write_comments(&items, &Facts::new(&task, &items, &jobs, &me, cfg, now()), &dir)?;
    let history = write_history(conn, job, &jobs, &dir)?;
    let last_review_commit = items
        .iter()
        .filter(|i| i.kind == "review" && i.author == me && i.extra_str("state") != Some("PENDING"))
        .filter_map(|i| i.extra_str("commit"))
        .next_back();
    let prompt = prompt(&task, job, &prepared, &dir, history.as_deref(), last_review_commit, &me);
    std::fs::write(dir.join("prompt.txt"), &prompt)?;

    let mut cmd = Command::new(&cfg.engine.command);
    cmd.current_dir(&prepared.clone)
        .args(["-p", &prompt, "--output-format", "stream-json", "--verbose"])
        .args([
            "--json-schema",
            if job.kind == "reply" {
                REPLY_SCHEMA
            } else {
                REVIEW_SCHEMA
            },
        ])
        .args(["--max-budget-usd", &cfg.limits.max_cost_per_run_usd.to_string()])
        .args(["--model", &cfg.engine.model])
        .args(["--allowedTools", &ALLOWED_TOOLS.join(",")])
        .args(["--disallowedTools", &DENIED_TOOLS.join(",")])
        .stdin(Stdio::null())
        .stdout(File::create(dir.join("stream.jsonl"))?)
        .stderr(File::create(dir.join("stderr.log"))?);
    let skill = if job.kind == "reply" {
        "respond-to-review"
    } else {
        "review-pr"
    };
    for d in readable_dirs(&dir, skill) {
        cmd.arg("--add-dir").arg(d);
    }
    if !cfg.engine.use_api_key {
        cmd.env_remove("ANTHROPIC_API_KEY");
    }
    let mut child = cmd.spawn().with_context(|| format!("running {}", cfg.engine.command))?;

    // `claude -p` doesn't exit after answering while a command the agent started in the background
    // still runs, and when that command ends it starts another turn, paying again for an answer it
    // already gave. So once the answer is written, it gets a few seconds to exit on its own.
    const GRACE: Duration = Duration::from_secs(5);
    let deadline = Instant::now() + Duration::from_secs(cfg.engine.timeout_minutes * 60);
    let mut answered: Option<Instant> = None;
    let stream = dir.join("stream.jsonl");
    let ended = loop {
        if let Some(s) = child.try_wait()? {
            break format!("exited with {s}");
        }
        if Instant::now() > deadline {
            kill_tree(child.id());
            bail!("timed out after {} minutes", cfg.engine.timeout_minutes);
        }
        if answered.is_none() && has_result(&stream) {
            answered = Some(Instant::now());
        }
        if answered.is_some_and(|t| t.elapsed() > GRACE) {
            kill_tree(child.id());
            let _ = child.wait();
            break "stopped after answering".into();
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    finish(conn, job, Some(&prepared.tree.dir)).with_context(|| format!("{} {ended}", cfg.engine.command))
}

/// The agent has written its final answer. Only the end of the file is read: the stream can be
/// megabytes, and the answer is its last line.
fn has_result(stream: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = File::open(stream) else { return false };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(1 << 20)));
    let mut tail = String::new();
    let _ = f.read_to_string(&mut tail);
    tail.contains(r#"{"type":"result""#)
}

/// Stops `pid` and every process it started, children first, so no background command outlives
/// the job.
fn kill_tree(pid: u32) {
    for p in tree(pid).iter().rev() {
        let _ = Command::new("kill").arg(p.to_string()).stderr(Stdio::null()).status();
    }
}

/// `pid` and its descendants, parents before children.
fn tree(pid: u32) -> Vec<u32> {
    let ps = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output();
    let pairs: Vec<(u32, u32)> = ps
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(|x| x.parse::<u32>());
            Some((it.next()?.ok()?, it.next()?.ok()?))
        })
        .collect();
    let mut tree = vec![pid];
    let mut i = 0;
    while i < tree.len() {
        let parent = tree[i];
        tree.extend(pairs.iter().filter(|(_, pp)| *pp == parent).map(|(p, _)| *p));
        i += 1;
    }
    tree
}

fn alive(pid: i64) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Records the result the agent left at the end of `stream.jsonl`. On error, `job` still carries
/// the cost and session, if the agent got that far. `tree`, the checkout of the job's head, is
/// where reply patches are checked; without it they're kept unchecked.
fn finish(conn: &Connection, job: &mut Job, tree: Option<&Path>) -> Result<()> {
    let dir = job_dir(job.id);
    let stream = std::fs::read_to_string(dir.join("stream.jsonl")).unwrap_or_default();
    let result = stream
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "result");
    let Some(result) = result else {
        let err = std::fs::read_to_string(dir.join("stderr.log")).unwrap_or_default();
        bail!("no result from the agent: {}", err.trim());
    };
    job.cost_usd = result["total_cost_usd"].as_f64();
    job.session_id = result["session_id"].as_str().map(String::from);
    let output = &result["structured_output"];
    if result["is_error"] == true || !output.is_object() {
        bail!(
            "the agent stopped ({}): {}",
            result["subtype"].as_str().unwrap_or("error"),
            result["result"].as_str().unwrap_or("no output")
        );
    }
    job.status = "done".into();
    job.output = Some(output.clone());
    let tx = conn.unchecked_transaction()?;
    if !db::job_finished(&tx, job, &fmt_ts(now()))? {
        return Ok(()); // Someone else recorded it first.
    }
    for (n, f) in output["findings"].as_array().into_iter().flatten().enumerate() {
        db::insert_finding(&tx, &finding_from(f, job, n as i64 + 1))?;
    }
    for (n, r) in output["replies"].as_array().into_iter().flatten().enumerate() {
        db::insert_finding(&tx, &reply_from(r, job, n as i64 + 1, tree))?;
    }
    tx.commit()?;
    Ok(())
}

fn finding_from(f: &Value, job: &Job, n: i64) -> Finding {
    let s = |k: &str| f[k].as_str().unwrap_or_default().to_string();
    Finding {
        job_id: job.id,
        task_id: job.task_id,
        n,
        severity: s("severity"),
        label: s("label"),
        confidence: f["confidence"].as_i64().unwrap_or(0),
        path: s("path"),
        line: f["line"].as_i64().unwrap_or(0),
        claim: s("claim"),
        detail: s("detail"),
        comment: s("comment"),
        post: true,
        ..Finding::default()
    }
}

/// A reply is stored as a finding, so checking, editing, sending and reading back work the same:
/// the decision goes in `severity`, the point it answers in `claim`, and why no reply is needed,
/// or whether the patch applies, in `detail`.
fn reply_from(r: &Value, job: &Job, n: i64, tree: Option<&Path>) -> Finding {
    let s = |k: &str| r[k].as_str().unwrap_or_default().to_string();
    let patch = Some(s("patch")).filter(|p| !p.trim().is_empty());
    let detail = match (&patch, tree) {
        (Some(p), Some(tree)) => match check_patch(tree, n, p) {
            Ok(file) => format!(
                "The patch applies to {}: git apply {}",
                short(&job.head_sha),
                file.display()
            ),
            Err(e) => format!("The patch doesn't apply to {}: {e:#}", short(&job.head_sha)),
        },
        _ => s("note"),
    };
    Finding {
        job_id: job.id,
        task_id: job.task_id,
        n,
        severity: s("decision"),
        path: s("path"),
        line: r["line"].as_i64().unwrap_or(0),
        claim: format!("{}: {}", s("author"), s("quote")),
        detail,
        comment: s("reply"),
        post: !s("reply").trim().is_empty() && matches!(s("decision").as_str(), "fix" | "reply"),
        reply_to: Some(s("comment_id")).filter(|c| !c.is_empty()),
        patch,
        ..Finding::default()
    }
}

/// Checks that `patch` applies to the checkout and saves it in the job folder (the checkout's
/// parent) for `git apply`. prq never applies it: your branch is yours to change.
fn check_patch(tree: &Path, n: i64, patch: &str) -> Result<PathBuf> {
    let file = tree.parent().unwrap_or(tree).join(format!("patch-{n}.diff"));
    std::fs::write(&file, patch)?;
    git(tree, &["apply", "--check", &file.to_string_lossy()])?;
    Ok(file)
}

fn short(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

/// Ends jobs whose runner died (killed, or the machine restarted) so they don't stay "running"
/// forever. The agent may have finished anyway, so its result is kept if there is one.
pub fn reap_orphans(conn: &Connection, jobs: &[Job]) -> Result<()> {
    for job in jobs.iter().filter(|j| j.status == "running") {
        let alive = job.pid.is_some_and(alive);
        if alive {
            continue;
        }
        // The checkout outlives its runner, so reply patches can still be checked in it.
        let tree = job.clone_dir.as_ref().map(|clone| Checkout {
            clone: clone.into(),
            dir: job_dir(job.id).join("tree"),
        });
        let mut j = job.clone();
        let result = finish(
            conn,
            &mut j,
            tree.as_ref().map(|t| t.dir.as_path()).filter(|d| d.exists()),
        );
        drop(tree);
        if let Err(e) = result {
            j.status = "failed".into();
            j.error = Some(format!("interrupted: {e:#}"));
            db::job_finished(conn, &j, &fmt_ts(now()))?;
        }
    }
    Ok(())
}

/// The agent's steps, one line each, for the Log view.
pub fn log_lines(job_id: i64) -> Vec<String> {
    let dir = job_dir(job_id);
    let mut out = vec![];
    if let Ok(p) = std::fs::read_to_string(dir.join("prompt.txt")) {
        out.push(format!("prompt: {p}"));
    }
    for v in std::fs::read_to_string(dir.join("stream.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let sub = if v["parent_tool_use_id"].is_string() {
            "  ↳ "
        } else {
            ""
        };
        match v["type"].as_str() {
            Some("assistant") => {
                for c in v["message"]["content"].as_array().into_iter().flatten() {
                    if c["type"] == "tool_use" {
                        let input = &c["input"];
                        let what = input["command"]
                            .as_str()
                            .or(input["description"].as_str())
                            .or(input["file_path"].as_str())
                            .or(input["pattern"].as_str())
                            .unwrap_or("");
                        out.push(format!("{sub}{} {}", c["name"].as_str().unwrap_or("?"), what));
                    }
                }
            }
            Some("result") => out.push(format!(
                "result: {} · ${:.2} · {} turns",
                v["subtype"].as_str().unwrap_or("?"),
                v["total_cost_usd"].as_f64().unwrap_or(0.0),
                v["num_turns"].as_i64().unwrap_or(0)
            )),
            _ => {}
        }
        for d in v["permission_denials"].as_array().into_iter().flatten() {
            out.push(format!(
                "denied: {} {}",
                d["tool_name"].as_str().unwrap_or("?"),
                d["tool_input"]
            ));
        }
    }
    if let Ok(e) = std::fs::read_to_string(dir.join("stderr.log"))
        && !e.trim().is_empty()
    {
        out.push(format!("stderr: {}", e.trim()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_job_at_a_time_per_task() {
        let conn = db::memory();
        let pr = db::Pr {
            repo: "o/r".into(),
            number: 1,
            ..db::Pr::default()
        };
        let id = db::upsert_task(&conn, &pr, "reviewer", true, "2026-01-01T00:00:00Z").unwrap();
        let task = db::task(&conn, id).unwrap().unwrap();
        let first = enqueue(&conn, &task, "review").unwrap();
        assert!(first.is_some());
        assert_eq!(enqueue(&conn, &task, "review").unwrap(), None, "one is queued already");
        conn.execute("UPDATE jobs SET status = 'done'", []).unwrap();
        assert!(enqueue(&conn, &task, "re-review").unwrap().is_some());
    }

    #[test]
    fn schema_is_valid_json() {
        let v: Value = serde_json::from_str(REVIEW_SCHEMA).unwrap();
        assert_eq!(v["required"].as_array().unwrap().len(), 8);
        let v: Value = serde_json::from_str(REPLY_SCHEMA).unwrap();
        assert_eq!(v["required"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn replies_keep_patches_that_apply() {
        let dir = std::env::temp_dir().join(format!("prq-test-{}", std::process::id()));
        let tree = dir.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("a.txt"), "one\ntwo\n").unwrap();
        git(&tree, &["init", "-q"]).unwrap();
        let job = Job {
            id: 7,
            task_id: 2,
            head_sha: "abcdef123".into(),
            ..Job::default()
        };
        let good = "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+three\n";
        let r = json!({"comment_id": "PRRC_1", "author": "rev", "quote": "two?", "path": "a.txt", "line": 2,
            "decision": "fix", "reply": "Changed it to three.", "patch": good});
        let got = reply_from(&r, &job, 1, Some(&tree));
        assert_eq!((got.severity.as_str(), got.post), ("fix", true));
        assert_eq!(
            (got.reply_to.as_deref(), got.claim.as_str()),
            (Some("PRRC_1"), "rev: two?")
        );
        assert!(got.detail.starts_with("The patch applies to abcdef1"), "{}", got.detail);
        assert_eq!(std::fs::read_to_string(dir.join("patch-1.diff")).unwrap(), good);

        let bad = json!({"decision": "fix", "reply": "x", "patch": good.replace(" one", " uno")});
        assert!(
            reply_from(&bad, &job, 2, Some(&tree))
                .detail
                .starts_with("The patch doesn't apply")
        );
        let ask = json!({"decision": "ask you", "reply": "", "note": "", "patch": ""});
        let got = reply_from(&ask, &job, 3, Some(&tree));
        assert!(!got.post && got.patch.is_none() && got.detail.is_empty());
        let fine = json!({"decision": "no reply", "reply": "", "note": "The check is there now.", "patch": ""});
        let got = reply_from(&fine, &job, 4, Some(&tree));
        assert_eq!((got.post, got.detail.as_str()), (false, "The check is there now."));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn re_review_prompt_scopes_the_diff() {
        let task = Task {
            pr: db::Pr {
                url: "https://github.com/o/r/pull/1".into(),
                repo: "o/r".into(),
                ..db::Pr::default()
            },
            ..Task::default()
        };
        let job = Job {
            kind: "re-review".into(),
            ..Job::default()
        };
        let prepared = Prepared {
            clone: "/c".into(),
            base: "origin/main".into(),
            head: "new".into(),
            tree: Checkout {
                clone: "/nonexistent".into(),
                dir: "/j/tree".into(),
            },
        };
        let p = prompt(&task, &job, &prepared, Path::new("/j"), None, Some("old"), "me");
        assert!(p.starts_with("/review-pr https://github.com/o/r/pull/1 (local clone: /c;"));
        assert!(p.contains("<base> is origin/main and <head> is new"));
        assert!(p.contains("git diff old...new") && !p.contains("earlier drafts"));
        let with_history = prompt(
            &task,
            &job,
            &prepared,
            Path::new("/j"),
            Some(Path::new("/j/history.json")),
            None,
            "me",
        );
        assert!(with_history.contains("earlier drafts on this PR, and what I did with each, are in /j/history.json"));
        let first = Job {
            kind: "review".into(),
            ..job
        };
        assert!(!prompt(&task, &first, &prepared, Path::new("/j"), None, Some("old"), "me").contains("re-review"));
        let reply = Job {
            kind: "reply".into(),
            ..first
        };
        let p = prompt(&task, &reply, &prepared, Path::new("/j"), None, Some("old"), "me");
        assert!(p.starts_with("/respond-to-review https://github.com/o/r/pull/1 ("));
        assert!(
            p.contains("I'm me, not the PR's author") && p.contains("marked to_answer") && !p.contains("re-review")
        );
        let mine = Task {
            pr: db::Pr {
                author: "me".into(),
                ..task.pr.clone()
            },
            ..task.clone()
        };
        assert!(
            prompt(&mine, &reply, &prepared, Path::new("/j"), None, None, "me").contains("I'm me, the PR's author")
        );
    }

    #[test]
    fn kill_tree_stops_background_children() {
        let mut child = Command::new("sh").args(["-c", "sleep 60 & wait"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let procs = tree(child.id());
        assert!(procs.len() >= 2, "sh and its background sleep: {procs:?}");
        kill_tree(child.id());
        child.wait().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(procs.iter().all(|p| !alive(*p as i64)));
    }

    #[test]
    fn findings_from_output() {
        let f = json!({"severity": "bug", "label": "blocking", "confidence": 80, "path": "a.rs", "line": 3,
            "claim": "c", "detail": "d", "comment": "issue (blocking): x"});
        let job = Job {
            id: 7,
            task_id: 2,
            ..Job::default()
        };
        let got = finding_from(&f, &job, 1);
        assert_eq!((got.job_id, got.task_id, got.line, got.post), (7, 2, 3, true));
        assert_eq!(got.body(), "issue (blocking): x");
    }

    #[test]
    fn a_linked_folder_is_readable_under_both_paths() {
        let base = std::env::temp_dir().join(format!("prq-dirs-{}", std::process::id()));
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let dirs = readable_dirs(&link, "no-such-skill");
        assert!(dirs.contains(&link));
        assert!(dirs.contains(&real.canonicalize().unwrap()));
        assert!(
            !dirs.iter().any(|d| d.ends_with("no-such-skill")),
            "missing folders are left out"
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}
