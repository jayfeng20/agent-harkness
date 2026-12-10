//! Runs the review skill headlessly with Claude Code and stores what it drafted.
//!
//! A job only ever reads: its tools are read-only and it has no way to post. Sending is a
//! separate step the user confirms (`send.rs`).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::config::{self, Config};
use crate::db::{self, Finding, Job, Task};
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

/// Read-only tools only. `gh api` is left out on purpose: with `-f` it becomes a POST, and the
/// PR's comments are handed to the agent in a file instead.
const ALLOWED_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Agent",
    "Bash(gh pr view *)",
    "Bash(gh pr diff *)",
    "Bash(gh pr checks *)",
    "Bash(gh issue view *)",
    "Bash(gh auth status *)",
    "Bash(git fetch *)",
    "Bash(git diff *)",
    "Bash(git show *)",
    "Bash(git log *)",
    "Bash(git rev-parse *)",
    "Bash(git remote *)",
    "Bash(git ls-files *)",
    "Bash(git grep *)",
    "Bash(git merge-base *)",
];

pub fn job_dir(id: i64) -> PathBuf {
    config::data_dir().join("jobs").join(id.to_string())
}

/// Starts a review of the PR's current head. Returns the job id.
pub fn enqueue(conn: &Connection, task: &Task, kind: &str) -> Result<i64> {
    db::create_job(conn, task.id, kind, &task.pr.head_sha, &fmt_ts(now()))
}

/// Where to review `repo`: a clone named in `[clones]`, else one harkness keeps under the data
/// folder, cloned without file contents (`--filter=blob:none`) so even big repos clone fast.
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
                "--filter=blob:none",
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

fn prompt(task: &Task, job: &Job, clone: &Path, dir: &Path, last_review_commit: Option<&str>) -> String {
    let mut notes = vec![
        format!("local clone: {}", clone.display()),
        format!(
            "the PR's existing comments are in {}, so don't fetch them with gh api",
            dir.join("comments.json").display()
        ),
    ];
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
            job.head_sha
        ));
    }
    format!("/review-pr {} ({})", task.pr.url, notes.join("; "))
}

/// The PR's comments, so the agent doesn't repeat them.
fn write_comments(conn: &Connection, task: &Task, dir: &Path) -> Result<()> {
    let items = db::items(conn)?.remove(&task.id).unwrap_or_default();
    let comments: Vec<Value> = items
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "comment" | "review_comment" | "review") && !i.body.trim().is_empty())
        .map(|i| json!({ "author": i.author, "at": i.at, "path": i.path, "line": i.line, "body": i.body }))
        .collect();
    std::fs::write(dir.join("comments.json"), serde_json::to_string_pretty(&comments)?)?;
    Ok(())
}

/// Runs a queued job to the end and records the result. Errors are stored on the job.
pub fn run(conn: &Connection, cfg: &Config, job_id: i64) -> Result<()> {
    let mut job = db::job(conn, job_id)?;
    let result = run_inner(conn, cfg, &mut job);
    if let Err(e) = &result {
        job.status = "failed".into();
        job.error = Some(format!("{e:#}"));
    }
    db::job_finished(conn, &job, &fmt_ts(now()))?;
    result
}

fn run_inner(conn: &Connection, cfg: &Config, job: &mut Job) -> Result<()> {
    let task = db::task(conn, job.task_id)?.context("task is gone")?;
    let dir = job_dir(job.id);
    std::fs::create_dir_all(&dir)?;
    let clone = clone_dir(cfg, &task.pr.host, &task.pr.repo)?;
    write_comments(conn, &task, &dir)?;
    let me = db::get_meta(conn, &format!("login:{}", task.pr.host))?.unwrap_or_default();
    let last_review_commit = db::items(conn)?
        .remove(&task.id)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.kind == "review" && i.author == me && i.extra_str("state") != Some("PENDING"))
        .filter_map(|i| i.extra_str("commit").map(String::from))
        .next_back();
    let prompt = prompt(&task, job, &clone, &dir, last_review_commit.as_deref());
    std::fs::write(dir.join("prompt.txt"), &prompt)?;

    let mut cmd = Command::new(&cfg.engine.command);
    cmd.current_dir(&clone)
        .args(["-p", &prompt, "--output-format", "stream-json", "--verbose"])
        .args(["--json-schema", REVIEW_SCHEMA])
        .args(["--max-budget-usd", &cfg.limits.max_cost_per_run_usd.to_string()])
        .args(["--model", &cfg.engine.model])
        .args(["--allowedTools", &ALLOWED_TOOLS.join(",")])
        .args(["--disallowedTools", "Write,Edit,NotebookEdit,WebFetch,WebSearch"])
        .arg("--add-dir")
        .arg(&dir)
        .stdin(Stdio::null())
        .stdout(File::create(dir.join("stream.jsonl"))?)
        .stderr(File::create(dir.join("stderr.log"))?);
    if !cfg.engine.use_api_key {
        cmd.env_remove("ANTHROPIC_API_KEY");
    }
    let mut child = cmd.spawn().with_context(|| format!("running {}", cfg.engine.command))?;
    db::job_started(conn, job.id, child.id(), &clone.to_string_lossy(), &fmt_ts(now()))?;

    let deadline = Instant::now() + Duration::from_secs(cfg.engine.timeout_minutes * 60);
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            bail!("timed out after {} minutes", cfg.engine.timeout_minutes);
        }
        std::thread::sleep(Duration::from_millis(500));
    };

    let stream = std::fs::read_to_string(dir.join("stream.jsonl"))?;
    let result = stream
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "result");
    let Some(result) = result else {
        let err = std::fs::read_to_string(dir.join("stderr.log")).unwrap_or_default();
        bail!(
            "{} exited with {status} and no result: {}",
            cfg.engine.command,
            err.trim()
        );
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
    let tx = conn.unchecked_transaction()?;
    for (n, f) in output["findings"].as_array().into_iter().flatten().enumerate() {
        db::insert_finding(&tx, &finding_from(f, job, n as i64 + 1))?;
    }
    job.status = "done".into();
    job.output = Some(output.clone());
    db::job_finished(&tx, job, &fmt_ts(now()))?;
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

/// A job whose process died with harkness (or the machine) would stay "running" forever.
pub fn reap_orphans(conn: &Connection, jobs: &[Job]) -> Result<()> {
    for job in jobs.iter().filter(|j| j.status == "running") {
        let alive = job.pid.is_some_and(|pid| {
            Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        if !alive {
            let mut j = job.clone();
            j.status = "failed".into();
            j.error = Some("interrupted: the agent process is gone".into());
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
    fn schema_is_valid_json() {
        let v: Value = serde_json::from_str(REVIEW_SCHEMA).unwrap();
        assert_eq!(v["required"].as_array().unwrap().len(), 8);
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
            head_sha: "new".into(),
            ..Job::default()
        };
        let p = prompt(&task, &job, Path::new("/c"), Path::new("/j"), Some("old"));
        assert!(p.starts_with("/review-pr https://github.com/o/r/pull/1 (local clone: /c;"));
        assert!(p.contains("git diff old...new"));
        let first = Job {
            kind: "review".into(),
            ..job
        };
        assert!(!prompt(&task, &first, Path::new("/c"), Path::new("/j"), Some("old")).contains("re-review"));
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
}
