pub mod theme;
mod view;

use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::ListState;

use crate::config::Config;
use crate::daemon::{self, Request, State, View};
use crate::db::{Field, Finding};
use crate::jobs;
use crate::queue::{self, Row};
use crate::status::{self, Status, Tab};
use crate::util::{Ts, fmt_ts, now, ts};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Filter,
    Command,
    Help,
    /// `:stats`; any key closes it.
    Stats,
    /// Waiting for y or n; nothing else answers.
    Confirm,
    /// Waiting for a rejection reason key.
    Reason,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Overview,
    Draft,
    Explanation,
    Activity,
    History,
    Log,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Section::Overview,
        Section::Draft,
        Section::Explanation,
        Section::Activity,
        Section::History,
        Section::Log,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::Overview => "Overview",
            Section::Draft => "Draft",
            Section::Explanation => "Explanation",
            Section::Activity => "Activity",
            Section::History => "History",
            Section::Log => "Log",
        }
    }
}

/// The full-screen view of one task, opened with Enter.
pub struct Detail {
    pub task_id: i64,
    pub section: Section,
    pub scroll: u16,
    /// Selected finding in the Draft section.
    pub finding: usize,
    /// Scroll the selected finding into view on the next draw.
    pub reveal: bool,
}

/// Something that needs y/n before it happens.
pub enum Action {
    Send { task_id: i64, job_id: i64 },
}

/// A request that talks to GitHub and takes seconds, so it runs off the main thread and the
/// screen keeps drawing; the corner shows `label` meanwhile.
struct Busy {
    label: &'static str,
    done: Receiver<Result<Done>>,
}

/// What a `Busy` request answered.
enum Done {
    Sent(usize),
    Added(i64),
}

/// Something that needs the whole terminal: the TUI steps aside until it exits.
enum Suspend {
    Edit { finding: Box<Finding>, job_id: i64 },
    Claude { session: String, dir: PathBuf },
}

pub struct App {
    pub cfg: Config,
    pub palette: &'static theme::Palette,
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
    /// The question and action while `Mode::Confirm`.
    pub confirm: Option<(String, Action)>,
    /// Task cut with `dd`, waiting for `p`/`P`.
    pub cut: Option<i64>,
    pending: Option<char>,
    suspend: Option<Suspend>,
    busy: Option<Busy>,
    /// Each entry restores the fields one action changed.
    undo: Vec<Vec<(i64, Field)>>,
    /// The service's state, as of the last reload.
    pub service: State,
    /// Why the service can't be reached, when the last reload or `watch_service` failed.
    pub service_error: Option<String>,
    pub logins: Vec<String>,
    pub synced_at: Option<Ts>,
    pub spent_today: f64,
    /// What `:stats` shows, computed when opened.
    pub stats: Vec<(String, String)>,
    pub now: Ts,
    quit: bool,
}

