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

use crate::config::Config;
use crate::daemon::Request;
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
    // The service is the only writer, apart from the agent runs it starts (`RunJob`). Each group
    // below gets only the access its commands need.
    #[command(flatten)]
    Service(ServiceCmd),
    #[command(flatten)]
    ReadOnly(ReadOnlyCmd),
    /// Start the background service (it also starts at login)
    Start,
    /// Run the background service in the foreground (launchd runs this)
    Daemon,
    /// Run the background service at login (macOS launchd)
    #[command(name = "service")]
    Launchd {
        #[command(subcommand)]
        action: LaunchdAction,
    },
    /// Run a queued job (the service starts these)
    #[command(hide = true)]
    RunJob { id: i64 },
}

/// Commands the service carries out. They never open the database, so they need it running.
#[derive(Subcommand)]
enum ServiceCmd {
    /// Fetch the latest from GitHub now, then print the queue
    Sync,
    /// Add any PR to review, by URL
    Add { url: String },
    /// Draft a review of a PR now with /review-pr, or replies to comments for you with /respond-to-review
    Review { url: String },
    /// Send a PR's checked draft comments as a pending review, after you confirm
    Send { url: String },
    /// Whether the background service is running, paused or failing
    Status,
    /// Stop the background service until you start it or log in again
    Stop,
    /// Stop automatic syncs and drafts; what you ask for still runs
    Pause,
    /// Resume them, drafting what arrived while paused
    Resume,
}

/// Commands that only read. They open the database read-only, so they can't change anything and
/// work with the service stopped.
#[derive(Subcommand)]
enum ReadOnlyCmd {
    /// Print the queue without fetching
    List {
        /// Include the Done list
        #[arg(long)]
        all: bool,
    },
    /// What the agent cost and how its drafts fared
    Stats,
    /// Your decision on every review finding, as JSON (what /learn-rules reads)
    Decisions {
        /// Only this repo (owner/name)
        #[arg(long)]
        repo: Option<String>,
    },
}

#[derive(Subcommand)]
enum LaunchdAction {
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
    match cmd {
        Cmd::Service(c) => c.run(&cfg),
        Cmd::ReadOnly(c) => c.run(&cfg),
        Cmd::Start => {
            if daemon::running() {
                println!("already running");
                return Ok(());
            }
            if !service::installed() {
                bail!("the service isn't installed: prq service install");
            }
            service::start()?;
            println!("started");
            Ok(())
        }
        Cmd::Daemon => daemon::run(),
        Cmd::Launchd { action } => {
            match action {
                LaunchdAction::Install => {
                    service::install()?;
                    println!(
                        "Started. It syncs every {}s and drafts per [auto_run]; log: {}",
                        cfg.poll_seconds,
                        service::log_path().display()
                    );
                }
                LaunchdAction::Uninstall => {
                    service::uninstall()?;
                    println!("Stopped and removed.");
                }
            }
            Ok(())
        }
        // Writes its own job's rows, so a run finishes even if the service restarts meanwhile.
        Cmd::RunJob { id } => {
            let conn = db::open(&config::db_path())?;
            let result = jobs::run(&conn, &cfg, id);
            if cfg.notify {
                watch::notify_job(&conn, id);
            }
            result
        }
    }
}

impl ServiceCmd {
    fn run(self, cfg: &Config) -> Result<()> {
        let call = |req: Request| daemon::call::<()>(&req);
        match self {
            ServiceCmd::Sync => {
                call(Request::Sync)?;
                print_list(&queue(cfg)?, cfg, false);
            }
            ServiceCmd::Add { url } => {
                let id: i64 = daemon::call(&Request::Add { url })?;
                let rows = queue(cfg)?;
                print_list(&rows, cfg, false);
                if rows.iter().find(|r| r.task.id == id).is_none_or(|r| r.tab.is_none()) {
                    println!("{}", status::NOTHING_TO_ANSWER);
                }
            }
            ServiceCmd::Review { url } => {
                let task_id: i64 = daemon::call(&Request::Add { url: url.clone() })?;
                let kind: String = daemon::call(&Request::Draft { task_id })?;
                println!("Drafting a {kind} of {url}; prq shows it when it's ready.");
            }
            ServiceCmd::Send { url } => {
                let (host, repo, number) = github::parse_pr_url(&url).context("expected a PR URL")?;
                let row = queue(cfg)?
                    .into_iter()
                    .find(|r| r.task.pr.host == host && r.task.pr.repo == repo && r.task.pr.number == number)
                    .context("not in the queue; run prq review first")?;
                let job = row.draft_job().context("no draft yet; run prq review first")?;
                let checked: Vec<_> = row.findings.iter().filter(|f| f.post && f.sent_at.is_none()).collect();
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
                    let n: usize = daemon::call(&Request::Send {
                        task_id: row.task.id,
                        job_id: job.id,
                    })?;
                    println!(
                        "Sent {n} comments as a pending review. Submit it on GitHub: {}",
                        row.task.pr.url
                    );
                } else {
                    println!("Nothing sent.");
                }
            }
            ServiceCmd::Status => {
                match daemon::call::<daemon::State>(&Request::Status) {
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
            }
            ServiceCmd::Stop => call(Request::Stop).map(|()| println!("stopped"))?,
            ServiceCmd::Pause => call(Request::Pause).map(|()| println!("paused"))?,
            ServiceCmd::Resume => call(Request::Resume).map(|()| println!("resumed"))?,
        }
        Ok(())
    }
}

impl ReadOnlyCmd {
    fn run(self, cfg: &Config) -> Result<()> {
        let conn = db::open_read_only(&config::db_path())?;
        match self {
            ReadOnlyCmd::List { all } => print_list(&queue::rows(db::data(&conn)?, cfg, now()), cfg, all),
            ReadOnlyCmd::Stats => {
                for (label, value) in stats::report(&conn, now())? {
                    println!("{label:<12} {value}");
                }
            }
            ReadOnlyCmd::Decisions { repo } => {
                let d = stats::decisions(&conn, repo.as_deref())?;
                println!("{}", serde_json::to_string_pretty(&d)?);
            }
        }
        Ok(())
    }
}

/// The queue as the service sees it.
fn queue(cfg: &Config) -> Result<Vec<Row>> {
    let view: daemon::View = daemon::call(&Request::View)?;
    Ok(queue::rows(view.data, cfg, now()))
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

fn print_list(rows: &[Row], cfg: &Config, all: bool) {
    let now = now();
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
}
