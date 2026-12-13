use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, List, ListItem, Paragraph, Tabs, Wrap};

use super::theme::Palette;
use super::{App, Mode, Section};
use crate::db::{Finding, Item, Task};
use crate::jobs;
use crate::queue::Row;
use crate::status::{self, Draft, Status, Tab};
use crate::util::{ago, ago_phrase, first_line, fit, truncate, ts};

// List columns, in characters. The title takes what's left, up to `title_max`.
const W_MARK: usize = 2;
const W_NUM: usize = 3;
const W_TYPE: usize = 8;
const W_PR: usize = 22;
const W_FROM: usize = 12;
const W_WAIT: usize = 7;
const W_STATUS: usize = 13;
const W_NEW: usize = 7;
const W_AGENT: usize = 18;
const W_STATE: usize = 17;
const GAPS: usize = 9;

fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

/// Popups draw over `Clear`, which resets the background, so they set the theme's again.
fn base(p: &Palette) -> Style {
    Style::new().fg(p.fg).bg(p.bg)
}

pub fn draw(f: &mut Frame, app: &mut App) {
    f.render_widget(Block::new().style(base(app.palette)), f.area());
    if app.detail.is_some() {
        draw_detail(f, app);
    } else {
        draw_list(f, app);
    }
    match app.mode {
        Mode::Help => draw_help(f, app.palette, app.detail.is_some()),
        Mode::Stats => draw_stats(f, app.palette, &app.stats),
        Mode::Confirm => draw_confirm(f, app),
        _ => {}
    }
}

fn status_style(p: &Palette, s: Status) -> Style {
    match s {
        Status::New | Status::ReReview => fg(p.info).bold(),
        Status::ToAnswer(_) => fg(p.scope).bold(),
        Status::Pending => fg(p.in_progress),
        Status::Snoozed | Status::Withdrawn | Status::Done => fg(p.faint),
    }
}

fn draft_style(p: &Palette, d: Draft) -> Style {
    match d {
        Draft::Skipped => fg(p.muted),
        Draft::Queued => fg(p.queued),
        Draft::Drafting => fg(p.in_progress),
        Draft::Ready => fg(p.completed).bold(),
        Draft::Stale => fg(p.stale),
        Draft::Failed => fg(p.failed).bold(),
    }
}

fn state_style(p: &Palette, state: &str) -> Style {
    match state {
        "ci failed" | "changes requested" => fg(p.failed),
        "approved" => fg(p.completed),
        _ => fg(p.faint),
    }
}

fn title_width(app: &App, total: usize) -> usize {
    let fixed = W_MARK + W_NUM + W_TYPE + W_PR + W_FROM + W_WAIT + W_STATUS + W_NEW + W_AGENT + W_STATE + GAPS;
    let room = total.saturating_sub(fixed).max(8);
    if app.wide { room } else { room.min(app.cfg.title_max) }
}

fn pr_label(t: &Task) -> String {
    let num = format!("#{}", t.pr.number);
    format!("{}{num}", truncate(&t.pr.repo, W_PR.saturating_sub(num.len())))
}

/// What happened, in one line.
pub fn item_summary(i: &Item, me: &str) -> String {
    let who = if i.author == me {
        "you".to_string()
    } else {
        i.author.clone()
    };
    let body = first_line(&i.body);
    let with_body = |s: String| if body.is_empty() { s } else { format!("{s}: {body}") };
    match i.kind.as_str() {
        "requested" => {
            let target = i.extra_str("reviewer").unwrap_or("");
            let target = if target == me { "you" } else { target };
            if target.is_empty() {
                format!("{who} requested a review")
            } else {
                format!("{who} requested a review from {target}")
            }
        }
        "review" => with_body(match i.extra_str("state").unwrap_or("") {
            "APPROVED" => format!("{who} approved"),
            "CHANGES_REQUESTED" => format!("{who} requested changes"),
            "PENDING" => format!("{who} started a pending review"),
            "DISMISSED" => format!("{who}'s review was dismissed"),
            _ => format!("{who} reviewed"),
        }),
        "review_comment" => {
            let verb = if i.extra["reply_to"].is_null() {
                "on"
            } else {
                "replied on"
            };
            let at = format!(
                "{}:{}",
                i.path.as_deref().unwrap_or("?"),
                i.line.map(|l| l.to_string()).unwrap_or_default()
            );
            with_body(format!("{who} {verb} {at}"))
        }
        "head" => format!(
            "new commits, head {}",
            i.extra_str("sha").map(|s| &s[..7.min(s.len())]).unwrap_or("")
        ),
        _ => with_body(who),
    }
}

