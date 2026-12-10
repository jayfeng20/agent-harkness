mod view;

use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::ListState;
use rusqlite::Connection;

use crate::config::{self, Config};
use crate::db::{self, Field};
use crate::queue::{self, Row};
use crate::status::{Status, Tab};
use crate::sync;
use crate::util::{Ts, fmt_ts, now, ts};

#[derive(Default)]
pub struct SyncInfo {
    pub running: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Filter,
    Command,
    Help,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Overview,
    Activity,
    History,
}

impl Section {
    pub const ALL: [Section; 3] = [Section::Overview, Section::Activity, Section::History];

    pub fn title(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Activity => "Activity",
            Section::History => "History",
        }
    }
}

/// The full-screen view of one task, opened with Enter.
pub struct Detail {
    pub task_id: i64,
    pub section: Section,
    pub scroll: u16,
}

pub struct App {
    pub cfg: Config,
    conn: Connection,
    pub rows: Vec<Row>,
    pub tab: Tab,
    /// Index into `visible()`.
    pub cursor: usize,
    pub list_state: ListState,
    pub expanded: HashSet<i64>,
    /// Show whole titles instead of cutting them at `title_max`.
    pub wide: bool,
    pub mode: Mode,
    pub input: String,
    pub filter: String,
    pub message: Option<String>,
    pub detail: Option<Detail>,
    /// Task cut with `dd`, waiting for `p`/`P`.
    pub cut: Option<i64>,
    pending: Option<char>,
    /// Each entry restores the fields one action changed.
    undo: Vec<Vec<(i64, Field)>>,
    pub sync: Arc<Mutex<SyncInfo>>,
    sync_now: Sender<()>,
    pub logins: Vec<String>,
    pub synced_at: Option<Ts>,
    pub now: Ts,
    quit: bool,
}

