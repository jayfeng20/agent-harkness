//! The background service: it syncs, starts automatic drafts and sends, and the TUI is its
//! client. The TUI never opens the database: it asks the service what to show and sends what you
//! do, one JSON line each way over a Unix socket, one connection per request. It also keeps one
//! connection open (`Watch`) to hear when to ask again.
//!
//! launchd starts the service (`prq service install`), and nothing else does, so checking whether
//! something answers on the socket is enough to keep a second one from running.

use std::convert::Infallible;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{self, Config};
use crate::db::{self, Field, Finding};
use crate::util::{fmt_ts, now};
use crate::{jobs, queue, send, stats, status, sync, watch};

/// What a client asks the service for.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Everything the queue shows, and the service's state: a `View`.
    View,
    /// Keeps the connection open; the service writes a line now and each time the queue or its
    /// state changes.
    Watch,
    Status,
    /// Sync now, even while paused; answers when that sync is done, with what failed.
    Sync,
    Pause,
    Resume,
    /// Exit. launchd restarts the service only after a crash, so it stays stopped.
    Stop,
    Set {
        task_id: i64,
        field: Field,
    },
    /// Your choices on a finding (`db::update_choice`).
    Choose {
        finding: Box<Finding>,
    },
    /// Start a draft now; answers with its kind.
    Draft {
        task_id: i64,
    },
    /// Send a draft's checked comments as a pending review; answers with how many.
    Send {
        task_id: i64,
        job_id: i64,
    },
    /// Add a PR by URL; answers with its task id.
    Add {
        url: String,
    },
    Stats,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// No automatic syncs or drafts until you resume; what you ask for still runs.
    pub paused: bool,
    pub syncing: bool,
    /// What went wrong in the last round of syncing and auto-run.
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct View {
    pub data: db::Data,
    pub state: State,
}

/// Socket paths are limited to about 100 bytes, too few for some data folders, so the socket goes
/// where tmux and Emacs keep theirs: the runtime folder, else the temp folder, which macOS keeps
/// per user. `prq service install` copies both variables, so the service and the TUI agree.
pub fn socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("prq.sock")
}

pub fn running() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

fn send(req: &Request) -> Result<UnixStream> {
    let mut stream = UnixStream::connect(socket_path()).context("prq's service isn't running (prq start)")?;
    serde_json::to_writer(&mut stream, req)?;
    stream.write_all(b"\n")?;
    Ok(stream)
}

/// Sends one request and returns the service's answer.
pub fn call<T: DeserializeOwned>(req: &Request) -> Result<T> {
    let stream = send(req)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    match serde_json::from_str::<Result<Value, String>>(&line).context("no answer from prq's service")? {
        Ok(v) => Ok(serde_json::from_value(v)?),
        Err(e) => Err(anyhow!(e)),
    }
}

/// Calls `changed` once at the start and again each time the service says something changed,
/// until the service stops.
pub fn watch(mut changed: impl FnMut()) -> Result<Infallible> {
    for line in BufReader::new(send(&Request::Watch)?).lines() {
        line?;
        changed();
    }
    bail!("prq's service stopped")
}

fn log(msg: &str) {
    eprintln!("{} {msg}", fmt_ts(now()));
}

/// Runs the service in the foreground until `prq stop`.
pub fn run() -> Result<()> {
    let path = socket_path();
    if running() {
        bail!("prq's service is already running");
    }
    // Left by a service that died: nothing answers on it.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?;
    // Whoever can connect can send to GitHub as you.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let conn = db::open(&config::db_path())?;
    let state = Arc::new(Mutex::new(State {
        paused: db::get_meta(&conn, "paused")?.is_some(),
        ..State::default()
    }));
    let wake = spawn_worker(state.clone());
    log(&format!("listening on {}", path.display()));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (state, wake) = (state.clone(), wake.clone());
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &state, &wake) {
                log(&format!("request: {e:#}"));
            }
        });
    }
    Ok(())
}