/// Greedy word wrap; words longer than the width are split.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let mut word = word.to_string();
        while word.chars().count() > width {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            let head: String = word.chars().take(width).collect();
            word = word.chars().skip(width).collect();
            lines.push(head);
        }
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn draw_list(f: &mut Frame, app: &mut App) {
    let [header, tabs, cols, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(f.area());
    f.render_widget(header_line(app), header);
    f.render_widget(tabs_widget(app), tabs);
    let tw = title_width(app, body.width as usize);
    f.render_widget(Paragraph::new(columns_line(app.palette, tw)), cols);

    let (lines, sel, sel_end) = list_lines(app, tw, body.width as usize);
    if lines.is_empty() {
        let hint = if app.filter.is_empty() {
            "Nothing here. Tab switches lists; :add <PR url> adds any PR; R syncs now."
        } else {
            "Nothing matches the filter; Esc clears it."
        };
        f.render_widget(Paragraph::new(Span::styled(hint, fg(app.palette.faint))), body);
    } else {
        // Keep the selected row and its expanded children on screen.
        let height = body.height as usize;
        if let Some(sel) = sel {
            let off = app.list_state.offset();
            let off = if sel < off {
                sel
            } else if sel_end >= off + height {
                (sel_end + 1 - height).min(sel)
            } else {
                off
            };
            *app.list_state.offset_mut() = off;
        }
        app.list_state.select(sel);
        let list = List::new(lines).highlight_style(Style::new().bg(app.palette.selection).bold());
        f.render_stateful_widget(list, body, &mut app.list_state);
    }
    let footer = activity_corner(f, app, footer);
    f.render_widget(footer_line(app), footer);
}

fn header_line(app: &App) -> Line<'static> {
    let (p, info) = (app.palette, &app.service);
    let mut spans = vec![
        Span::styled(" prq ", Style::new().fg(p.on_frame).bg(p.accent).bold()),
        Span::raw(" "),
        Span::styled(app.logins.join(" "), fg(p.title)),
        Span::raw("  "),
    ];
    if let Some(e) = &app.service_error {
        spans.push(Span::styled(
            format!("service unreachable: {}", truncate(e, 80)),
            fg(p.failed),
        ));
        return Line::from(spans);
    }
    if let Some(t) = app.synced_at {
        spans.push(Span::styled(format!("synced {}", ago_phrase(t, app.now)), fg(p.faint)));
    } else {
        spans.push(Span::styled("not synced yet", fg(p.faint)));
    }
    if info.paused {
        spans.push(Span::styled("  paused (:resume)", fg(p.stale)));
    }
    if app.spent_today > 0.0 {
        spans.push(Span::styled(
            format!("  agent ${:.2} today", app.spent_today),
            fg(p.faint),
        ));
    }
    if let Some(e) = &info.error {
        spans.push(Span::styled(format!("  {}", truncate(e, 100)), fg(p.failed)));
    }
    Line::from(spans)
}

fn tabs_widget(app: &App) -> Tabs<'static> {
    let titles: Vec<Line> = Tab::ALL
        .iter()
        .map(|t| Line::from(format!(" {} {} ", t.title(), app.count(*t))))
        .collect();
    let idx = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0);
    Tabs::new(titles)
        .select(idx)
        .style(fg(app.palette.faint))
        .highlight_style(Style::new().fg(app.palette.on_frame).bg(app.palette.frame).bold())
        .divider("│")
        .padding("", "")
}

fn columns_line(p: &Palette, tw: usize) -> Line<'static> {
    Line::styled(
        format!(
            "{}{} {} {} {} {} {} {} {} {} {}",
            " ".repeat(W_MARK),
            fit("#", W_NUM),
            fit("TYPE", W_TYPE),
            fit("PR", W_PR),
            fit("TITLE", tw),
            fit("FROM", W_FROM),
            fit("WAITING", W_WAIT),
            fit("STATUS", W_STATUS),
            fit("NEW", W_NEW),
            fit("AGENT", W_AGENT),
            "STATE"
        ),
        fg(p.heading).bold(),
    )
}

fn list_lines(app: &App, tw: usize, width: usize) -> (Vec<ListItem<'static>>, Option<usize>, usize) {
    let mut out = vec![];
    let (mut sel, mut sel_end) = (None, 0);
    for (n, &i) in app.visible().iter().enumerate() {
        let row = &app.rows[i];
        if n == app.cursor {
            sel = Some(out.len());
        }
        out.push(ListItem::new(row_line(app, n, row, tw)));
        if app.expanded.contains(&row.task.id) {
            out.extend(child_lines(app, row, tw, width).into_iter().map(ListItem::new));
        }
        if n == app.cursor {
            sel_end = out.len() - 1;
        }
    }
    (out, sel, sel_end)
}

fn row_line(app: &App, n: usize, row: &Row, tw: usize) -> Line<'static> {
    let (p, t) = (app.palette, &row.task);
    let open = app.expanded.contains(&t.id);
    let fresh =
        matches!(row.status, Status::New | Status::ReReview | Status::ToAnswer(_)) || row.draft == Some(Draft::Ready);
    let state = status::pr_state(&t.pr);
    let title_style = if fresh {
        Style::new().add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let since = row.since().map(|s| ago(s, app.now)).unwrap_or_default();
    let mut spans = vec![
        Span::styled(if open { "▾ " } else { "▸ " }, fg(p.faint)),
        Span::styled(format!("{} ", fit(&(n + 1).to_string(), W_NUM)), fg(p.faint)),
        Span::styled(format!("{} ", fit(row.type_label(), W_TYPE)), fg(p.muted)),
        Span::styled(format!("{} ", fit(&pr_label(t), W_PR)), fg(p.title)),
        Span::styled(format!("{} ", fit(&t.pr.title, tw)), title_style),
        Span::styled(format!("{} ", fit(&row.from(), W_FROM)), fg(p.muted)),
        Span::styled(format!("{} ", fit(&since, W_WAIT)), fg(p.faint)),
        Span::styled(
            format!("{} ", fit(&row.status.label(), W_STATUS)),
            status_style(p, row.status),
        ),
        Span::styled(format!("{} ", fit(&row.new_label(), W_NEW)), fg(p.scope)),
        Span::styled(
            format!("{} ", fit(&row.draft_label(), W_AGENT)),
            row.draft.map(|d| draft_style(p, d)).unwrap_or_default(),
        ),
        Span::styled(state, state_style(p, state)),
    ];
    if app.cut == Some(t.id) {
        for s in &mut spans {
            s.style = s.style.add_modifier(Modifier::CROSSED_OUT);
        }
        spans.push(Span::styled("  ✂ cut", fg(p.stale)));
    }
    Line::from(spans)
}

