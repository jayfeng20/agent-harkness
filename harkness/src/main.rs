mod config;
mod db;
mod github;
mod queue;
mod status;
mod sync;
mod tui;
mod util;

use anyhow::Result;
use clap::{Parser, Subcommand};
use rusqlite::Connection;

use crate::config::Config;
use crate::status::Tab;
use crate::util::{ago, now, truncate};

/// Your PR work in one terminal queue. Run without a command to open it.
#[derive(Parser)]
#[command(name = "harkness", version)]
struct Cli {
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
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = Config::load()?;
    let Some(cmd) = cli.cmd else { return tui::run(cfg) };
    let conn = db::open(&config::db_path())?;
    match cmd {
        Cmd::Sync => {
            for host in &cfg.hosts {
                let n = sync::sync_host(&conn, host)?;
                eprintln!("{host}: {n} PRs synced");
            }
            print_list(&conn, &cfg, false)
        }
        Cmd::List { all } => print_list(&conn, &cfg, all),
        Cmd::Add { url } => {
            sync::add(&conn, &url)?;
            print_list(&conn, &cfg, false)
        }
    }
}

fn print_list(conn: &Connection, cfg: &Config, all: bool) -> Result<()> {
    let now = now();
    let rows = queue::load(conn, cfg, now)?;
    for tab in Tab::ALL {
        let rs: Vec<_> = rows.iter().filter(|r| r.tab == tab).collect();
        if rs.is_empty() || (tab == Tab::Done && !all) {
            continue;
        }
        println!("{} ({})", tab.title(), rs.len());
        for r in rs {
            println!(
                "  {:<9}  {:<30}  {:<18}  {:>4}  {}",
                r.type_label(),
                truncate(&r.task.key(), 30),
                r.status.label(),
                r.since().map(|t| ago(t, now)).unwrap_or_default(),
                truncate(&r.task.pr.title, cfg.title_max)
            );
        }
    }
    Ok(())
}
