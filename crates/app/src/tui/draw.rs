//! Drawing: one function per pane, all of them pure over [`App`].
//!
//! Colour is never the only signal — every state also carries its word
//! (`RUNNING`, `DONE`, `FAULT`, ...), the same rule `bpic-ui` holds itself to.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, List, ListItem, ListState, Paragraph, Row, Table, Wrap},
    Frame,
};

use super::state::{App, Phase, View};

pub fn frame(app: &mut App, f: &mut Frame) {
    // Hit regions belong to this frame only: clear first, so a click can never
    // land on a rect a previous layout drew.
    app.hit.tabs.clear();
    app.hit.site_rows.clear();

    let chunks = Layout::vertical([
        Constraint::Length(3), // header
        Constraint::Length(1), // pane tabs (clickable)
        Constraint::Min(4),    // body
        Constraint::Length(1), // status bar
    ])
    .split(f.area());

    draw_header(app, f, chunks[0]);
    draw_tabs(app, f, chunks[1]);
    match app.view {
        View::Dashboard => draw_dashboard(app, f, chunks[2]),
        View::Events => draw_list(app, f, chunks[2], event_lines(app)),
        View::Uart => draw_list(app, f, chunks[2], app.site().uart_lines()),
        View::Result => draw_list(app, f, chunks[2], result_lines(app)),
        View::Recipe => draw_recipe(app, f, chunks[2]),
    }
    draw_status(app, f, chunks[3]);

    if app.help {
        draw_help(f);
    }
}

/// The clickable pane strip. The recorded rects are what a mouse click is
/// tested against — the visual and the hit target can never drift apart.
fn draw_tabs(app: &mut App, f: &mut Frame, area: Rect) {
    app.hit.tabs_y = area.y;
    let mut spans: Vec<Span> = vec![Span::styled(
        " panes ",
        Style::default().fg(Color::DarkGray),
    )];
    let mut x = area.x + 7; // " panes " is 7 cells
    for (i, v) in View::ALL.iter().enumerate() {
        let label = format!("{}{}{}", i + 1, ':', v.title());
        let style = if *v == app.view {
            Style::default().fg(Color::Black).bg(Color::Cyan).bold()
        } else {
            Style::default().fg(Color::Cyan)
        };
        let span = Span::styled(format!(" {label} "), style);
        let w = span.width() as u16;
        app.hit.tabs.push((x, x + w, *v));
        x += w;
        spans.push(span);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn phase_style(p: Phase) -> Style {
    match p {
        Phase::Idle => Style::default().fg(Color::DarkGray),
        Phase::Running => Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
        Phase::Done => Style::default().fg(Color::Green),
        Phase::Fault => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    }
}

fn draw_header(app: &App, f: &mut Frame, area: Rect) {
    let (pass, ran) = app.yield_stats();
    let mode = if app.running() { "RUNNING" } else { "IDLE" };
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " BPIC ",
            Style::default().fg(Color::Black).bg(Color::Cyan).bold(),
        ),
        Span::raw(" station console   "),
        Span::styled(
            format!("profile={}", app.profile),
            Style::default().fg(Color::Cyan),
        ),
        Span::raw("   mode="),
        Span::styled("SIM", Style::default().fg(Color::Blue).bold()),
        Span::raw("   run="),
        Span::raw(app.run_id.clone()),
        Span::raw("   scenario="),
        Span::styled(
            app.scenario_name.clone(),
            Style::default().fg(Color::Magenta),
        ),
        Span::raw("   "),
        Span::styled(
            mode,
            phase_style(if app.running() {
                Phase::Running
            } else {
                Phase::Idle
            }),
        ),
        Span::raw(format!("   yield {pass}/{ran}")),
    ]))
    .block(Block::default().borders(Borders::ALL));
    f.render_widget(header, area);
}

fn draw_dashboard(app: &mut App, f: &mut Frame, area: Rect) {
    let cols = Layout::horizontal([Constraint::Min(40), Constraint::Length(42)]).split(area);

    let header =
        Row::new(["SITE", "PHASE", "STATE", "CURRENT STEP", "EVENTS", "NOTE"].map(Cell::from))
            .style(Style::default().add_modifier(Modifier::REVERSED));

    let rows: Vec<Row> = app
        .sites
        .iter()
        .map(|s| {
            let note = s.reason.as_deref().unwrap_or("");
            Row::new(vec![
                Cell::from(format!("{}", s.site)),
                Cell::from(Span::styled(s.phase.label(), phase_style(s.phase))),
                Cell::from(s.state_text.clone()),
                Cell::from(s.current_step.clone().unwrap_or_else(|| "—".into())),
                Cell::from(format!("{}", s.events.len())),
                Cell::from(ellipsize(note, 30)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
            Constraint::Length(9),
            Constraint::Length(13),
            Constraint::Min(14),
            Constraint::Length(7),
            Constraint::Length(31),
        ],
    )
    .header(header)
    .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED))
    .block(Block::default().title(" sites ").borders(Borders::ALL));

    // Record where each site row landed: border(1) + table header(1) above the
    // first row, one line per site.
    app.hit.site_rows = (0..app.sites.len())
        .map(|i| (cols[0].y + 2 + i as u16, i))
        .collect();

    let mut state = ratatui::widgets::TableState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(table, cols[0], &mut state);

    // Right pane: the selected site at a glance — identity of the run, the
    // verdict vocabulary, and the recorded reason. Text first, colour second.
    let s = app.site();
    let verdict = s
        .summary
        .as_ref()
        .map(|sum| sum.render())
        .unwrap_or_else(|| vec![String::from("(no run yet)")]);
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            format!(" site {} ", s.site),
            Style::default().fg(Color::Cyan).bold(),
        )),
        Line::from(format!("phase: {}", s.phase.label())),
        Line::from(format!("state: {}", s.state_text)),
    ];
    if let Some(r) = &s.reason {
        lines.push(Line::from(Span::styled(
            format!("reason: {r}"),
            Style::default().fg(Color::Red),
        )));
    }
    lines.push(Line::from(""));
    lines.extend(verdict.into_iter().map(Line::raw));

    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(" site detail ")
                .borders(Borders::ALL),
        ),
        cols[1],
    );
}