/// What an expanded row shows: the whole title if it was cut, why it has its status, and the
/// latest things that happened on the PR.
fn child_lines(app: &App, row: &Row, tw: usize, width: usize) -> Vec<Line<'static>> {
    const SHOWN: usize = 8;
    let p = app.palette;
    let indent = " ".repeat(W_MARK + W_NUM + 1 + W_TYPE + 1);
    let avail = width.saturating_sub(indent.len()).max(20);
    let mut lines = vec![];
    let title = &row.task.pr.title;
    if title.chars().count() > tw {
        for chunk in wrap(title, avail) {
            lines.push(Line::from(vec![
                Span::raw(indent.clone()),
                Span::styled(chunk, Style::new().bold()),
            ]));
        }
    }
    lines.push(Line::from(vec![
        Span::raw(indent.clone()),
        Span::styled(status::reason(&row.facts, row.status), fg(p.faint).italic()),
    ]));
    if let Some(line) = draft_summary(row, app) {
        lines.push(Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(line, fg(p.completed)),
        ]));
    }
    let items: Vec<&Item> = row.items.iter().collect();
    let skip = items.len().saturating_sub(SHOWN);
    if skip > 0 {
        lines.push(Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(format!("… {skip} earlier · Enter for everything"), fg(p.faint)),
        ]));
    }
    for item in &items[skip..] {
        let unseen = row.is_unseen(item);
        let when = ts(&item.at).map(|t| ago(t, app.now)).unwrap_or_default();
        let text = truncate(&item_summary(item, &row.me), avail.saturating_sub(8));
        lines.push(Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(if unseen { "● " } else { "  " }, fg(p.scope)),
            Span::styled(format!("{when:>4}  "), fg(p.faint)),
            Span::styled(text, if unseen { Style::new() } else { fg(p.muted) }),
        ]));
    }
    lines
}

/// "Draft: needs changes · 3 comments, 2 checked · $1.20 · 5m ago", or the latest run's state.
fn draft_summary(row: &Row, app: &App) -> Option<String> {
    if row.draft == Some(Draft::Skipped) {
        let why = row
            .facts
            .auto_skip
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        return Some(format!(
            "Agent: not drafted automatically because {why}; a drafts it anyway"
        ));
    }
    let job = row.latest_job()?;
    let when = |s: Option<&str>| s.and_then(ts).map(|t| ago_phrase(t, app.now)).unwrap_or_default();
    Some(match job.status.as_str() {
        "queued" => "Agent: queued".into(),
        "running" => format!("Agent: drafting since {}", when(job.started_at.as_deref())),
        "failed" => format!(
            "Agent: failed {}: {}",
            when(job.finished_at.as_deref()),
            first_line(job.error.as_deref().unwrap_or(""))
        ),
        _ => {
            let out = job.output.clone().unwrap_or_default();
            let checked = row.findings.iter().filter(|f| f.post).count();
            let sent = row.findings.iter().filter(|f| f.sent_at.is_some()).count();
            let sent = if sent > 0 {
                format!(", {sent} sent")
            } else {
                String::new()
            };
            let what = match job.kind.as_str() {
                "reply" => "replies".to_string(),
                _ => out["verdict"]["kind"].as_str().unwrap_or("?").to_string(),
            };
            format!(
                "Draft: {what} · {} comments, {checked} checked{sent} · ${:.2} · {}",
                row.findings.len(),
                job.cost_usd.unwrap_or(0.0),
                when(job.finished_at.as_deref())
            )
        }
    })
}

fn key_hints(p: &Palette, pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = vec![];
    for (k, label) in pairs {
        spans.push(Span::styled(k.to_string(), fg(p.frame)));
        spans.push(Span::styled(format!(" {label}  "), fg(p.muted)));
    }
    Line::from(spans)
}

fn footer_line(app: &App) -> Line<'static> {
    let p = app.palette;
    match app.mode {
        Mode::Filter => Line::from(vec![
            Span::styled("/", fg(p.info)),
            Span::raw(app.input.clone()),
            Span::raw("▏"),
        ]),
        Mode::Command => Line::from(vec![
            Span::styled(":", fg(p.accent)),
            Span::raw(app.input.clone()),
            Span::raw("▏"),
        ]),
        Mode::Reason => reason_prompt(p),
        _ => match &app.message {
            Some(m) => Line::styled(m.clone(), fg(p.info)),
            None => key_hints(
                p,
                &[
                    ("␣", "expand"),
                    ("⏎", "details"),
                    ("a", "agent"),
                    ("S", "send"),
                    ("J/K", "move"),
                    ("dd p", "cut/paste"),
                    ("x", "done"),
                    ("s", "snooze"),
                    ("o", "open"),
                    ("w", "titles"),
                    ("/", "filter"),
                    (":", "command"),
                    ("?", "help"),
                    ("q", "quit"),
                ],
            ),
        },
    }
}

