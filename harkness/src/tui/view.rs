use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, List, ListItem, Paragraph, Tabs, Wrap};

use super::{App, Mode, Section};
use crate::db::{Item, Task};
use crate::queue::Row;
use crate::status::{self, Status, Tab};
use crate::util::{ago, ago_phrase, first_line, fit, truncate, ts};

// List columns, in characters. The title takes what's left, up to `title_max`.
const W_MARK: usize = 2;
const W_NUM: usize = 3;
const W_TYPE: usize = 9;
const W_PR: usize = 22;
const W_FROM: usize = 12;
const W_WAIT: usize = 7;
const W_STATUS: usize = 18;
const GAPS: usize = 6;

const DIM: Style = Style::new().fg(Color::DarkGray);
const ORANGE: Color = Color::Indexed(208);

pub fn draw(f: &mut Frame, app: &mut App) {
    if app.detail.is_some() {
        draw_detail(f, app);
    } else {
        draw_list(f, app);
    }
    if app.mode == Mode::Help {
        draw_help(f, app.detail.is_some());
    }
}

pub fn status_style(s: Status) -> Style {
    let s0 = Style::new();
    match s {
        Status::New => s0.fg(Color::Blue).bold(),
        Status::ReReview => s0.fg(Color::LightBlue).bold(),
        Status::Sent => s0.fg(Color::Cyan),
        Status::NewReplies(_) | Status::NewComments(_) => s0.fg(Color::Magenta).bold(),
        Status::CiFailed | Status::ChangesRequested => s0.fg(Color::Red),
        Status::Approved => s0.fg(Color::Green),
        Status::Reviewed | Status::Waiting | Status::Fyi | Status::Snoozed => DIM,
        Status::Merged | Status::Closed | Status::Done => DIM,
    }
}

fn title_width(app: &App, total: usize) -> usize {
    let fixed = W_MARK + W_NUM + W_TYPE + W_PR + W_FROM + W_WAIT + W_STATUS + GAPS;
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
    f.render_widget(Paragraph::new(columns_line(tw)), cols);

    let (lines, sel, sel_end) = list_lines(app, tw, body.width as usize);
    if lines.is_empty() {
        let hint = if app.filter.is_empty() {
            "Nothing here. Tab switches lists; :add <PR url> adds any PR; R syncs now."
        } else {
            "Nothing matches the filter; Esc clears it."
        };
        f.render_widget(Paragraph::new(Span::styled(hint, DIM)), body);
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
        let list = List::new(lines).highlight_style(Style::new().bg(Color::Indexed(236)).add_modifier(Modifier::BOLD));
        f.render_stateful_widget(list, body, &mut app.list_state);
    }
    f.render_widget(footer_line(app), footer);
}

fn header_line(app: &App) -> Line<'static> {
    let info = app.sync.lock().unwrap();
    let mut spans = vec![
        Span::styled(" harkness ", Style::new().fg(Color::Black).bg(Color::Cyan).bold()),
        Span::raw(" "),
        Span::styled(app.logins.join(" "), Style::new().fg(Color::Cyan)),
        Span::styled("  ", DIM),
    ];
    if info.running {
        spans.push(Span::styled("syncing…", Style::new().fg(Color::Yellow)));
    } else if let Some(t) = app.synced_at {
        spans.push(Span::styled(format!("synced {}", ago_phrase(t, app.now)), DIM));
    } else {
        spans.push(Span::styled("not synced yet", DIM));
    }
    if let Some(e) = &info.error {
        spans.push(Span::styled(
            format!("  {}", truncate(e, 100)),
            Style::new().fg(Color::Red),
        ));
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
        .style(DIM)
        .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan).bold())
        .divider("│")
        .padding("", "")
}