/// Syncs every `poll_seconds` and starts what auto-run says is due, unless paused. `wake` asks for
/// a sync now, which runs even while paused; the worker answers on the sender it carries once
/// that round is done.
fn spawn_worker(state: Arc<Mutex<State>>) -> Sender<Sender<()>> {
    let (wake, rx) = mpsc::channel::<Sender<()>>();
    std::thread::spawn(move || {
        let conn = match db::open(&config::db_path()) {
            Ok(c) => c,
            Err(e) => return log(&format!("database: {e:#}")),
        };
        let mut cfg = Config::default();
        let mut asked: Vec<Sender<()>> = vec![];
        loop {
            // Re-read the config each round, so edits apply without a restart.
            match Config::load() {
                Ok(c) => cfg = c,
                Err(e) => log(&format!("config: {e:#}; keeping the previous one")),
            }
            let paused = state.lock().unwrap().paused;
            // Even while paused, so a draft whose runner died doesn't show as drafting forever.
            let reaped = db::jobs(&conn)
                .and_then(|js| jobs::reap_orphans(&conn, &js.into_values().flatten().collect::<Vec<_>>()));
            if let Err(e) = reaped {
                log(&format!("ending dead jobs: {e:#}"));
            }
            if !asked.is_empty() || !paused {
                state.lock().unwrap().syncing = true;
                let errors = round(&conn, &cfg, paused);
                let mut s = state.lock().unwrap();
                s.syncing = false;
                s.error = (!errors.is_empty()).then(|| errors.join("; "));
            }
            for done in asked.drain(..) {
                // Fails only if the client stopped waiting.
                let _ = done.send(());
            }
            match rx.recv_timeout(Duration::from_secs(cfg.poll_seconds)) {
                Ok(done) => asked.push(done),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            asked.extend(rx.try_iter());
        }
    });
    wake
}

/// One sync of every host, then auto-run unless paused. Returns what failed.
fn round(conn: &Connection, cfg: &Config, paused: bool) -> Vec<String> {
    let mut errors: Vec<String> = cfg
        .hosts
        .iter()
        .filter_map(|h| sync::sync_host(conn, h).err().map(|e| format!("{h}: {e:#}")))
        .collect();
    if !paused {
        match watch::tick(conn, cfg) {
            Ok(started) => started.iter().for_each(|s| log(&format!("started a {s}"))),
            Err(e) => errors.push(format!("auto-run: {e:#}")),
        }
    }
    errors.iter().for_each(|e| log(e));
    errors
}

fn serve(stream: UnixStream, state: &Mutex<State>, wake: &Sender<Sender<()>>) -> Result<()> {
    let mut line = String::new();
    // `running()` connects and hangs up without asking anything.
    if BufReader::new(&stream).read_line(&mut line)? == 0 {
        return Ok(());
    }
    let req: Request = serde_json::from_str(&line)?;
    if matches!(req, Request::Watch) {
        return tell_changes(&stream, state);
    }
    let stop = matches!(req, Request::Stop);
    let reply = handle(req, state, wake).map_err(|e| format!("{e:#}"));
    serde_json::to_writer(&stream, &reply)?;
    (&stream).write_all(b"\n")?;
    if stop {
        log("stopping");
        let _ = std::fs::remove_file(socket_path());
        // Jobs run in their own processes and finish on their own.
        std::process::exit(0);
    }
    Ok(())
}

/// Writes a line now and each time the database or `state` changes, until the client hangs up.
/// Agent runs write from their own processes, so their changes come with no request to notice
/// them by. SQLite's `data_version` counts commits by every other connection, so checking it twice
/// a second catches everyone's without reading any data.
fn tell_changes(mut stream: &UnixStream, state: &Mutex<State>) -> Result<()> {
    let conn = db::open(&config::db_path())?;
    // Waiting for the client to hang up is also the pause between checks.
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    let mut last = None;
    loop {
        let version: i64 = conn.pragma_query_value(None, "data_version", |r| r.get(0))?;
        let now = Some((version, state.lock().unwrap().clone()));
        if now != last {
            stream.write_all(b"\n")?;
            last = now;
        }
        match stream.read(&mut [0; 1]) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

fn handle(req: Request, state: &Mutex<State>, wake: &Sender<Sender<()>>) -> Result<Value> {
    let conn = db::open(&config::db_path())?;
    let set_paused = |paused: bool| -> Result<()> {
        match paused {
            true => db::set_meta(&conn, "paused", "1")?,
            false => db::delete_meta(&conn, "paused")?,
        }
        state.lock().unwrap().paused = paused;
        Ok(())
    };
    Ok(match req {
        Request::View => json!(View {
            data: db::data(&conn)?,
            state: state.lock().unwrap().clone(),
        }),
        Request::Watch => bail!("watch keeps its connection; serve handles it"),
        Request::Status => json!(state.lock().unwrap().clone()),
        Request::Sync => {
            let (done, wait) = mpsc::channel();
            wake.send(done)?;
            wait.recv()?;
            if let Some(e) = state.lock().unwrap().error.clone() {
                bail!(e);
            }
            Value::Null
        }
        Request::Pause => json!(set_paused(true)?),
        Request::Resume => {
            set_paused(false)?;
            // Catch up now: anything that arrived while paused is drafted, within the limits.
            // Nobody waits for that round.
            json!(wake.send(mpsc::channel().0)?)
        }
        Request::Stop => Value::Null,
        Request::Set { task_id, field } => json!(db::set(&conn, task_id, &field)?),
        Request::Choose { finding } => json!(db::update_choice(&conn, &finding)?),
        Request::Draft { task_id } => {
            let cfg = Config::load()?;
            let row = queue::load(&conn, &cfg, now())?
                .into_iter()
                .find(|r| r.task.id == task_id)
                .context("task is gone")?;
            let kind = row.facts.job_kind().context(status::NOTHING_TO_ANSWER)?;
            let id = jobs::enqueue(&conn, &row.task, kind)?.context("the agent is already on it")?;
            jobs::spawn(id)?;
            json!(kind)
        }
        Request::Send { task_id, job_id } => {
            let task = db::task(&conn, task_id)?.context("task is gone")?;
            json!(send::send(&conn, &task, &db::job(&conn, job_id)?)?)
        }
        Request::Add { url } => json!(sync::add(&conn, &url)?),
        Request::Stats => json!(stats::report(&conn, now())?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_one_json_line() {
        let r = serde_json::to_string(&Request::Set {
            task_id: 3,
            field: Field::DoneAt(None),
        })
        .unwrap();
        assert_eq!(r, r#"{"op":"set","task_id":3,"field":{"DoneAt":null}}"#);
        let back: Request = serde_json::from_str(&r).unwrap();
        assert!(matches!(back, Request::Set { task_id: 3, .. }));
        let err: Result<Value, String> = Err("nope".into());
        assert_eq!(serde_json::to_string(&err).unwrap(), r#"{"Err":"nope"}"#);
    }
}