fn reason_prompt(p: &Palette) -> Line<'static> {
    let mut l = key_hints(
        p,
        &[("w", "wrong"), ("i", "intentional"), ("n", "not now"), ("t", "taste")],
    );
    l.spans.insert(0, Span::styled("Why skip it? ", fg(p.accent)));
    l
}

fn draw_detail(f: &mut Frame, app: &mut App) {
    let Some(row) = app.detail_row() else {
        app.detail = None;
        return draw_list(f, app);
    };
    let (section, finding) = app
        .detail
        .as_ref()
        .map(|d| (d.section, d.finding))
        .unwrap_or((Section::Overview, 0));
    let [head, body, crumbs] =
        Layout::vertical([Constraint::Length(5), Constraint::Min(0), Constraint::Length(1)]).areas(f.area());
    let [info, hints] = Layout::horizontal([Constraint::Min(30), Constraint::Length(62)]).areas(head);

    let (p, t) = (app.palette, &row.task);
    let label = |k: &str, v: String, style: Style| {
        Line::from(vec![
            Span::styled(format!("{k:<8}"), fg(p.accent)),
            Span::styled(v, style),
        ])
    };
    let info_lines = vec![
        label("PR:", format!("{}  {}", t.key(), t.pr.url), fg(p.title)),
        label("Author:", t.pr.author.clone(), Style::new()),
        label("Role:", row.type_label().to_string(), Style::new()),
        label("Status:", row.status.label(), status_style(p, row.status)),
        label("Title:", t.pr.title.clone(), Style::new().bold()),
    ];
    f.render_widget(Paragraph::new(info_lines), info);
    let hint_rows = vec![
        key_hints(
            p,
            &[
                ("<esc>", "back"),
                ("<1>", "overview"),
                ("<4>", "activity"),
                ("<o>", "open"),
            ],
        ),
        key_hints(
            p,
            &[("<a>", "agent"), ("<2>", "draft"), ("<5>", "history"), ("<yy>", "copy")],
        ),
        key_hints(
            p,
            &[("<S>", "send"), ("<3>", "explain"), ("<6>", "log"), ("<c>", "continue")],
        ),
        key_hints(p, &[("<tab>", "next section"), ("<j/k>", "scroll"), ("<?>", "help")]),
    ];
    f.render_widget(Paragraph::new(hint_rows), hints);

    let width = body.width.saturating_sub(2) as usize;
    let (text, count, at) = match section {
        Section::Overview => (overview(row, app), None, None),
        Section::Draft => draft(row, app, finding, width),
        Section::Explanation => explanation(p, row, width),
        Section::Activity => with_none(activity(row, app)),
        Section::History => with_none(history(row, app)),
        Section::Log => log(p, row, width),
    };
    let mut title = vec![Span::styled(format!(" {}", section.title()), fg(p.title).bold())];
    if let Some(n) = count {
        title.push(Span::styled(format!("({n})"), fg(p.scope)));
    }
    title.push(Span::raw(" "));
    let max_scroll = text.lines.len().saturating_sub(1) as u16;
    let crumb = crumbs_line(app, t, section);
    let d = app.detail.as_mut().unwrap();
    if let Some((start, end)) = at.filter(|_| d.reveal) {
        // Scroll only as far as needed to show the selected comment, so the verdict above the
        // first one stays visible.
        let height = body.height.saturating_sub(2) as usize;
        let scroll = d.scroll as usize;
        if finding == 0 {
            d.scroll = 0;
        } else if start < scroll {
            d.scroll = start as u16;
        } else if end > scroll + height {
            d.scroll = end.saturating_sub(height).min(start) as u16;
        }
        d.reveal = false;
    }
    d.scroll = d.scroll.min(max_scroll);
    let para = Paragraph::new(text)
        .block(
            Block::bordered()
                .border_style(fg(p.frame))
                .title(Line::from(title).centered()),
        )
        .wrap(Wrap { trim: false })
        .scroll((d.scroll, 0));
    f.render_widget(para, body);
    let crumbs = activity_corner(f, app, crumbs);
    f.render_widget(crumb, crumbs);
}

/// Draws a spinner and what's in progress at the right end of `area`, the screen's bottom row,
/// and returns the rest of it.
fn activity_corner(f: &mut Frame, app: &App, area: Rect) -> Rect {
    const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let labels = app.activity();
    if labels.is_empty() {
        return area;
    }
    let frame = SPINNER[app.now.timestamp_subsec_millis() as usize / 100 % SPINNER.len()];
    let span = Span::styled(format!(" {frame} {} ", labels.join(" · ")), fg(app.palette.in_progress));
    let [rest, corner] = Layout::horizontal([Constraint::Min(0), Constraint::Length(span.width() as u16)]).areas(area);
    f.render_widget(span, corner);
    rest
}