pub fn run(cfg: Config) -> Result<()> {
    let mut app = App {
        palette: cfg.theme.palette(),
        cfg,
        rows: vec![],
        tab: Tab::WaitingOnYou,
        cursor: 0,
        list_state: ListState::default(),
        expanded: HashSet::new(),
        wide: false,
        mode: Mode::Normal,
        input: String::new(),
        filter: String::new(),
        message: None,
        detail: None,
        confirm: None,
        cut: None,
        pending: None,
        suspend: None,
        busy: None,
        undo: vec![],
        service: State::default(),
        service_error: None,
        logins: vec![],
        synced_at: None,
        spent_today: 0.0,
        stats: vec![],
        now: now(),
        quit: false,
    };
    app.reload()?;

    let changes = watch_service();
    let mut terminal = ratatui::init();
    let result = (|| -> Result<()> {
        let mut last_reload = Instant::now();
        while !app.quit {
            // Reload when the service says something changed, and each minute anyway: statuses
            // also depend on the time, as when a snooze ends. If the service stopped, keep showing
            // the last answer and say so.
            let mut reload = last_reload.elapsed() > Duration::from_secs(60);
            for change in changes.try_iter() {
                match change {
                    Ok(()) => reload = true,
                    Err(e) => app.service_error = Some(e),
                }
            }
            if reload {
                app.service_error = app.reload().err().map(|e| format!("{e:#}"));
                last_reload = Instant::now();
            }
            if let Err(e) = app.finish_busy() {
                app.message = Some(format!("error: {e:#}"));
            }
            app.now = now();
            terminal.draw(|f| view::draw(f, &mut app))?;
            // Draw more often while the spinner turns.
            let tick = if app.activity().is_empty() { 250 } else { 100 };
            if event::poll(Duration::from_millis(tick))?
                && let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
                && let Err(e) = app.on_key(k)
            {
                app.message = Some(format!("error: {e:#}"));
            }
            if let Some(s) = app.suspend.take() {
                ratatui::restore();
                let r = app.run_suspended(s);
                terminal = ratatui::init();
                terminal.clear()?;
                if let Err(e) = r {
                    app.message = Some(format!("error: {e:#}"));
                }
                app.service_error = app.reload().err().map(|e| format!("{e:#}"));
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}

/// `Ok` each time the service says something changed, `Err` when it can't be reached; then it
/// tries again every 2 seconds.
fn watch_service() -> Receiver<Result<(), String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let Err(e) = daemon::watch(|| {
                let _ = tx.send(Ok(()));
            });
            if tx.send(Err(format!("{e:#}"))).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    rx
}

/// The service answers when the sync is done, so ask on another thread. The corner shows it
/// syncing meanwhile, and the header any failure.
fn sync() {
    std::thread::spawn(|| daemon::call::<()>(&Request::Sync));
}

impl App {
    fn reload(&mut self) -> Result<()> {
        let keep = self.selected().map(|r| r.task.id);
        self.now = now();
        let view: View = daemon::call(&Request::View)?;
        self.service = view.state;
        let meta = |key: String| view.data.meta.get(&key).cloned();
        self.logins = self
            .cfg
            .hosts
            .iter()
            .filter_map(|h| meta(format!("login:{h}")).map(|l| format!("{l}@{h}")))
            .collect();
        self.synced_at = self
            .cfg
            .hosts
            .iter()
            .filter_map(|h| meta(format!("synced:{h}")))
            .filter_map(|s| ts(&s))
            .min();
        self.rows = queue::rows(view.data, &self.cfg, self.now);
        self.spent_today = queue::spent_today(&self.rows, self.now);
        if let Some(id) = keep
            && let Some(pos) = self.visible().iter().position(|&i| self.rows[i].task.id == id)
        {
            self.cursor = pos;
        }
        self.cursor = self.cursor.min(self.visible().len().saturating_sub(1));
        Ok(())
    }

    /// What's in progress, for the corner: your own request, a sync, and drafts.
    pub fn activity(&self) -> Vec<String> {
        let drafting = self.rows.iter().filter(|r| r.jobs.iter().any(|j| j.active())).count();
        [
            self.busy.as_ref().map(|b| b.label.to_string()),
            self.service.syncing.then(|| "syncing".to_string()),
            (drafting > 0).then(|| format!("drafting {drafting}")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// One at a time, so a second `S` can't send the same comments while the first is on its way.
    fn in_background(&mut self, label: &'static str, work: impl FnOnce() -> Result<Done> + Send + 'static) {
        if let Some(b) = &self.busy {
            self.message = Some(format!("still {}…", b.label));
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(work()));
        self.busy = Some(Busy { label, done: rx });
    }

    /// Shows what the `Busy` request answered, once it has.
    fn finish_busy(&mut self) -> Result<()> {
        let Some(b) = &self.busy else { return Ok(()) };
        let done = match b.done.try_recv() {
            Ok(done) => done,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(anyhow!("{} stopped without an answer", b.label)),
        };
        self.busy = None;
        match done? {
            Done::Sent(n) => {
                self.message = Some(format!(
                    "sent {n} comments as a pending review; submit it on GitHub (o opens it)"
                ));
                self.reload()
            }
            Done::Added(id) => {
                self.reload()?;
                let Some(tab) = self.rows.iter().find(|r| r.task.id == id).and_then(|r| r.tab) else {
                    self.message = Some(status::NOTHING_TO_ANSWER.into());
                    return Ok(());
                };
                self.tab = tab;
                self.cursor = self
                    .visible()
                    .iter()
                    .position(|&i| self.rows[i].task.id == id)
                    .unwrap_or(0);
                self.message = Some("added; a asks the agent for a draft".into());
                Ok(())
            }
        }
    }

    /// Indexes into `rows` of the current tab's tasks, in the user's order.
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.tab == Some(self.tab))
            .filter(|(_, r)| {
                needle.is_empty()
                    || format!(
                        "{} {} {} {} {} {}",
                        r.task.key(),
                        r.task.pr.title,
                        r.task.pr.author,
                        r.status.label(),
                        r.draft_label(),
                        crate::status::pr_state(&r.task.pr)
                    )
                    .to_lowercase()
                    .contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn count(&self, tab: Tab) -> usize {
        self.rows.iter().filter(|r| r.tab == Some(tab)).count()
    }

    pub fn selected(&self) -> Option<&Row> {
        self.visible().get(self.cursor).map(|&i| &self.rows[i])
    }

    pub fn detail_row(&self) -> Option<&Row> {
        let id = self.detail.as_ref()?.task_id;
        self.rows.iter().find(|r| r.task.id == id)
    }

    /// The task keys act on: the open detail view's, else the cursor's.
    fn current(&self) -> Option<&Row> {
        if self.detail.is_some() {
            self.detail_row()
        } else {
            self.selected()
        }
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
        }
        for (id, field) in changes {
            daemon::call::<()>(&Request::Set { task_id: id, field })?;
        }
        self.undo.push(inverse);
        self.reload()
    }

    fn on_key(&mut self, k: KeyEvent) -> Result<()> {
        self.message = None;
        match self.mode {
            Mode::Help | Mode::Stats => {
                self.mode = Mode::Normal;
                return Ok(());
            }
            Mode::Filter | Mode::Command => return self.on_input_key(k),
            Mode::Confirm => return self.on_confirm_key(k),
            Mode::Reason => return self.on_reason_key(k),
            Mode::Normal => {}
        }
        // Keys that work the same in the list and in the detail view.
        match k.code {
            KeyCode::Char('a') => return self.start_job(),
            KeyCode::Char('S') => return self.ask_send(),
            KeyCode::Char('c') => return self.continue_in_claude(),
            KeyCode::Char('R') => {
                sync();
                return Ok(());
            }
            _ => {}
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
                    // Open on the draft when there is one: that's what needs deciding.
                    let section = if r.draft_job().is_some() {
                        Section::Draft
                    } else {
                        Section::Overview
                    };
                    self.detail = Some(Detail {
                        task_id: r.task.id,
                        section,
                        scroll: 0,
                        finding: 0,
                        reveal: true,
                    });
                }
            }
            (_, KeyCode::Char('w')) => self.wide = !self.wide,
            (_, KeyCode::Char('o')) => self.open(self.selected().map(|r| r.task.pr.url.clone())),
            (_, KeyCode::Char('x')) => self.toggle_done()?,
            (_, KeyCode::Char('s')) => self.toggle_snooze()?,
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
        let findings = self.detail_row().map(|r| r.findings.len()).unwrap_or(0);
        let Some(d) = self.detail.as_mut() else { return Ok(()) };
        let idx = Section::ALL.iter().position(|s| *s == d.section).unwrap_or(0);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let in_draft = d.section == Section::Draft && findings > 0;
        match (pending, k.code) {
            (Some('y'), KeyCode::Char('y')) => {
                let url = self.detail_row().map(|r| r.task.pr.url.clone());
                self.copy_link(url);
            }
            (Some('g'), KeyCode::Char('g')) => {
                d.scroll = 0;
                d.finding = 0;
                d.reveal = true;
            }
            (_, KeyCode::Char(c @ ('y' | 'g'))) => self.pending = Some(c),
            (_, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace) => self.close_detail()?,
            (_, KeyCode::Tab) => {
                d.section = Section::ALL[(idx + 1) % Section::ALL.len()];
                d.scroll = 0;
            }
            (_, KeyCode::BackTab) => {
                d.section = Section::ALL[(idx + Section::ALL.len() - 1) % Section::ALL.len()];
                d.scroll = 0;
            }
            (_, KeyCode::Char(c @ '1'..='9')) => {
                if let Some(s) = Section::ALL.get(c as usize - '1' as usize) {
                    d.section = *s;
                    d.scroll = 0;
                }
            }
            (_, KeyCode::Char('j') | KeyCode::Down) if in_draft => {
                d.finding = (d.finding + 1).min(findings - 1);
                d.reveal = true;
            }
            (_, KeyCode::Char('k') | KeyCode::Up) if in_draft => {
                d.finding = d.finding.saturating_sub(1);
                d.reveal = true;
            }
            (_, KeyCode::Char(' ')) if in_draft => self.toggle_post()?,
            (_, KeyCode::Char('e')) if in_draft => {
                if let Some((finding, job_id)) = self.selected_finding() {
                    self.suspend = Some(Suspend::Edit {
                        finding: Box::new(finding),
                        job_id,
                    });
                }
            }
            (_, KeyCode::Char('r')) if in_draft => {
                if self.selected_finding().is_some() {
                    self.mode = Mode::Reason;
                }
            }
            (_, KeyCode::Char('d')) if ctrl => d.scroll = d.scroll.saturating_add(10),
            (_, KeyCode::Char('u')) if ctrl => d.scroll = d.scroll.saturating_sub(10),
            (_, KeyCode::Char('j') | KeyCode::Down) => d.scroll = d.scroll.saturating_add(1),
            (_, KeyCode::Char('k') | KeyCode::Up) => d.scroll = d.scroll.saturating_sub(1),
            (_, KeyCode::PageDown) => d.scroll = d.scroll.saturating_add(10),
            (_, KeyCode::PageUp) => d.scroll = d.scroll.saturating_sub(10),
            (_, KeyCode::Char('G')) => {
                d.scroll = u16::MAX / 2;
                d.finding = findings.saturating_sub(1);
                d.reveal = true;
            }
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

    fn selected_finding(&self) -> Option<(Finding, i64)> {
        let row = self.detail_row()?;
        let f = row.findings.get(self.detail.as_ref()?.finding)?;
        Some((f.clone(), f.job_id))
    }

    fn save_finding(&mut self, f: &Finding) -> Result<()> {
        daemon::call::<()>(&Request::Choose {
            finding: Box::new(f.clone()),
        })?;
        self.reload()
    }

    fn toggle_post(&mut self) -> Result<()> {
        let Some((mut f, _)) = self.selected_finding() else {
            return Ok(());
        };
        f.post = !f.post;
        if f.post {
            f.reason = None;
        }
        self.save_finding(&f)
    }

    fn on_reason_key(&mut self, k: KeyEvent) -> Result<()> {
        self.mode = Mode::Normal;
        let reason = match k.code {
            KeyCode::Char('w') => "wrong",
            KeyCode::Char('i') => "intentional",
            KeyCode::Char('n') => "not now",
            KeyCode::Char('t') => "taste",
            _ => return Ok(()),
        };
        let Some((mut f, _)) = self.selected_finding() else {
            return Ok(());
        };
        f.reason = Some(reason.into());
        f.post = false;
        self.save_finding(&f)
    }

    fn on_confirm_key(&mut self, k: KeyEvent) -> Result<()> {
        // Only an explicit y sends; n or Esc cancels; anything else keeps asking.
        match k.code {
            KeyCode::Char('y') => {
                self.mode = Mode::Normal;
                if let Some((_, action)) = self.confirm.take() {
                    self.act(action)?;
                }
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.confirm = None;
                self.message = Some("nothing sent".into());
            }
            _ => {}
        }
        Ok(())
    }

    fn act(&mut self, action: Action) -> Result<()> {
        match action {
            Action::Send { task_id, job_id } => {
                self.in_background("sending", move || {
                    Ok(Done::Sent(daemon::call(&Request::Send { task_id, job_id })?))
                });
                Ok(())
            }
        }
    }

    fn ask_send(&mut self) -> Result<()> {
        let Some(row) = self.current() else { return Ok(()) };
        let Some(job) = row.draft_job() else {
            self.message = Some("no draft yet; a asks the agent for one".into());
            return Ok(());
        };
        let n = row.findings.iter().filter(|f| f.post && f.sent_at.is_none()).count();
        if n == 0 {
            self.message = Some("nothing is checked to send".into());
            return Ok(());
        }
        let stale = if job.head_sha != row.task.pr.head_sha {
            "The draft is for an older commit. "
        } else {
            ""
        };
        let question = format!("{stale}Send {n} comments to {} as a pending review?", row.task.key());
        self.confirm = Some((
            question,
            Action::Send {
                task_id: row.task.id,
                job_id: job.id,
            },
        ));
        self.mode = Mode::Confirm;
        Ok(())
    }

    fn start_job(&mut self) -> Result<()> {
        let Some(row) = self.current() else { return Ok(()) };
        let kind: String = daemon::call(&Request::Draft { task_id: row.task.id })?;
        self.message = Some(format!("drafting a {kind}; the status changes when it's ready"));
        self.reload()
    }

    fn continue_in_claude(&mut self) -> Result<()> {
        let Some(row) = self.current() else { return Ok(()) };
        let job = row
            .jobs
            .iter()
            .rev()
            .find(|j| j.session_id.is_some() && j.clone_dir.is_some());
        match job {
            Some(j) => {
                self.suspend = Some(Suspend::Claude {
                    session: j.session_id.clone().unwrap(),
                    dir: PathBuf::from(j.clone_dir.clone().unwrap()),
                });
            }
            None => self.message = Some("no agent session to continue yet; a starts one".into()),
        }
        Ok(())
    }

    fn run_suspended(&mut self, s: Suspend) -> Result<()> {
        match s {
            Suspend::Edit { mut finding, job_id } => {
                let path = jobs::job_dir(job_id).join(format!("edit-{}.md", finding.n));
                std::fs::create_dir_all(path.parent().unwrap())?;
                std::fs::write(&path, finding.body())?;
                let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vi".into());
                // $EDITOR may carry arguments ("code -w"), so let the shell split it.
                let status = Command::new("sh")
                    .arg("-c")
                    .arg(format!("{editor} \"$1\""))
                    .arg("sh")
                    .arg(&path)
                    .status()?;
                if !status.success() {
                    anyhow::bail!("{editor} exited with {status}");
                }
                let text = std::fs::read_to_string(&path)?.trim_end().to_string();
                if text != finding.body().trim_end() {
                    // Editing back to the agent's text undoes the edit.
                    finding.edited = (text != finding.comment.trim_end()).then_some(text);
                    finding.post = true;
                    finding.reason = None;
                }
                self.save_finding(&finding)
            }
            Suspend::Claude { session, dir } => {
                println!(
                    "Continuing the agent's session in {} (exit Claude to come back)…",
                    dir.display()
                );
                Command::new(&self.cfg.engine.command)
                    .arg("--resume")
                    .arg(session)
                    .current_dir(dir)
                    .status()?;
                Ok(())
            }
        }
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
            "sync" => sync(),
            "pause" => {
                daemon::call::<()>(&Request::Pause)?;
                self.message = Some("paused: no automatic syncs or drafts until :resume".into());
            }
            "resume" => {
                daemon::call::<()>(&Request::Resume)?;
                self.message = Some("resumed; drafting what arrived while paused".into());
            }
            "add" => {
                let url = arg.trim().to_string();
                self.in_background("adding", move || Ok(Done::Added(daemon::call(&Request::Add { url })?)));
            }
            "help" => self.mode = Mode::Help,
            "stats" => {
                self.stats = daemon::call(&Request::Stats)?;
                self.mode = Mode::Stats;
            }
            "" => {}
            _ => {
                self.message = Some(format!(
                    "unknown command :{name} (try :add <url>, :sync, :pause, :resume, :stats, :q)"
                ))
            }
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
        for (id, field) in group {
            daemon::call::<()>(&Request::Set { task_id: id, field })?;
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
        let (cmd, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
            ("pbcopy", &[])
        } else {
            ("xclip", &["-selection", "clipboard"])
        };
        let ok = Command::new(cmd)
            .args(args)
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
            format!("couldn't run {cmd}")
        });
    }
}
