mod config;
mod daemon;
mod db;
mod github;
mod jobs;
mod queue;
mod send;
mod service;
mod stats;
mod status;
mod sync;
mod tui;
mod util;
mod watch;

use std::io::Write;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use rusqlite::Connection;

use crate::config::Config;
use crate::queue::Row;
use crate::status::Tab;
use crate::util::{ago, now, truncate};

/// Your PR work in one terminal queue. Run without a command to open it.
#[derive(Parser)]
#[command(name = "prq", version)]
struct Cli {
    /// The queue's colours, instead of `theme` in the config
    #[arg(long, value_enum)]
    theme: Option<tui::theme::Theme>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Fetch the latest from GitHub once, then print the queue
    Sync,
    /// Print the queue without fetching
    List {
        /// Include the Done list
        #[arg(long)]
        all: bool,
    },
    /// Add any PR to review, by URL
    Add { url: String },
    /// Draft a review of a PR now with /review-pr, or replies on your own with /respond-to-review
    Review { url: String },
    /// Send a PR's checked draft comments as a pending review, after you confirm
    Send { url: String },
    /// What the agent cost and how its drafts fared
    Stats,
    /// Your decision on every review finding, as JSON (what /learn-rules reads)
    Decisions {
        /// Only this repo (owner/name)
        #[arg(long)]
        repo: Option<String>,
    },
    /// Whether the background service is running, paused or failing
    Status,
    /// Start the background service (it also starts at login)
    Start,
    /// Stop the background service until you start it or log in again
    Stop,
    /// Stop automatic syncs and drafts; what you ask for still runs
    Pause,
    /// Resume them, drafting what arrived while paused
    Resume,
    /// Run the background service in the foreground (launchd runs this)
    Daemon,
    /// Run the background service at login (macOS launchd)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Run a queued job (the TUI and the watcher start these)
    #[command(hide = true)]
    RunJob { id: i64 },
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Install and start it (again, after updating prq)
    Install,
    /// Stop and remove it
    Uninstall,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let mut cfg = Config::load()?;
    cfg.theme = cli.theme.unwrap_or(cfg.theme);
    let Some(cmd) = cli.cmd else {
        ensure_service()?;
        return tui::run(cfg);
    };
    let ok = |msg: &str| {
        println!("{msg}");
        Ok(())
    };
    match cmd {
        Cmd::Daemon => return daemon::run(),
        Cmd::Status => {
            match daemon::call::<daemon::State>(&daemon::Request::Status) {
                Ok(s) => println!(
                    "running{}{}",
                    if s.paused { ", paused (prq resume)" } else { "" },
                    s.error.map(|e| format!("; last round failed: {e}")).unwrap_or_default()
                ),
                Err(_) => println!("not running (prq start)"),
            }
            if cfg!(target_os = "macos") {
                println!("launchd: {}", service::status()?);
            }
            return Ok(());
        }
        Cmd::Start => {
            if daemon::running() {
                return ok("already running");
            }
            if !service::installed() {
                bail!("the service isn't installed: prq service install");
            }
            service::start()?;
            return ok("started");
        }
        Cmd::Stop => return daemon::call::<()>(&daemon::Request::Stop).and_then(|()| ok("stopped")),
        Cmd::Pause => return daemon::call::<()>(&daemon::Request::Pause).and_then(|()| ok("paused")),
        Cmd::Resume => return daemon::call::<()>(&daemon::Request::Resume).and_then(|()| ok("resumed")),
        Cmd::Service { action } => {
            match action {
                ServiceAction::Install => {
                    service::install()?;
                    println!(
                        "Started. It syncs every {}s and drafts per [auto_run]; log: {}",
                        cfg.poll_seconds,
                        service::log_path().display()
                    );
                }
                ServiceAction::Uninstall => {
                    service::uninstall()?;
                    println!("Stopped and removed.");
                }
            }
            return Ok(());
        }
        _ => {}
    }
    let conn = db::open(&config::db_path())?;
    match cmd {
        Cmd::Daemon | Cmd::Status | Cmd::Start | Cmd::Stop | Cmd::Pause | Cmd::Resume | Cmd::Service { .. } => {
            unreachable!()
        }
        Cmd::Sync => {
            for host in &cfg.hosts {
                let n = sync::sync_host(&conn, host)?;
                eprintln!("{host}: {n} PRs synced");
            }
            print_list(&conn, &cfg, false)
        }
        Cmd::List { all } => print_list(&conn, &cfg, all),
        Cmd::Stats => {
            for (label, value) in stats::report(&conn, now())? {
                println!("{label:<12} {value}");
            }
            Ok(())
        }
        Cmd::Decisions { repo } => {
            let d = stats::decisions(&conn, repo.as_deref())?;
            println!("{}", serde_json::to_string_pretty(&d)?);
            Ok(())
        }
        Cmd::Add { url } => {
            sync::add(&conn, &url)?;
            print_list(&conn, &cfg, false)
        }
        Cmd::Review { url } => {
            let id = sync::add(&conn, &url)?;
            let row = load_row(&conn, &cfg, id)?;
            let kind = row.facts.job_kind();
            let job_id = jobs::enqueue(&conn, &row.task, kind)?.context("the agent is already on it")?;
            eprintln!(
                "Drafting a {kind} of {} (job {job_id}); progress: {}",
                row.task.key(),
                jobs::job_dir(job_id).join("stream.jsonl").display()
            );
            jobs::run(&conn, &cfg, job_id)?;
            print_draft(&load_row(&conn, &cfg, id)?);
            Ok(())
        }
        Cmd::RunJob { id } => {
            let result = jobs::run(&conn, &cfg, id);
            if cfg.notify {
                watch::notify_job(&conn, id);
            }
            result
        }
        Cmd::Send { url } => {
            let (host, repo, number) = github::parse_pr_url(&url).context("expected a PR URL")?;
            let task =
                db::task_by_key(&conn, &host, &repo, number)?.context("not in the queue; run prq review first")?;
            let row = load_row(&conn, &cfg, task.id)?;
            let job = row.draft_job().context("no draft yet; run prq review first")?;
            let checked = send::pending(&conn, job)?;
            if checked.is_empty() {
                bail!("nothing is checked to send");
            }
            for f in &checked {
                println!("{}:{}  {}", f.path, f.line, f.body());
            }
            if job.head_sha != row.task.pr.head_sha {
                println!("The draft is for an older commit; the comments will be pinned to it.");
            }
            if confirm(&format!(
                "Send {} comments to {} as a pending review?",
                checked.len(),
                row.task.key()
            ))? {
                let n = send::send(&conn, &row.task, job)?;
                println!(
                    "Sent {n} comments as a pending review. Submit it on GitHub: {}",
                    row.task.pr.url
                );
            } else {
                println!("Nothing sent.");
            }
            Ok(())
        }
    }
}

