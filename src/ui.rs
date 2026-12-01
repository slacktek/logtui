//! Drawing code for the main view, the file browser and the help overlay.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, List, ListItem, ListState, Paragraph};
use regex::Regex;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Focus, Mode, Source};
use crate::browser::{BEntry, BKind};
use crate::model::{Entry, Level};
use crate::tail::TailState;

const MATCH_STYLE: Style = Style::new().fg(Color::Black).bg(Color::Yellow);
const DIM: Style = Style::new().fg(Color::DarkGray);

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let [main, filter_row, hint_row] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);

    // widest row: "[x] 1 " + name + count (up to 6 digits) + " waiting" + borders.
    // Fixed on purpose, so the layout doesn't jump when counts or states change.
    let wanted = app
        .sources
        .iter()
        .map(|s| s.name.chars().count() + 23)
        .max()
        .unwrap_or(26)
        .clamp(26, 44) as u16;
    let side_w = wanted.min(area.width / 3).max(10);
    let log = if app.show_sources {
        let [side, log] =
            Layout::horizontal([Constraint::Length(side_w), Constraint::Min(10)]).areas(main);
        draw_sources(f, app, side);
        log
    } else {
        main
    };
    draw_log(f, app, log);
    draw_filter(f, app, filter_row);
    draw_hints(f, app, hint_row);
    if app.mode == Mode::Browse {
        draw_browser(f, app, area);
    }
    if app.show_help {
        draw_help(f, area);
    }
}

fn border_style(focused: bool) -> Style {
    if focused {
        Style::new().fg(Color::Cyan)
    } else {
        DIM
    }
}

fn draw_sources(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Sources;
    let block = Block::bordered()
        .title(format!(" Sources ({}) ", app.sources.len()))
        .border_style(border_style(focused));
    let items: Vec<ListItem> = app
        .sources
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let key = if i < 9 {
                (i + 1).to_string()
            } else {
                " ".to_string()
            };
            let name_style = if s.enabled {
                Style::new().fg(s.color).add_modifier(Modifier::BOLD)
            } else {
                DIM
            };
            let mut spans = vec![
                Span::raw(if s.enabled { "[x] " } else { "[ ] " }),
                Span::styled(format!("{key} "), DIM),
                Span::styled(s.name.clone(), name_style),
                Span::styled(format!(" {}", s.count), DIM),
            ];
            match &s.state {
                TailState::Active => {}
                TailState::Waiting => {
                    spans.push(Span::styled(" waiting", Style::new().fg(Color::Yellow)))
                }
                TailState::Error(e) => {
                    spans.push(Span::styled(format!(" ! {e}"), Style::new().fg(Color::Red)))
                }
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(items)
        .block(block)
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default();
    if focused && !app.sources.is_empty() {
        state.select(Some(app.selected));
    }
    f.render_stateful_widget(list, area, &mut state);
}

fn log_title(app: &App) -> Line<'static> {
    let mut spans = vec![Span::raw(format!(
        " Log · {}/{} lines ",
        app.visible.len(),
        app.lines.len()
    ))];
    if app.paused {
        spans.push(Span::styled(
            " PAUSED ",
            Style::new().fg(Color::Black).bg(Color::Yellow),
        ));
    } else if app.follow {
        spans.push(Span::styled(
            " FOLLOW ",
            Style::new().fg(Color::Black).bg(Color::Green),
        ));
    }
    if app.hscroll > 0 {
        spans.push(Span::raw(format!(" col {} ", app.hscroll)));
    }
    if !app.show_sources {
        // list is hidden, so show here how many sources are on
        let on = app.sources.iter().filter(|s| s.enabled).count();
        spans.push(Span::styled(
            format!(" sources {on}/{} ", app.sources.len()),
            DIM,
        ));
    }
    Line::from(spans)
}