fn columns_line(tw: usize) -> Line<'static> {
    Line::styled(
        format!(
            "{}{} {} {} {} {} {} {}",
            " ".repeat(W_MARK),
            fit("#", W_NUM),
            fit("TYPE", W_TYPE),
            fit("PR", W_PR),
            fit("TITLE", tw),
            fit("FROM", W_FROM),
            fit("WAITING", W_WAIT),
            "STATUS"
        ),
        Style::new().fg(Color::Gray).add_modifier(Modifier::BOLD),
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
    let t = &row.task;
    let open = app.expanded.contains(&t.id);
    let fresh = matches!(
        row.status,
        Status::New | Status::ReReview | Status::NewReplies(_) | Status::NewComments(_)
    );
    let title_style = if fresh {
        Style::new().add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let since = row.since().map(|s| ago(s, app.now)).unwrap_or_default();
    let mut spans = vec![
        Span::styled(if open { "▾ " } else { "▸ " }, DIM),
        Span::styled(format!("{} ", fit(&(n + 1).to_string(), W_NUM)), DIM),
        Span::styled(
            format!("{} ", fit(row.type_label(), W_TYPE)),
            Style::new().fg(Color::Gray),
        ),
        Span::styled(format!("{} ", fit(&pr_label(t), W_PR)), Style::new().fg(Color::Cyan)),
        Span::styled(format!("{} ", fit(&t.pr.title, tw)), title_style),
        Span::styled(format!("{} ", fit(&row.from(), W_FROM)), Style::new().fg(Color::Gray)),
        Span::styled(format!("{} ", fit(&since, W_WAIT)), DIM),
        Span::styled(row.status.label(), status_style(row.status)),
    ];
    if app.cut == Some(t.id) {
        for s in &mut spans {
            s.style = s.style.add_modifier(Modifier::CROSSED_OUT);
        }
        spans.push(Span::styled("  ✂ cut", Style::new().fg(Color::Yellow)));
    }
    Line::from(spans)
}

/// What an expanded row shows: the whole title if it was cut, why it has its status, and the
/// latest things that happened on the PR.
fn child_lines(app: &App, row: &Row, tw: usize, width: usize) -> Vec<Line<'static>> {
    const SHOWN: usize = 8;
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
        Span::styled(
            status::reason(&row.facts, row.status),
            DIM.add_modifier(Modifier::ITALIC),
        ),
    ]));
    let items: Vec<&Item> = row.items.iter().collect();
    let skip = items.len().saturating_sub(SHOWN);
    if skip > 0 {
        lines.push(Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(format!("… {skip} earlier · Enter for everything"), DIM),
        ]));
    }
    for item in &items[skip..] {
        let unseen = row.is_unseen(item);
        let when = ts(&item.at).map(|t| ago(t, app.now)).unwrap_or_default();
        let text = truncate(&item_summary(item, &row.me), avail.saturating_sub(8));
        lines.push(Line::from(vec![
            Span::raw(indent.clone()),
            Span::styled(if unseen { "● " } else { "  " }, Style::new().fg(Color::Magenta)),
            Span::styled(format!("{when:>4}  "), DIM),
            Span::styled(
                text,
                if unseen {
                    Style::new()
                } else {
                    Style::new().fg(Color::Gray)
                },
            ),
        ]));
    }
    lines
}

fn key_hints(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = vec![];
    for (k, label) in pairs {
        spans.push(Span::styled(k.to_string(), Style::new().fg(Color::Cyan)));
        spans.push(Span::styled(format!(" {label}  "), DIM));
    }
    Line::from(spans)
}

fn footer_line(app: &App) -> Line<'static> {
    match app.mode {
        Mode::Filter => Line::from(vec![
            Span::styled("/", Style::new().fg(Color::Yellow)),
            Span::raw(app.input.clone()),
            Span::raw("▏"),
        ]),
        Mode::Command => Line::from(vec![
            Span::styled(":", Style::new().fg(Color::Yellow)),
            Span::raw(app.input.clone()),
            Span::raw("▏"),
        ]),
        _ => match &app.message {
            Some(m) => Line::styled(m.clone(), Style::new().fg(Color::Yellow)),
            None => key_hints(&[
                ("␣", "expand"),
                ("⏎", "details"),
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
            ]),
        },
    }
}

fn draw_detail(f: &mut Frame, app: &mut App) {
    let Some(row) = app.detail_row() else {
        app.detail = None;
        return draw_list(f, app);
    };
    let section = app.detail.as_ref().map(|d| d.section).unwrap_or(Section::Overview);
    let [head, body, crumbs] =
        Layout::vertical([Constraint::Length(5), Constraint::Min(0), Constraint::Length(1)]).areas(f.area());
    let [info, hints] = Layout::horizontal([Constraint::Min(30), Constraint::Length(58)]).areas(head);

    let t = &row.task;
    let label = |k: &str, v: String, style: Style| {
        Line::from(vec![
            Span::styled(format!("{k:<8}"), Style::new().fg(Color::Yellow)),
            Span::styled(v, style),
        ])
    };
    let info_lines = vec![
        label(
            "PR:",
            format!("{}  {}", t.key(), t.pr.url),
            Style::new().fg(Color::Cyan),
        ),
        label("Author:", t.pr.author.clone(), Style::new()),
        label("Role:", row.type_label().to_string(), Style::new()),
        label("Status:", row.status.label(), status_style(row.status)),
        label("Title:", t.pr.title.clone(), Style::new().bold()),
    ];
    f.render_widget(Paragraph::new(info_lines), info);
    let hint_rows = vec![
        key_hints(&[("<esc>", "back"), ("<1>", "overview"), ("<o>", "open")]),
        key_hints(&[("<j/k>", "scroll"), ("<2>", "activity"), ("<yy>", "copy link")]),
        key_hints(&[("<tab>", "next"), ("<3>", "history"), ("<?>", "help")]),
    ];
    f.render_widget(Paragraph::new(hint_rows), hints);

    let (text, count) = match section {
        Section::Overview => (overview(row, app), None),
        Section::Activity => activity(row, app),
        Section::History => history(row, app),
    };
    let mut title = vec![Span::styled(
        format!(" {}", section.title()),
        Style::new().fg(Color::Cyan).bold(),
    )];
    if let Some(n) = count {
        title.push(Span::styled(format!("({n})"), Style::new().fg(Color::Magenta)));
    }
    title.push(Span::raw(" "));
    let max_scroll = text.lines.len().saturating_sub(1) as u16;
    let crumb = crumbs_line(app.tab, t, section);
    let d = app.detail.as_mut().unwrap();
    d.scroll = d.scroll.min(max_scroll);
    let para = Paragraph::new(text)
        .block(
            Block::bordered()
                .border_style(Style::new().fg(Color::Cyan))
                .title(Line::from(title).centered()),
        )
        .wrap(Wrap { trim: false })
        .scroll((d.scroll, 0));
    f.render_widget(para, body);
    f.render_widget(crumb, crumbs);
}