fn with_none((text, count): (Text<'static>, Option<usize>)) -> (Text<'static>, Option<usize>, Option<(usize, usize)>) {
    (text, count, None)
}

fn crumbs_line(app: &App, t: &Task, section: Section) -> Line<'static> {
    let p = app.palette;
    let tag = |s: String, bg: Color| Span::styled(format!(" {s} "), Style::new().fg(p.on_frame).bg(bg).bold());
    let mut l = Line::from(vec![
        tag(app.tab.title().to_lowercase(), p.frame),
        Span::raw(" "),
        tag(t.key(), p.frame),
        Span::raw(" "),
        tag(section.title().to_lowercase(), p.accent),
        Span::raw("  "),
    ]);
    if app.mode == Mode::Reason {
        l.spans.extend(reason_prompt(p).spans);
    } else if let Some(m) = &app.message {
        l.spans.push(Span::styled(m.clone(), fg(p.info)));
    } else if section == Section::Draft {
        l.spans.extend(
            key_hints(
                p,
                &[
                    ("j/k", "select"),
                    ("␣", "check"),
                    ("e", "edit"),
                    ("r", "skip with reason"),
                    ("S", "send"),
                ],
            )
            .spans,
        );
    }
    l
}

/// Wraps each line on its own, so code and lists keep their shape.
fn wrap_lines(s: &str, width: usize) -> Vec<String> {
    s.lines()
        .flat_map(|l| {
            if l.chars().count() <= width {
                vec![l.to_string()]
            } else {
                wrap(l, width)
            }
        })
        .collect()
}

/// The agent's draft. Returns the text, the comment count, and the line where the selected
/// comment starts.
fn draft(
    row: &Row,
    app: &App,
    selected: usize,
    width: usize,
) -> (Text<'static>, Option<usize>, Option<(usize, usize)>) {
    let p = app.palette;
    let mut lines: Vec<Line> = vec![];
    let Some(job) = row.draft_job() else {
        let msg = match row.latest_job() {
            Some(j) if j.status == "failed" => {
                format!(
                    "The agent run failed: {}\n\na tries again; the Log (6) shows what it did.",
                    j.error.as_deref().unwrap_or("?")
                )
            }
            Some(_) => "The agent is working on it.".into(),
            None => "No draft yet. a asks the agent for one.".into(),
        };
        for l in msg.lines() {
            lines.push(Line::styled(l.to_string(), fg(p.faint)));
        }
        return (Text::from(lines), None, None);
    };
    let out = job.output.clone().unwrap_or_default();
    let v = &out["verdict"];
    let when = job
        .finished_at
        .as_deref()
        .and_then(ts)
        .map(|t| ago_phrase(t, app.now))
        .unwrap_or_default();
    // Every line here is wrapped to `width` up front, so line numbers match what's drawn and the
    // selected comment can be scrolled into view.
    let reply = job.kind == "reply";
    if reply {
        lines.push(Line::styled("Replies to the comments for you", fg(p.completed).bold()));
        for l in wrap_lines(out["summary"].as_str().unwrap_or(""), width) {
            lines.push(Line::raw(l));
        }
    } else {
        lines.push(Line::from(vec![
            Span::styled(v["kind"].as_str().unwrap_or("?").to_string(), fg(p.completed).bold()),
            Span::styled(
                format!(" ({}% sure)", v["confidence"].as_i64().unwrap_or(0)),
                fg(p.faint),
            ),
        ]));
        for l in wrap_lines(v["why"].as_str().unwrap_or(""), width) {
            lines.push(Line::raw(l));
        }
    }
    let sha = &job.head_sha[..7.min(job.head_sha.len())];
    lines.push(Line::styled(
        format!("{} at {sha} · ${:.2} · {when}", job.kind, job.cost_usd.unwrap_or(0.0)),
        fg(p.faint),
    ));
    if job.head_sha != row.task.pr.head_sha {
        let warn = "New commits since this draft. a drafts again; sending still pins comments to the reviewed commit.";
        for l in wrap_lines(warn, width) {
            lines.push(Line::styled(l, fg(p.stale)));
        }
    }
    if row.latest_job().is_some_and(|j| j.id != job.id && j.status != "done") {
        lines.push(Line::styled(
            "A newer run is in progress or failed; this is the last finished draft.",
            fg(p.faint),
        ));
    }
    lines.push(Line::raw(""));

    let mut at = None;
    for (n, f) in row.findings.iter().enumerate() {
        let start = lines.len();
        lines.extend(finding_lines(f, n == selected, reply, width, app));
        if n == selected {
            at = Some((start, lines.len()));
        }
        lines.push(Line::raw(""));
    }
    if row.findings.is_empty() {
        let none = if reply {
            "No open points to answer."
        } else {
            "No findings worth a comment."
        };
        lines.push(Line::styled(none, fg(p.faint)));
        lines.push(Line::raw(""));
    }
    for (title, key) in [
        ("Questions for you", "questions_for_you"),
        ("Check yourself", "check_yourself"),
        ("Ask the author", "ask_author"),
        ("Nits", "nits"),
        ("Done well", "done_well"),
    ] {
        let list = out[key].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            continue;
        }
        lines.push(Line::styled(title.to_string(), fg(p.heading).bold()));
        for x in list {
            for (i, l) in wrap_lines(x.as_str().unwrap_or(""), width.saturating_sub(4))
                .into_iter()
                .enumerate()
            {
                lines.push(Line::raw(format!("{}{l}", if i == 0 { "  - " } else { "    " })));
            }
        }
        lines.push(Line::raw(""));
    }
    if let Some(s) = out["filtered_out"].as_str().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::styled("Filtered out", fg(p.heading).bold()));
        for l in wrap_lines(s, width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {l}"), fg(p.faint)));
        }
    }
    (Text::from(lines), Some(row.findings.len()), at)
}