pub fn run(cfg: Config) -> Result<()> {
    let conn = db::open(&config::db_path())?;
    let sync = Arc::new(Mutex::new(SyncInfo::default()));
    let sync_now = spawn_sync(cfg.clone(), sync.clone());
    let mut app = App {
        cfg,
        conn,
        rows: vec![],
        tab: Tab::NeedsYou,
        cursor: 0,
        list_state: ListState::default(),
        expanded: HashSet::new(),
        wide: false,
        mode: Mode::Normal,
        input: String::new(),
        filter: String::new(),
        message: None,
        detail: None,
        cut: None,
        pending: None,
        undo: vec![],
        sync,
        sync_now,
        logins: vec![],
        synced_at: None,
        now: now(),
        quit: false,
    };
    app.reload()?;

    let mut terminal = ratatui::init();
    let result = (|| -> Result<()> {
        let mut last_reload = std::time::Instant::now();
        while !app.quit {
            // Another thread or process may have written; re-read about once a second.
            if last_reload.elapsed() > Duration::from_secs(1) {
                app.reload()?;
                last_reload = std::time::Instant::now();
            }
            terminal.draw(|f| view::draw(f, &mut app))?;
            if event::poll(Duration::from_millis(250))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
                && let Err(e) = app.on_key(k)
            {
                app.message = Some(format!("error: {e:#}"));
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

fn spawn_sync(cfg: Config, info: Arc<Mutex<SyncInfo>>) -> Sender<()> {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let conn = match db::open(&config::db_path()) {
            Ok(c) => c,
            Err(e) => {
                info.lock().unwrap().error = Some(format!("{e:#}"));
                return;
            }
        };
        loop {
            info.lock().unwrap().running = true;
            let errors: Vec<String> = cfg
                .hosts
                .iter()
                .filter_map(|h| sync::sync_host(&conn, h).err().map(|e| format!("{h}: {e:#}")))
                .collect();
            {
                let mut i = info.lock().unwrap();
                i.running = false;
                i.error = (!errors.is_empty()).then(|| errors.join("; "));
            }
            match rx.recv_timeout(Duration::from_secs(cfg.poll_seconds)) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    tx
}

impl App {
    fn reload(&mut self) -> Result<()> {
        let keep = self.selected().map(|r| r.task.id);
        self.now = now();
        self.rows = queue::load(&self.conn, &self.cfg, self.now)?;
        self.logins = self
            .cfg
            .hosts
            .iter()
            .filter_map(|h| {
                db::get_meta(&self.conn, &format!("login:{h}"))
                    .ok()
                    .flatten()
                    .map(|l| format!("{l}@{h}"))
            })
            .collect();
        self.synced_at = self
            .cfg
            .hosts
            .iter()
            .filter_map(|h| db::get_meta(&self.conn, &format!("synced:{h}")).ok().flatten())
            .filter_map(|s| ts(&s))
            .min();
        if let Some(id) = keep
            && let Some(pos) = self.visible().iter().position(|&i| self.rows[i].task.id == id)
        {
            self.cursor = pos;
        }
        self.cursor = self.cursor.min(self.visible().len().saturating_sub(1));
        Ok(())
    }

    /// Indexes into `rows` of the current tab's tasks, in the user's order.
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.tab == self.tab)
            .filter(|(_, r)| {
                needle.is_empty()
                    || format!(
                        "{} {} {} {}",
                        r.task.key(),
                        r.task.pr.title,
                        r.task.pr.author,
                        r.status.label()
                    )
                    .to_lowercase()
                    .contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn count(&self, tab: Tab) -> usize {
        self.rows.iter().filter(|r| r.tab == tab).count()
    }

    pub fn selected(&self) -> Option<&Row> {
        self.visible().get(self.cursor).map(|&i| &self.rows[i])
    }

    pub fn detail_row(&self) -> Option<&Row> {
        let id = self.detail.as_ref()?.task_id;
        self.rows.iter().find(|r| r.task.id == id)
    }

    /// Applies field changes and records how to undo them.
    fn change(&mut self, changes: Vec<(i64, Field)>) -> Result<()> {
        let mut inverse = vec![];
        for (id, field) in &changes {
            let Some(row) = self.rows.iter().find(|r| r.task.id == *id) else {
                continue;
            };
            let t = &row.task;
            inverse.push((
                *id,
                match field {
                    Field::Rank(_) => Field::Rank(t.rank),
                    Field::DoneAt(_) => Field::DoneAt(t.done_at.clone()),
                    Field::SnoozeUntil(_) => Field::SnoozeUntil(t.snooze_until.clone()),
                    Field::SeenAt(_) => Field::SeenAt(t.seen_at.clone()),
                },
            ));
            db::set(&self.conn, *id, field)?;
        }
        self.undo.push(inverse);
        self.reload()
    }

    fn on_key(&mut self, k: KeyEvent) -> Result<()> {
        self.message = None;
        match self.mode {
            Mode::Help => {
                self.mode = Mode::Normal;
                return Ok(());
            }
            Mode::Filter | Mode::Command => return self.on_input_key(k),
            Mode::Normal => {}
        }
        if self.detail.is_some() {
            return self.on_detail_key(k);
        }
        let pending = self.pending.take();
        let n = self.visible().len();
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match (pending, k.code) {
            (Some('d'), KeyCode::Char('d')) => {
                self.cut = self.selected().map(|r| r.task.id);
                if let Some(r) = self.selected() {
                    self.message = Some(format!("cut {}; p pastes below, P above", r.task.key()));
                }
            }
            (Some('g'), KeyCode::Char('g')) => self.cursor = 0,
            (Some('y'), KeyCode::Char('y')) => self.copy_link(self.selected().map(|r| r.task.pr.url.clone())),
            (_, KeyCode::Char(c @ ('d' | 'g' | 'y'))) => self.pending = Some(c),
            (_, KeyCode::Char('q')) => self.quit = true,
            (_, KeyCode::Esc) => {
                self.filter.clear();
                self.cut = None;
            }
            (_, KeyCode::Down) if alt => self.move_task(1)?,
            (_, KeyCode::Up) if alt => self.move_task(-1)?,
            (_, KeyCode::Char('j') | KeyCode::Down) => self.cursor = (self.cursor + 1).min(n.saturating_sub(1)),
            (_, KeyCode::Char('k') | KeyCode::Up) => self.cursor = self.cursor.saturating_sub(1),
            (_, KeyCode::Char('G')) => self.cursor = n.saturating_sub(1),
            (_, KeyCode::Char('J')) => self.move_task(1)?,
            (_, KeyCode::Char('K')) => self.move_task(-1)?,
            (_, KeyCode::Char('p')) => self.paste(true)?,
            (_, KeyCode::Char('P')) => self.paste(false)?,
            (_, KeyCode::Char('u')) => self.undo()?,
            (_, KeyCode::Tab) => self.switch_tab(1),
            (_, KeyCode::BackTab) => self.switch_tab(-1),
            (_, KeyCode::Char(' ')) => self.toggle_expand(None),
            (_, KeyCode::Char('l') | KeyCode::Right) => self.toggle_expand(Some(true)),
            (_, KeyCode::Char('h') | KeyCode::Left) => self.toggle_expand(Some(false)),
            (_, KeyCode::Enter) => {
                if let Some(r) = self.selected() {
                    self.detail = Some(Detail {
                        task_id: r.task.id,
                        section: Section::Overview,
                        scroll: 0,
                    });
                }
            }
            (_, KeyCode::Char('w')) => self.wide = !self.wide,
            (_, KeyCode::Char('o')) => self.open(self.selected().map(|r| r.task.pr.url.clone())),
            (_, KeyCode::Char('x')) => self.toggle_done()?,
            (_, KeyCode::Char('s')) => self.toggle_snooze()?,
            (_, KeyCode::Char('R')) => {
                let _ = self.sync_now.send(());
                self.message = Some("syncing…".into());
            }
            (_, KeyCode::Char('/')) => {
                self.mode = Mode::Filter;
                self.input = self.filter.clone();
            }
            (_, KeyCode::Char(':')) => {
                self.mode = Mode::Command;
                self.input.clear();
            }
            (_, KeyCode::Char('?')) => self.mode = Mode::Help,
            _ => {}
        }
        Ok(())
    }

    fn on_detail_key(&mut self, k: KeyEvent) -> Result<()> {
        let pending = self.pending.take();
        let Some(d) = self.detail.as_mut() else { return Ok(()) };
        let idx = Section::ALL.iter().position(|s| *s == d.section).unwrap_or(0);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match (pending, k.code) {
            (Some('y'), KeyCode::Char('y')) => {
                let url = self.detail_row().map(|r| r.task.pr.url.clone());
                self.copy_link(url);
            }
            (Some('g'), KeyCode::Char('g')) => d.scroll = 0,
            (_, KeyCode::Char(c @ ('y' | 'g'))) => self.pending = Some(c),
            (_, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace) => self.close_detail()?,
            (_, KeyCode::Tab) => d.section = Section::ALL[(idx + 1) % Section::ALL.len()],
            (_, KeyCode::BackTab) => d.section = Section::ALL[(idx + Section::ALL.len() - 1) % Section::ALL.len()],
            (_, KeyCode::Char(c @ '1'..='9')) => {
                if let Some(s) = Section::ALL.get(c as usize - '1' as usize) {
                    d.section = *s;
                    d.scroll = 0;
                }
            }
            (_, KeyCode::Char('d')) if ctrl => d.scroll = d.scroll.saturating_add(10),
            (_, KeyCode::Char('u')) if ctrl => d.scroll = d.scroll.saturating_sub(10),
            (_, KeyCode::Char('j') | KeyCode::Down) => d.scroll = d.scroll.saturating_add(1),
            (_, KeyCode::Char('k') | KeyCode::Up) => d.scroll = d.scroll.saturating_sub(1),
            (_, KeyCode::PageDown) => d.scroll = d.scroll.saturating_add(10),
            (_, KeyCode::PageUp) => d.scroll = d.scroll.saturating_sub(10),
            (_, KeyCode::Char('G')) => d.scroll = u16::MAX / 2,
            (_, KeyCode::Char('o')) => {
                let url = self.detail_row().map(|r| r.task.pr.url.clone());
                self.open(url);
            }
            (_, KeyCode::Char('?')) => self.mode = Mode::Help,
            _ => {}
        }
        Ok(())
    }

    /// Leaving the detail view counts as having seen everything in it.
    fn close_detail(&mut self) -> Result<()> {
        if let Some(d) = self.detail.take() {
            self.change(vec![(d.task_id, Field::SeenAt(Some(fmt_ts(now()))))])?;
        }
        Ok(())
    }

    fn on_input_key(&mut self, k: KeyEvent) -> Result<()> {
        match k.code {
            KeyCode::Esc => {
                if self.mode == Mode::Filter {
                    self.filter.clear();
                }
                self.mode = Mode::Normal;
            }
            KeyCode::Enter => {
                let mode = self.mode;
                self.mode = Mode::Normal;
                if mode == Mode::Command {
                    let cmd = std::mem::take(&mut self.input);
                    self.command(cmd.trim())?;
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => self.input.push(c),
            _ => {}
        }
        if self.mode == Mode::Filter {
            self.filter = self.input.clone();
            self.cursor = 0;
        }
        Ok(())
    }

    fn command(&mut self, cmd: &str) -> Result<()> {
        let (name, arg) = cmd.split_once(' ').unwrap_or((cmd, ""));
        match name {
            "q" | "quit" => self.quit = true,
            "sync" => {
                let _ = self.sync_now.send(());
                self.message = Some("syncing…".into());
            }
            "add" => {
                let id = sync::add(&self.conn, arg.trim())?;
                self.reload()?;
                self.tab = self
                    .rows
                    .iter()
                    .find(|r| r.task.id == id)
                    .map(|r| r.tab)
                    .unwrap_or(self.tab);
                self.cursor = self
                    .visible()
                    .iter()
                    .position(|&i| self.rows[i].task.id == id)
                    .unwrap_or(0);
                self.message = Some("added".into());
            }
            "help" => self.mode = Mode::Help,
            "" => {}
            _ => self.message = Some(format!("unknown command :{name} (try :add <url>, :sync, :q)")),
        }
        Ok(())
    }

    fn switch_tab(&mut self, step: i32) {
        let i = Tab::ALL.iter().position(|t| *t == self.tab).unwrap_or(0) as i32;
        self.tab = Tab::ALL[(i + step).rem_euclid(Tab::ALL.len() as i32) as usize];
        self.cursor = 0;
    }

    fn toggle_expand(&mut self, open: Option<bool>) {
        let Some(id) = self.selected().map(|r| r.task.id) else {
            return;
        };
        let open = open.unwrap_or(!self.expanded.contains(&id));
        if open {
            self.expanded.insert(id);
        } else {
            self.expanded.remove(&id);
        }
    }

    fn move_task(&mut self, step: i32) -> Result<()> {
        let vis = self.visible();
        let target = self.cursor as i32 + step;
        if vis.is_empty() || target < 0 || target as usize >= vis.len() {
            return Ok(());
        }
        let (a, b) = (&self.rows[vis[self.cursor]].task, &self.rows[vis[target as usize]].task);
        let changes = vec![(a.id, Field::Rank(b.rank)), (b.id, Field::Rank(a.rank))];
        self.cursor = target as usize;
        self.change(changes)
    }

    /// Moves the cut task just below (or above) the cursor.
    fn paste(&mut self, below: bool) -> Result<()> {
        let Some(cut) = self.cut.take() else { return Ok(()) };
        let vis: Vec<usize> = self
            .visible()
            .into_iter()
            .filter(|&i| self.rows[i].task.id != cut)
            .collect();
        let Some(here) = self.selected().map(|r| r.task.id) else {
            return Ok(());
        };
        if here == cut {
            return Ok(());
        }
        let pos = vis.iter().position(|&i| self.rows[i].task.id == here).unwrap_or(0);
        let rank = |p: usize| self.rows[vis[p]].task.rank;
        let new_rank = if below {
            if pos + 1 < vis.len() {
                (rank(pos) + rank(pos + 1)) / 2.0
            } else {
                rank(pos) + 1.0
            }
        } else if pos > 0 {
            (rank(pos - 1) + rank(pos)) / 2.0
        } else {
            rank(pos) - 1.0
        };
        self.change(vec![(cut, Field::Rank(new_rank))])?;
        self.cursor = self
            .visible()
            .iter()
            .position(|&i| self.rows[i].task.id == cut)
            .unwrap_or(self.cursor);
        Ok(())
    }

    fn undo(&mut self) -> Result<()> {
        let Some(group) = self.undo.pop() else {
            self.message = Some("nothing to undo".into());
            return Ok(());
        };
        for (id, field) in &group {
            db::set(&self.conn, *id, field)?;
        }
        self.reload()
    }

    fn toggle_done(&mut self) -> Result<()> {
        let Some(r) = self.selected() else { return Ok(()) };
        let value = if r.status == Status::Done {
            None
        } else {
            Some(fmt_ts(now()))
        };
        let id = r.task.id;
        self.change(vec![
            (id, Field::DoneAt(value)),
            (id, Field::SeenAt(Some(fmt_ts(now())))),
        ])
    }

    fn toggle_snooze(&mut self) -> Result<()> {
        let Some(r) = self.selected() else { return Ok(()) };
        let value = if r.status == Status::Snoozed {
            None
        } else {
            Some(fmt_ts(now() + chrono::Duration::hours(self.cfg.snooze_hours)))
        };
        let id = r.task.id;
        self.change(vec![(id, Field::SnoozeUntil(value))])
    }

    fn open(&mut self, url: Option<String>) {
        let Some(url) = url else { return };
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        if Command::new(opener)
            .arg(&url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_err()
        {
            self.message = Some(format!("couldn't run {opener}"));
        }
    }

    fn copy_link(&mut self, url: Option<String>) {
        let Some(url) = url else { return };
        let copier = if cfg!(target_os = "macos") {
            ("pbcopy", vec![])
        } else {
            ("xclip", vec!["-selection", "clipboard"])
        };
        let ok = Command::new(copier.0)
            .args(&copier.1)
            .stdin(Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                c.stdin.take().unwrap().write_all(url.as_bytes())?;
                c.wait()
            })
            .is_ok_and(|s| s.success());
        self.message = Some(if ok {
            format!("copied {url}")
        } else {
            format!("couldn't run {}", copier.0)
        });
    }
}