fn crumbs_line(tab: Tab, t: &Task, section: Section) -> Line<'static> {
    let tag = |s: String, bg: Color| Span::styled(format!(" {s} "), Style::new().fg(Color::Black).bg(bg));
    Line::from(vec![
        tag(tab.title().to_lowercase(), Color::Cyan),
        Span::raw(" "),
        tag(t.key(), Color::Cyan),
        Span::raw(" "),
        tag(section.title().to_lowercase(), ORANGE),
    ])
}

fn overview(row: &Row, app: &App) -> Text<'static> {
    let t = &row.task;
    let p = &t.pr;
    let when = |s: Option<&str>| {
        s.and_then(ts)
            .map(|x| ago_phrase(x, app.now))
            .unwrap_or_else(|| "-".into())
    };
    let kv = |k: &str, v: String| {
        Line::from(vec![
            Span::styled(format!("{k:<14}"), Style::new().fg(Color::Yellow)),
            Span::raw(v),
        ])
    };
    let mut lines = vec![
        Line::from(Span::styled(p.title.clone(), Style::new().bold())),
        Line::raw(""),
        Line::from(vec![
            Span::styled(format!("{:<14}", "Status"), Style::new().fg(Color::Yellow)),
            Span::styled(row.status.label(), status_style(row.status)),
            Span::styled(format!("  {}", status::reason(&row.facts, row.status)), DIM),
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
            Style::new().fg(Color::Magenta).bold(),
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
    let mut lines = vec![];
    for i in &talk {
        let unseen = row.is_unseen(i);
        let when = ts(&i.at)
            .map(|t| format!("{} ({})", t.format("%Y-%m-%d %H:%M"), ago_phrase(t, app.now)))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(if unseen { "● " } else { "  " }, Style::new().fg(Color::Magenta)),
            Span::styled(when, DIM),
            Span::raw("  "),
            Span::styled(head_of(i, &row.me), Style::new().bold()),
        ]));
        for l in i.body.lines() {
            lines.push(Line::raw(format!("    {l}")));
        }
        lines.push(Line::raw(""));
    }
    if talk.is_empty() {
        lines.push(Line::styled("No comments yet.", DIM));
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

fn history(row: &Row, app: &App) -> (Text<'static>, Option<usize>) {
    let events: Vec<&Item> = row
        .items
        .iter()
        .filter(|i| matches!(i.kind.as_str(), "requested" | "head" | "review"))
        .collect();
    let mut lines = vec![];
    for i in &events {
        let when = ts(&i.at)
            .map(|t| format!("{} ({})", t.format("%Y-%m-%d %H:%M"), ago_phrase(t, app.now)))
            .unwrap_or_default();
        let mut text = head_of(i, &row.me);
        if i.kind == "review"
            && let Some(c) = i.extra_str("commit")
        {
            text.push_str(&format!(" at {}", &c[..7.min(c.len())]));
        }
        let style = if i.author == row.me {
            Style::new().fg(Color::Cyan)
        } else {
            Style::new()
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{when:<28}"), DIM),
            Span::styled(text, style),
        ]));
    }
    if events.is_empty() {
        lines.push(Line::styled("No review history yet.", DIM));
    }
    (Text::from(lines), Some(events.len()))
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn draw_help(f: &mut Frame, detail: bool) {
    let rows: &[(&str, &str)] = if detail {
        &[
            ("esc q", "back to the list (marks everything here seen)"),
            ("1 2 3, tab", "overview, activity, history"),
            ("j k, ^d ^u", "scroll"),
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
            ("enter", "details: overview, activity, history"),
            ("w", "show whole titles"),
            ("x, s", "done (until something new), snooze"),
            ("o, yy", "open in browser, copy link"),
            ("R", "sync now"),
            ("/", "filter"),
            (":add <url>", "add any PR to review"),
            (":sync, :q", "sync, quit"),
            ("q", "quit"),
        ]
    };
    let area = centered(f.area(), 64, rows.len() as u16 + 2);
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, v)| {
            Line::from(vec![
                Span::styled(format!(" {k:<14}"), Style::new().fg(Color::Cyan)),
                Span::raw(v.to_string()),
            ])
        })
        .collect();
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_style(Style::new().fg(Color::Cyan))
                .title(Line::from(" Keys ").centered())
                .title_bottom(Line::from(" any key closes ").centered()),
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