/// A finding, or with `reply`, a reply on your own PR (its decision is in `severity`).
fn finding_lines(f: &Finding, selected: bool, reply: bool, width: usize, app: &App) -> Vec<Line<'static>> {
    let p = app.palette;
    let mut lines = vec![];
    let check = if f.sent_at.is_some() {
        "[sent]"
    } else if f.post {
        "[x]"
    } else {
        "[ ]"
    };
    let place = if f.path.is_empty() {
        "general".to_string()
    } else {
        format!("{}:{}", f.path, f.line)
    };
    let sev = match f.severity.as_str() {
        "critical" | "bug" => fg(p.failed),
        "question" | "reply" => fg(p.scope),
        "fix" => fg(p.completed),
        "no reply" => fg(p.muted),
        _ => fg(p.stale),
    };
    let tag = if reply {
        format!("{}  ", f.severity)
    } else {
        format!("{} · {} · {}%  ", f.severity, f.label, f.confidence)
    };
    let head = Line::from(vec![
        Span::styled(if selected { "▶ " } else { "  " }, fg(p.accent)),
        Span::styled(format!("{check} "), fg(if f.post { p.completed } else { p.faint })),
        Span::styled(format!("{}. ", f.n), Style::new().bold()),
        Span::styled(tag, sev),
        Span::styled(place, fg(p.title)),
    ]);
    lines.push(if selected {
        head.style(Style::new().bg(p.selection))
    } else {
        head
    });
    let pad = |s: &str, style: Style, lines: &mut Vec<Line<'static>>| {
        for l in wrap_lines(s, width.saturating_sub(6)) {
            lines.push(Line::styled(format!("      {l}"), style));
        }
    };
    pad(&f.claim, Style::new().bold(), &mut lines);
    // Why no reply is needed is the point of that decision, so it shows unselected too.
    let no_reply = reply && f.severity == "no reply" && f.edited.is_none();
    if selected && !no_reply {
        pad(&f.detail, fg(p.muted), &mut lines);
    }
    let label = match (reply, f.edited.is_some()) {
        _ if no_reply => "No reply needed:",
        (true, false) => "Reply:",
        (true, true) => "Reply (edited):",
        (false, false) => "Comment:",
        (false, true) => "Comment (edited):",
    };
    lines.push(Line::styled(format!("      {label}"), fg(p.accent)));
    pad(if no_reply { &f.detail } else { f.body() }, Style::new(), &mut lines);
    if let (true, Some(patch)) = (selected, &f.patch) {
        lines.push(Line::styled("      Patch (not applied):", fg(p.accent)));
        for l in patch.lines() {
            let style = match l.chars().next() {
                Some('+') => fg(p.completed),
                Some('-') => fg(p.failed),
                Some('@') => fg(p.info),
                _ => fg(p.faint),
            };
            lines.push(Line::styled(
                format!("      {}", truncate(l, width.saturating_sub(6))),
                style,
            ));
        }
    }
    if let Some(r) = &f.reason {
        lines.push(Line::styled(format!("      skipped: {r}"), fg(p.faint)));
    }
    if let Some(s) = f.sent_at.as_deref().and_then(ts) {
        let outcome = f
            .outcome
            .as_deref()
            .map(|o| format!(", then {o} on GitHub"))
            .unwrap_or_default();
        lines.push(Line::styled(
            format!("      sent {}{outcome}", ago_phrase(s, app.now)),
            fg(p.in_progress),
        ));
    }
    lines
}

fn explanation(p: &Palette, row: &Row, width: usize) -> (Text<'static>, Option<usize>, Option<(usize, usize)>) {
    let text = row
        .draft_job()
        .and_then(|j| j.output.as_ref())
        .and_then(|o| o["explanation"].as_str().or(o["summary"].as_str()).map(String::from))
        .unwrap_or_else(|| "No draft yet. a asks the agent for one.".into());
    let lines: Vec<Line> = wrap_lines(&text, width)
        .into_iter()
        .map(|l| {
            if l.starts_with('#') {
                Line::styled(l, fg(p.heading).bold())
            } else {
                Line::raw(l)
            }
        })
        .collect();
    (Text::from(lines), None, None)
}