fn event_lines(app: &App) -> Vec<String> {
    app.all_events()
        .iter()
        .map(|e| crate::uart_log::render_event(e))
        .collect()
}

fn result_lines(app: &App) -> Vec<String> {
    let mut out = Vec::new();
    for s in &app.sites {
        out.push(format!("── site {} ──────────────────────────", s.site));
        match &s.summary {
            Some(sum) => out.extend(sum.render()),
            None => out.push(String::from("(no run yet)")),
        }
        out.push(String::new());
    }
    if out.is_empty() {
        out.push(String::from("(nothing recorded)"));
    }
    out
}

fn draw_list(app: &mut App, f: &mut Frame, area: Rect, lines: Vec<String>) {
    let items: Vec<ListItem> = lines
        .iter()
        .map(|l| {
            let style = if l.contains("FAULT") || l.contains("!!") || l.contains("fail") {
                Style::default().fg(Color::Red)
            } else if l.contains("pass") || l.contains("done") {
                Style::default().fg(Color::Green)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(Span::styled(l.clone(), style)))
        })
        .collect();

    let total = items.len();
    let visible = area.height.saturating_sub(2) as usize;
    if app.follow {
        app.scroll = total.saturating_sub(visible) as u16;
    }
    let start = app.scroll as usize;

    let title = format!(
        " {} — site {} (scroll {}/{}, f=follow) ",
        app.view.title(),
        app.site().site,
        app.scroll,
        total
    );

    let mut state = ListState::default();
    state.select(Some(start.min(total.saturating_sub(1))));
    f.render_stateful_widget(
        List::new(items)
            .block(Block::default().title(title).borders(Borders::ALL))
            .highlight_style(Style::default().bg(Color::DarkGray)),
        area,
        &mut state,
    );
}

fn draw_recipe(app: &mut App, f: &mut Frame, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    match &app.recipe {
        Some(recipe) => {
            lines.push(Line::from(Span::styled(
                format!(" recipe: {} ({} steps)", recipe.id, recipe.steps.len()),
                Style::default().fg(Color::Cyan),
            )));
            for (i, step) in recipe.steps.iter().enumerate() {
                lines.push(Line::from(format!("  {i}. {}", step.name())));
            }
        }
        None => lines.push(Line::from("(no recipe loaded — pass --recipe)")),
    }
    lines.push(Line::from(""));
    if app.lint_warnings.is_empty() {
        lines.push(Line::from(Span::styled(
            "lint: no warnings",
            Style::default().fg(Color::Green),
        )));
    } else {
        for w in &app.lint_warnings {
            lines.push(Line::from(Span::styled(
                format!("lint: {w}"),
                Style::default().fg(Color::Yellow),
            )));
        }
    }
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .title(" recipe / lint ")
                .borders(Borders::ALL),
        ),
        area,
    );
}

fn draw_status(app: &App, f: &mut Frame, area: Rect) {
    let keys = if app.running() {
        "tab:view  ↑↓:site  q:quit"
    } else {
        "r:run  s:scenario  x:reset  tab:view  1-5:pane  ↑↓:select/scroll  ?:help  q:quit"
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {} ", app.status),
                Style::default().fg(Color::Black).bg(Color::Gray),
            ),
            Span::raw(format!("  {keys}")),
        ])),
        area,
    );
}

fn draw_help(f: &mut Frame) {
    let area = centered(58, 20, f.area());
    let body = vec![
        Line::from(Span::styled(
            " BPIC station console — keys ",
            Style::default().bold(),
        )),
        Line::from(""),
        Line::from(" r        run the recipe on all sites (sim, streamed live)"),
        Line::from(" s        cycle scenario (ok / missing-suffix / wrong-fixture /"),
        Line::from("          partial-frame / uncalibrated)"),
        Line::from(" x        reset the board (clears presentation, keeps journal)"),
        Line::from(""),
        Line::from(" mouse    click pane tabs / site rows · wheel scrolls"),
        Line::from(" tab      next pane        1-5   jump to pane"),
        Line::from(" ↑ / k    select site / scroll up"),
        Line::from(" ↓ / j    select site / scroll down"),
        Line::from(" PgUp/Dn  scroll by page   g / G   top / bottom"),
        Line::from(" f        toggle follow (pin list to newest line)"),
        Line::from(""),
        Line::from(" ?        this help        q       quit"),
        Line::from(""),
        Line::from(Span::styled(
            " Runs are SIM-only by design: production modes are unwired",
            Style::default(),
        )),
        Line::from(Span::styled(
            " until preflight lands (plan §4). Events shown == journal events.",
            Style::default(),
        )),
    ];
    f.render_widget(ratatui::widgets::Clear, area);
    f.render_widget(
        Paragraph::new(body).block(
            Block::default()
                .title(" help ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Black)),
        ),
        area,
    );
}

fn centered(w: u16, h: u16, area: Rect) -> Rect {
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect {
        x,
        y,
        width: w.min(area.width),
        height: h.min(area.height),
    }
}

fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}