fn load_row(conn: &Connection, cfg: &Config, id: i64) -> Result<Row> {
    queue::load(conn, cfg, now())?
        .into_iter()
        .find(|r| r.task.id == id)
        .context("task is gone")
}

/// The TUI is the service's client, so the service must be running first. Only launchd starts
/// it, so there's never a second one to race.
fn ensure_service() -> Result<()> {
    if daemon::running() {
        return Ok(());
    }
    if service::installed() {
        service::start()?;
    } else if confirm("prq runs in the background with launchd, so drafts are ready when you look. Install it now?")? {
        service::install()?;
    } else {
        bail!("the queue needs the background service: prq service install, or prq daemon in another terminal");
    }
    for _ in 0..50 {
        if daemon::running() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    bail!("the service didn't start; its log: {}", service::log_path().display())
}

/// Asks until the answer is y or n.
fn confirm(question: &str) -> Result<bool> {
    loop {
        print!("{question} (y/n) ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer)? == 0 {
            return Ok(false);
        }
        match answer.trim() {
            "y" => return Ok(true),
            "n" => return Ok(false),
            _ => {}
        }
    }
}

fn print_draft(row: &Row) {
    let Some(job) = row.latest_job() else { return };
    if job.status != "done" {
        println!("{}: {}", job.status, job.error.as_deref().unwrap_or(""));
        return;
    }
    let out = job.output.clone().unwrap_or_default();
    let v = &out["verdict"];
    let reply = job.kind == "reply";
    if reply {
        println!(
            "\n{}  [${:.2}]",
            out["summary"].as_str().unwrap_or(""),
            job.cost_usd.unwrap_or(0.0)
        );
    } else {
        println!(
            "\n{} ({}): {}  [${:.2}]",
            v["kind"].as_str().unwrap_or("?"),
            v["confidence"],
            v["why"].as_str().unwrap_or(""),
            job.cost_usd.unwrap_or(0.0)
        );
    }
    for f in &row.findings {
        let (tag, label) = if reply {
            (f.severity.clone(), "Reply")
        } else {
            (format!("{} · {}", f.severity, f.label), "Comment")
        };
        println!(
            "\n{}. {tag}  {}:{}\n   {}\n   {label}: {}",
            f.n,
            f.path,
            f.line,
            f.claim,
            f.body()
        );
        if reply && !f.detail.is_empty() {
            println!("   {}", f.detail);
        }
    }
    for (title, key) in [
        ("Questions for you", "questions_for_you"),
        ("Check yourself", "check_yourself"),
        ("Ask the author", "ask_author"),
        ("Nits", "nits"),
    ] {
        let list = out[key].as_array().cloned().unwrap_or_default();
        if !list.is_empty() {
            println!("\n{title}:");
            for x in list {
                println!("  - {}", x.as_str().unwrap_or(""));
            }
        }
    }
}

fn print_list(conn: &Connection, cfg: &Config, all: bool) -> Result<()> {
    let now = now();
    let rows = queue::load(conn, cfg, now)?;
    for tab in Tab::ALL {
        let rs: Vec<_> = rows.iter().filter(|r| r.tab == Some(tab)).collect();
        if rs.is_empty() || (tab == Tab::Done && !all) {
            continue;
        }
        println!("{} ({})", tab.title(), rs.len());
        for r in rs {
            println!(
                "  {:<8}  {:<30}  {:<13}  {:<7}  {:<18}  {:<17}  {:>4}  {}",
                r.type_label(),
                truncate(&r.task.key(), 30),
                r.status.label(),
                r.new_label(),
                r.draft_label(),
                status::pr_state(&r.task.pr),
                r.since().map(|t| ago(t, now)).unwrap_or_default(),
                truncate(&r.task.pr.title, cfg.title_max)
            );
        }
    }
    Ok(())
}