/// Every agent run, then what the latest one did step by step.
fn log(p: &Palette, row: &Row, width: usize) -> (Text<'static>, Option<usize>, Option<(usize, usize)>) {
    let mut lines = vec![];
    for j in row.jobs.iter().rev() {
        let sha = &j.head_sha[..7.min(j.head_sha.len())];
        let cost = j.cost_usd.map(|c| format!(" · ${c:.2}")).unwrap_or_default();
        let err = j
            .error
            .as_deref()
            .map(|e| format!(" · {}", first_line(e)))
            .unwrap_or_default();
        lines.push(Line::raw(format!(
            "run {} · {} at {sha} · {}{cost} · {}{err}",
            j.id, j.kind, j.status, j.created_at
        )));
    }
    if let Some(j) = row.latest_job() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!("Run {} · {}", j.id, jobs::job_dir(j.id).display()),
            fg(p.heading).bold(),
        ));
        for l in jobs::log_lines(j.id) {
            for w in wrap_lines(&l, width) {
                lines.push(Line::raw(w));
            }
        }
    } else {
        lines.push(Line::styled(
            "The agent hasn't run on this PR. a starts it.",
            fg(p.faint),
        ));
    }
    (Text::from(lines), Some(row.jobs.len()), None)
}

fn overview(row: &Row, app: &App) -> Text<'static> {
    let c = app.palette;
    let t = &row.task;
    let p = &t.pr;
    let when = |s: Option<&str>| {
        s.and_then(ts)
            .map(|x| ago_phrase(x, app.now))
            .unwrap_or_else(|| "-".into())
    };
    let kv = |k: &str, v: String| Line::from(vec![Span::styled(format!("{k:<14}"), fg(c.accent)), Span::raw(v)]);
    let mut lines = vec![
        Line::from(Span::styled(p.title.clone(), Style::new().bold())),
        Line::raw(""),
        Line::from(vec![
            Span::styled(format!("{:<14}", "Status"), fg(c.accent)),
            Span::styled(row.status.label(), status_style(c, row.status)),
            Span::styled(format!("  {}", status::reason(&row.facts, row.status)), fg(c.faint)),
        ]),
        Line::from(vec![
            Span::styled(format!("{:<14}", "Agent"), fg(c.accent)),
            match row.draft {
                Some(d) => Span::styled(row.draft_label(), draft_style(c, d)),
                None => Span::raw("-"),
            },
        ]),
        kv(
            "State",
            format!("{}{}", p.state.to_lowercase(), if p.is_draft { " (draft)" } else { "" }),
        ),
        kv(
            "Size",
            format!("+{} −{} in {} files", p.additions, p.deletions, p.changed_files),
        ),
        kv(
            "Branches",
            format!("{} ← {}", p.base_ref, &p.head_sha[..7.min(p.head_sha.len())]),
        ),
        kv("CI", p.ci.clone().unwrap_or_else(|| "-".into()).to_lowercase()),
        kv(
            "Decision",
            p.review_decision
                .clone()
                .unwrap_or_else(|| "-".into())
                .to_lowercase()
                .replace('_', " "),
        ),
        kv("Opened", when(Some(&p.created_at))),
        kv("Updated", when(Some(&p.updated_at))),
        kv("First seen", when(Some(&t.first_seen))),
        kv("Seen", when(t.seen_at.as_deref())),
    ];
    let unseen = row.unseen_items();
    if !unseen.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!("New since you last looked ({})", unseen.len()),
            fg(c.scope).bold(),
        ));
        for i in unseen {
            lines.push(Line::raw(format!("  {}", item_summary(i, &row.me))));
        }
    }
    Text::from(lines)
}

fn activity(row: &Row, app: &App) -> (Text<'static>, Option<usize>) {
    let talk: Vec<&Item> = row
        .items
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "comment" | "review_comment" | "review"))
        .collect();
    let p = app.palette;
    let mut lines = vec![];
    for i in &talk {
        let unseen = row.is_unseen(i);
        let when = ts(&i.at)
            .map(|t| format!("{} ({})", t.format("%Y-%m-%d %H:%M"), ago_phrase(t, app.now)))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(if unseen { "● " } else { "  " }, fg(p.scope)),
            Span::styled(when, fg(p.faint)),
            Span::raw("  "),
            Span::styled(head_of(i, &row.me), Style::new().bold()),
        ]));
        for l in i.body.lines() {
            lines.push(Line::raw(format!("    {l}")));
        }
        lines.push(Line::raw(""));
    }
    if talk.is_empty() {
        lines.push(Line::styled("No comments yet.", fg(p.faint)));
    }
    (Text::from(lines), Some(talk.len()))
}

/// The summary line without the body, for views that print the body below it.
fn head_of(i: &Item, me: &str) -> String {
    let plain = Item {
        body: String::new(),
        ..i.clone()
    };
    item_summary(&plain, me)
}