fn draw_log(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::bordered()
        .title(log_title(app))
        .border_style(border_style(app.focus == Focus::Log));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.view_height = inner.height as usize;
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    if app.visible.is_empty() {
        let text = if app.lines.is_empty() {
            "Waiting for log lines..."
        } else {
            "No line matches the filter and the selected sources."
        };
        f.render_widget(Paragraph::new(Span::styled(text, DIM)), inner);
        return;
    }
    let tag_w = app.tag_width();
    let start = app.current_top();
    let width = inner.width as usize;
    let highlight = app.filter.highlight();
    let lines: Vec<Line> = app
        .visible
        .iter()
        .skip(start)
        .take(app.view_height)
        .filter_map(|&id| {
            let entry = app.entry(id)?;
            let source = app.source(entry.source)?;
            Some(render_line(
                entry,
                source,
                tag_w,
                app.show_source_col,
                app.hscroll,
                width,
                highlight,
            ))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn base_style(level: Option<Level>) -> Style {
    match level {
        Some(Level::Error) => Style::new().fg(Color::Red),
        Some(Level::Warn) => Style::new().fg(Color::Yellow),
        Some(Level::Debug) => Style::new().fg(Color::Gray),
        Some(Level::Trace) => DIM,
        _ => Style::new(),
    }
}

fn token_style(level: Option<Level>) -> Style {
    let bold = Modifier::BOLD;
    match level {
        Some(Level::Error) => Style::new().fg(Color::Red).add_modifier(bold),
        Some(Level::Warn) => Style::new().fg(Color::Yellow).add_modifier(bold),
        Some(Level::Info) => Style::new().fg(Color::Green).add_modifier(bold),
        Some(Level::Debug) => Style::new().fg(Color::Cyan),
        Some(Level::Trace) => DIM,
        None => Style::new(),
    }
}

/// Cuts from the left, because the end of a path is the part you care about.
fn fit_left(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    let tail: String = text.chars().skip(count - keep).collect();
    format!("…{tail}")
}

fn fit(name: &str, width: usize) -> String {
    if name.chars().count() <= width {
        return name.to_string();
    }
    let mut s: String = name.chars().take(width.saturating_sub(1)).collect();
    s.push('…');
    s
}

fn render_line(
    entry: &Entry,
    source: &Source,
    tag_w: usize,
    show_tag: bool,
    hscroll: usize,
    width: usize,
    highlight: Option<&Regex>,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut avail = width;
    if show_tag {
        let name = fit(&source.name, tag_w);
        spans.push(Span::styled(
            format!("{name:<tag_w$}"),
            Style::new().fg(source.color).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" │ ", DIM));
        avail = avail.saturating_sub(tag_w + 3);
    }

    let matches: Vec<(usize, usize)> = highlight
        .map(|re| {
            re.find_iter(&entry.text)
                .filter(|m| !m.is_empty())
                .map(|m| (m.start(), m.end()))
                .collect()
        })
        .unwrap_or_default();
    let base = base_style(entry.level);
    let token = token_style(entry.level);

    let mut mi = 0;
    let mut used = 0;
    let mut current: Option<Style> = None;
    let mut buf = String::new();
    for (bi, ch) in entry.text.char_indices().skip(hscroll) {
        let w = ch.width().unwrap_or(0);
        if used + w > avail {
            break;
        }
        used += w;
        while mi < matches.len() && matches[mi].1 <= bi {
            mi += 1;
        }
        let style = if mi < matches.len() && matches[mi].0 <= bi {
            MATCH_STYLE
        } else if entry.level_span.is_some_and(|(s, e)| bi >= s && bi < e) {
            token
        } else {
            base
        };
        if current != Some(style) {
            if let Some(st) = current {
                spans.push(Span::styled(std::mem::take(&mut buf), st));
            }
            current = Some(style);
        }
        buf.push(ch);
    }
    if let Some(st) = current {
        spans.push(Span::styled(buf, st));
    }
    Line::from(spans)
}

fn draw_filter(f: &mut Frame, app: &App, area: Rect) {
    let (label, text, editing) = match app.mode {
        Mode::Filter => ("Filter", app.filter.pattern.as_str(), true),
        Mode::AddPath => ("Add file", app.input.as_str(), true),
        Mode::Normal | Mode::Browse => ("Filter", app.filter.pattern.as_str(), false),
    };
    let label_text = format!(" {label}: ");
    let label_width = label_text.width();
    let mut spans = vec![Span::styled(
        label_text,
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    )];
    if text.is_empty() && !editing {
        spans.push(Span::styled("(none)", DIM));
    } else {
        spans.push(Span::raw(text.to_string()));
    }
    if app.mode != Mode::AddPath {
        let mut flags = vec![
            if app.filter.literal {
                "literal"
            } else {
                "regex"
            }
            .to_string(),
        ];
        if app.filter.invert {
            flags.push("invert".into());
        }
        if let Some(l) = app.filter.min_level {
            flags.push(format!("level>={}", l.label()));
        }
        spans.push(Span::styled(format!("   [{}]", flags.join(" ")), DIM));
        if let Some(e) = &app.filter.error {
            spans.push(Span::styled(format!("  {e}"), Style::new().fg(Color::Red)));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    if editing {
        let x = area.x as usize + label_width + text.width();
        let x = x.min(area.right().saturating_sub(1) as usize) as u16;
        f.set_cursor_position((x, area.y));
    }
}

fn draw_hints(f: &mut Frame, app: &App, area: Rect) {
    let span = if let Some(m) = &app.message {
        Span::styled(format!(" {m}"), Style::new().fg(Color::Yellow))
    } else {
        let hint = match app.mode {
            Mode::Filter => " Enter keep · Esc cancel · Ctrl-U clear · Ctrl-W delete word",
            Mode::AddPath => " Enter add · Esc cancel",
            Mode::Browse => " Space check or uncheck a file · Enter open a directory · Esc close",
            Mode::Normal => {
                " / filter · b browse files · Tab sources · 1-9 toggle · + add · S system · v invert · l level · p pause · ? help · q quit"
            }
        };
        Span::styled(hint, DIM)
    };
    f.render_widget(Paragraph::new(Line::from(span)), area);
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn human_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["B", "K", "M", "G"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `state`: None = not followed, Some(false) = this session only, Some(true) = saved.
fn browser_row(e: &BEntry, state: Option<bool>, selected: bool, width: usize) -> Line<'static> {
    let dir_style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
    let green = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
    let yellow = Style::new().fg(Color::Yellow);
    let red = Style::new().fg(Color::Red);
    let (left, left_style, right, right_style) = match e.kind {
        BKind::Parent => ("    ../".to_string(), dir_style, String::new(), DIM),
        BKind::Dir => (format!("    {}/", e.name), dir_style, String::new(), DIM),
        BKind::File => {
            let mark = match state {
                Some(true) => "[x] ",
                Some(false) => "[~] ",
                None => "[ ] ",
            };
            let (name_style, right, right_style) = match state {
                Some(true) => (green, "saved".to_string(), green),
                Some(false) => (yellow, "this session only".to_string(), yellow),
                None if !e.readable => (DIM, "no access".to_string(), red),
                None => (Style::new(), human_size(e.size), DIM),
            };
            (format!("{mark}{}", e.name), name_style, right, right_style)
        }
    };
    let right_width = right.width();
    let left = fit(&left, width.saturating_sub(right_width + 2));
    let pad = width.saturating_sub(left.width() + right_width);
    let line = Line::from(vec![
        Span::styled(left, left_style),
        Span::raw(" ".repeat(pad)),
        Span::styled(right, right_style),
    ]);
    if selected {
        line.style(Style::new().add_modifier(Modifier::REVERSED))
    } else {
        line
    }
}

fn draw_browser(f: &mut Frame, app: &mut App, area: Rect) {
    let states = app.follow_states();
    let Some(b) = app.browser.as_mut() else {
        return;
    };
    // keep clear of the bottom two rows so the status message stays visible
    let width = area.width.min(96);
    let height = area.height.saturating_sub(2).clamp(5, 34).min(area.height);
    let rect = centered(area, width, height);
    f.render_widget(Clear, rect);
    let prefix = " Files · ";
    let room = (rect.width as usize).saturating_sub(2 + prefix.width() + 1);
    let dir = fit_left(&b.dir.display().to_string(), room);
    let block = Block::bordered()
        .title(format!("{prefix}{dir} "))
        .title_bottom(" Space check · Enter open · ← up · . hidden · / find · Esc close ")
        .border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(rect);
    f.render_widget(block, rect);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let show_extra_row = b.editing_filter || !b.filter.is_empty() || b.error.is_some();
    let list_height = inner.height.saturating_sub(show_extra_row as u16);
    b.view_height = list_height as usize;
    b.ensure_visible();

    let visible = b.visible();
    let lines: Vec<Line> = visible
        .iter()
        .enumerate()
        .skip(b.offset)
        .take(list_height as usize)
        .map(|(i, e)| {
            let state = if e.kind == BKind::File {
                states.get(&crate::config::path_key(&e.path)).copied()
            } else {
                None
            };
            browser_row(e, state, i == b.cursor, inner.width as usize)
        })
        .collect();
    let list_area = Rect::new(inner.x, inner.y, inner.width, list_height);
    if lines.is_empty() {
        f.render_widget(Paragraph::new(Span::styled("(empty)", DIM)), list_area);
    } else {
        f.render_widget(Paragraph::new(lines), list_area);
    }

    if show_extra_row {
        let row = Rect::new(inner.x, inner.y + list_height, inner.width, 1);
        if let Some(err) = &b.error {
            f.render_widget(
                Paragraph::new(Span::styled(err.clone(), Style::new().fg(Color::Red))),
                row,
            );
        } else {
            let label = "Find: ";
            let line = Line::from(vec![
                Span::styled(
                    label,
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
                Span::raw(b.filter.clone()),
            ]);
            f.render_widget(Paragraph::new(line), row);
            if b.editing_filter {
                let x = row.x as usize + label.width() + b.filter.width();
                let x = x.min(row.right().saturating_sub(1) as usize) as u16;
                f.set_cursor_position((x, row.y));
            }
        }
    }
}

/// Has to fit a 24-row terminal.
const HELP: &[&str] = &[
    "Scroll",
    "  j k  ↑ ↓  PgUp PgDn   line, page",
    "  g  G  End             top, bottom (G resumes follow)",
    "  f  p                  toggle follow, pause reading",
    "  ←  →  Home            scroll sideways, reset",
    "Filter",
    "  /                     edit the filter. The view updates as you type.",
    "                        Enter keeps it. Esc cancels.",
    "  Esc                   clear the filter",
    "  v  r  l               invert, regex or literal, minimum level",
    "Sources",
    "  Tab                   move focus between the list and the log",
    "  1-9  Space  o         toggle by number, toggle selected, only selected",
    "  a  n                  show all, show none",
    "  b                     browse directories. Check a file to follow and save it.",
    "  +                     follow another file. It is saved in the config file.",
    "  S                     follow all readable log files in /var/log",
    "  d  Del                remove the selected source (list has focus)",
    "  D                     remove all sources that are not saved (list has focus)",
    "Other",
    "  s  h  c  ?  q        source tag, source list, clear buffer, help, quit",
];

fn draw_help(f: &mut Frame, area: Rect) {
    let rect = centered(area, 78, HELP.len() as u16 + 2);
    f.render_widget(Clear, rect);
    let lines: Vec<Line> = HELP
        .iter()
        .map(|l| {
            if l.starts_with(' ') {
                Line::from(*l)
            } else {
                Line::from(Span::styled(
                    *l,
                    Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ))
            }
        })
        .collect();
    let block = Block::bordered()
        .title(" Keys ")
        .title_bottom(" any key closes ");
    f.render_widget(Paragraph::new(lines).block(block), rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::tail::TailEvent;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::mpsc::sync_channel;

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..h {
            for x in 0..w {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn app() -> App {
        let (tx, _rx) = sync_channel(16);
        let mut a = App::new(1000, 0, tx, Config::in_memory());
        a.register_source("/var/log/web.log".into());
        a.register_source("/var/log/db.log".into());
        for (s, t) in [
            (0, "INFO GET /index 200"),
            (1, "ERROR connection lost"),
            (0, "WARN slow request"),
        ] {
            a.ingest(TailEvent::Line {
                source: s,
                text: t.into(),
            });
        }
        a
    }

    #[test]
    fn draws_sources_and_lines() {
        let mut a = app();
        let s = screen(&mut a, 100, 16);
        assert!(s.contains("Sources (2)"), "{s}");
        assert!(s.contains("[x] 1 web.log"), "{s}");
        assert!(s.contains("[x] 2 db.log"), "{s}");
        assert!(s.contains("ERROR connection lost"), "{s}");
        assert!(s.contains("3/3 lines"), "{s}");
    }

    #[test]
    fn hidden_source_list_gives_the_full_width_to_the_log() {
        let mut a = app();
        a.show_sources = false;
        let s = screen(&mut a, 100, 16);
        assert!(!s.contains("Sources ("), "{s}");
        assert!(!s.contains("[x] 1 web.log"), "{s}");
        let first = s.lines().next().unwrap();
        assert!(first.starts_with("┌ Log"), "{first}");
        assert!(first.contains("sources 2/2"), "{first}");
        assert!(s.contains("ERROR connection lost"), "{s}");
        a.toggle_source(1);
        let s = screen(&mut a, 100, 16);
        assert!(s.lines().next().unwrap().contains("sources 1/2"), "{s}");
    }

    #[test]
    fn hidden_source_and_filter_change_the_screen() {
        let mut a = app();
        a.toggle_source(1);
        let s = screen(&mut a, 100, 16);
        assert!(s.contains("[ ] 2 db.log"), "{s}");
        assert!(!s.contains("connection lost"), "{s}");
        assert!(s.contains("2/3 lines"), "{s}");
    }

    #[test]
    fn highlights_matches() {
        let mut a = app();
        a.filter.pattern = "slow".into();
        a.filter.recompile();
        a.refilter();
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal.draw(|f| draw(f, &mut a)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut found = false;
        for y in 0..16 {
            for x in 0..100 {
                let cell = &buf[(x, y)];
                if cell.symbol() == "s" && cell.bg == Color::Yellow {
                    found = true;
                }
            }
        }
        assert!(found);
    }

    #[test]
    fn sidebar_shows_the_full_waiting_status() {
        let mut a = app();
        a.register_source("/var/log/late.log".into());
        let s = screen(&mut a, 100, 16);
        assert!(s.contains("late.log 0 waiting"), "{s}");
    }

    #[test]
    fn help_overlay_fits_a_24_row_terminal() {
        let mut a = app();
        a.show_help = true;
        let s = screen(&mut a, 80, 24);
        assert!(s.contains("Keys"), "{s}");
        assert!(s.contains("any key closes"), "{s}");
        assert!(
            s.contains("source tag, source list, clear buffer, help, quit"),
            "{s}"
        );
        assert!(s.contains("remove the selected source"), "{s}");
        assert!(
            s.contains("follow all readable log files in /var/log"),
            "{s}"
        );
        assert!(s.contains("browse directories"), "{s}");
    }

    fn browser_app() -> (App, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("saved.log"), vec![b'x'; 2048]).unwrap();
        std::fs::write(d.path().join("session.log"), "x").unwrap();
        std::fs::write(d.path().join("plain.log"), "x").unwrap();
        let (tx, _rx) = sync_channel(16);
        let mut a = App::new(100, 0, tx, Config::in_memory());
        a.register_source(d.path().join("saved.log"));
        a.sources[0].persisted = true;
        a.register_source(d.path().join("session.log"));
        a.browser = Some(crate::browser::Browser::open(d.path().to_path_buf()));
        a.mode = Mode::Browse;
        (a, d)
    }

    #[test]
    fn browser_shows_directories_and_the_state_of_each_file() {
        let (mut a, d) = browser_app();
        let s = screen(&mut a, 100, 24);
        assert!(s.contains("Files ·"), "{s}");
        assert!(s.contains(&d.path().display().to_string()), "{s}");
        assert!(s.contains("../"), "{s}");
        assert!(s.contains("sub/"), "{s}");
        let row = |name: &str| s.lines().find(|l| l.contains(name)).unwrap().to_string();
        assert!(row("saved.log").contains("[x] saved.log"), "{s}");
        assert!(row("saved.log").contains("saved"), "{s}");
        assert!(row("session.log").contains("[~] session.log"), "{s}");
        assert!(row("session.log").contains("this session only"), "{s}");
        assert!(row("plain.log").contains("[ ] plain.log"), "{s}");
        assert!(row("plain.log").contains("1 B"), "{s}");
        assert!(s.contains("Space check"), "{s}");
    }

    #[test]
    fn long_paths_are_shortened_from_the_left() {
        assert_eq!(fit_left("/var/log", 20), "/var/log");
        assert_eq!(fit_left("/very/long/path/to/logs", 10), "…h/to/logs");
        assert_eq!(fit_left("abc", 1), "…");
        let (mut a, d) = browser_app();
        let deep = d
            .path()
            .join("a-deeply-nested-directory-name/another-long-directory-name");
        std::fs::create_dir_all(&deep).unwrap();
        a.browser = Some(crate::browser::Browser::open(deep));
        let s = screen(&mut a, 70, 24);
        let title = s
            .lines()
            .find(|l| l.contains("Files ·"))
            .unwrap()
            .to_string();
        assert!(title.contains("another-long-directory-name"), "{title}");
        assert!(title.contains('…'), "{title}");
    }

    #[test]
    fn browser_shows_the_file_size() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(2048), "2.0 K");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 M");
    }

    #[test]
    fn browser_highlights_the_cursor_row_and_shows_the_filter() {
        let (mut a, _d) = browser_app();
        {
            let b = a.browser.as_mut().unwrap();
            b.filter = "plain".into();
            b.filter_changed();
        }
        let s = screen(&mut a, 100, 24);
        assert!(s.contains("Find: plain"), "{s}");
        assert!(s.contains("plain.log"), "{s}");
        assert!(!s.contains("saved.log"), "{s}");

        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut a)).unwrap();
        let buf = terminal.backend().buffer().clone();
        let mut reversed_rows = 0;
        for y in 0..24 {
            let line: String = (0..100).map(|x| buf[(x, y)].symbol().to_string()).collect();
            if line.contains("plain.log") {
                let cell = &buf[(line.find("plain").map(|i| i as u16).unwrap_or(0) % 100, y)];
                if cell.modifier.contains(Modifier::REVERSED) {
                    reversed_rows += 1;
                }
            }
        }
        assert!(reversed_rows >= 1);
    }

    #[test]
    fn browser_keeps_the_status_message_visible() {
        let (mut a, _d) = browser_app();
        a.message = Some("Saved plain.log".into());
        let s = screen(&mut a, 100, 24);
        assert!(s.contains("Saved plain.log"), "{s}");
    }

    #[test]
    fn removed_source_disappears_from_the_screen() {
        let mut a = app();
        a.focus = Focus::Sources;
        a.on_key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char('d'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ));
        let s = screen(&mut a, 100, 16);
        assert!(!s.contains("[x] 1 web.log"), "{s}");
        assert!(!s.contains("INFO GET /index 200"), "{s}");
        assert!(s.contains("[x] 1 db.log"), "{s}");
        assert!(s.contains("Sources (1)"), "{s}");
        assert!(s.contains("Removed web.log"), "{s}");
    }
}