/// Review requests, pushes, reviews and agent runs, oldest first.
fn history(row: &Row, app: &App) -> (Text<'static>, Option<usize>) {
    let p = app.palette;
    let mut events: Vec<(String, String, Style)> = row
        .items
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "requested" | "head" | "review"))
        .map(|i| {
            let mut text = head_of(i, &row.me);
            if i.kind == "review"
                && let Some(c) = i.extra_str("commit")
            {
                text.push_str(&format!(" at {}", &c[..7.min(c.len())]));
            }
            let style = if i.author == row.me { fg(p.title) } else { Style::new() };
            (i.at.clone(), text, style)
        })
        .collect();
    for j in &row.jobs {
        let sha = &j.head_sha[..7.min(j.head_sha.len())];
        let text = match j.status.as_str() {
            "done" => format!(
                "agent drafted a {} at {sha} (${:.2})",
                j.kind,
                j.cost_usd.unwrap_or(0.0)
            ),
            s => format!("agent {} run at {sha}: {s}", j.kind),
        };
        events.push((j.created_at.clone(), text, fg(p.completed)));
    }
    events.sort_by(|a, b| a.0.cmp(&b.0));
    let mut lines = vec![];
    for (at, text, style) in &events {
        let when = ts(at)
            .map(|t| format!("{} ({})", t.format("%Y-%m-%d %H:%M"), ago_phrase(t, app.now)))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(format!("{when:<28}"), fg(p.faint)),
            Span::styled(text.clone(), *style),
        ]));
    }
    if events.is_empty() {
        lines.push(Line::styled("No review history yet.", fg(p.faint)));
    }
    (Text::from(lines), Some(events.len()))
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn draw_stats(f: &mut Frame, p: &Palette, rows: &[(String, String)]) {
    let width = f.area().width.saturating_sub(4).min(110);
    let inner = width.saturating_sub(16) as usize;
    let mut lines: Vec<Line> = vec![];
    for (label, value) in rows {
        for (i, l) in wrap_lines(value, inner).into_iter().enumerate() {
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {:<13}", if i == 0 { label.as_str() } else { "" }),
                    fg(p.accent),
                ),
                Span::raw(l),
            ]));
        }
    }
    let area = centered(f.area(), width, lines.len() as u16 + 2);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).style(base(p)).block(
            Block::bordered()
                .border_style(fg(p.frame))
                .title(Line::from(" Stats ").centered())
                .title_bottom(Line::from(" any key closes ").centered()),
        ),
        area,
    );
}

fn draw_help(f: &mut Frame, p: &Palette, detail: bool) {
    let rows: &[(&str, &str)] = if detail {
        &[
            ("esc q", "back to the list (marks everything here seen)"),
            ("1-6, tab", "overview, draft, explanation, activity, history, log"),
            ("j k", "draft: select a comment; elsewhere: scroll"),
            ("space", "check or uncheck the comment for sending"),
            ("e", "edit the comment in $EDITOR"),
            ("r", "skip it with a reason (wrong, intentional, not now, taste)"),
            ("S", "send checked comments as a pending review (asks y/n)"),
            ("a", "ask the agent for a (new) draft"),
            ("c", "continue the agent's session in Claude Code"),
            ("R", "sync now"),
            ("^d ^u", "scroll"),
            ("gg G", "top, bottom"),
            ("o, yy", "open in browser, copy link"),
        ]
    } else {
        &[
            ("j k ↓ ↑", "move the cursor"),
            ("J K, ⌥↓ ⌥↑", "move a task down or up"),
            ("dd, p P", "cut a task, paste below or above"),
            ("gg G, u", "top or bottom, undo"),
            ("tab, ⇧tab", "switch lists"),
            ("space, l h", "expand or collapse a task's items"),
            ("enter", "details: draft, explanation, activity, history, log"),
            ("a", "ask the agent for a draft"),
            ("S", "send the checked draft comments (asks y/n)"),
            ("c", "continue the agent's session in Claude Code"),
            ("w", "show whole titles"),
            ("x, s", "done (until something new), snooze"),
            ("o, yy", "open in browser, copy link"),
            ("R", "sync now"),
            ("/", "filter"),
            (":add <url>", "add any PR to review"),
            (":stats", "what the agent cost and how its drafts fared"),
            (":sync, :q", "sync, quit"),
            ("q", "quit"),
        ]
    };
    let area = centered(f.area(), 76, rows.len() as u16 + 2);
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, v)| {
            Line::from(vec![
                Span::styled(format!(" {k:<14}"), fg(p.frame)),
                Span::raw(v.to_string()),
            ])
        })
        .collect();
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).style(base(p)).block(
            Block::bordered()
                .border_style(fg(p.frame))
                .title(Line::from(" Keys ").centered())
                .title_bottom(Line::from(" any key closes ").centered()),
        ),
        area,
    );
}

fn draw_confirm(f: &mut Frame, app: &App) {
    let Some((question, _)) = &app.confirm else { return };
    let p = app.palette;
    let lines: Vec<Line> = wrap(question, 56)
        .into_iter()
        .map(|l| Line::from(l).centered())
        .chain([Line::raw(""), key_hints(p, &[("y", "yes"), ("n", "no")]).centered()])
        .collect();
    let area = centered(f.area(), 60, lines.len() as u16 + 2);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).style(base(p)).block(
            Block::bordered()
                .border_style(fg(p.accent))
                .title(Line::from(" Confirm ").centered()),
        ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words() {
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
    }

    #[test]
    fn summaries() {
        let reply = Item {
            kind: "review_comment".into(),
            author: "bob".into(),
            body: "\nwhy?\nmore".into(),
            path: Some("src/a.rs".into()),
            line: Some(4),
            extra: serde_json::json!({"reply_to": 1}),
            ..Item::default()
        };
        assert_eq!(item_summary(&reply, "me"), "bob replied on src/a.rs:4: why?");
        let req = Item {
            kind: "requested".into(),
            author: "al".into(),
            extra: serde_json::json!({"reviewer": "me"}),
            ..Item::default()
        };
        assert_eq!(item_summary(&req, "me"), "al requested a review from you");
    }
}
