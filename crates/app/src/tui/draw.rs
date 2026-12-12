//! Drawing: one function per pane, all of them pure over [`App`].
//!
//! Colour is never the only signal — every state also carries its word
//! (`RUNNING`, `DONE`, `FAULT`, ...), the same rule `bpic-ui` holds itself to.
//!
//! Layout rules (skill: responsive design): panes fold away below their
//! minimum instead of shrinking; the dashboard keeps its load-bearing columns
//! (SITE/PHASE/STATE/STEP) and drops the rest as width runs out; below the
//! floor the console says it is too small instead of drawing a broken frame.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, Wrap},
    Frame,
};

use super::state::{self, App, Phase, View};
use crate::{ModeAvailability, StationMode};

pub fn frame(app: &mut App, f: &mut Frame) {
    // Hit regions belong to this frame only: clear first, so a click can never
    // land on a rect a previous layout drew.
    app.hit.tabs.clear();
    app.hit.site_rows.clear();

    let size = f.area();
    if size.width < state::MIN_WIDTH || size.height < state::MIN_HEIGHT {
        draw_too_small(f, size);
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(2), // header: identity + health (Rev5 §4)
        Constraint::Length(1), // pane tabs (clickable; digits 1-6)
        Constraint::Min(3),    // body
        Constraint::Length(2), // footer: yield/alerts + status/hints
    ])
    .split(size);

    draw_header(app, f, chunks[0]);
    draw_tabs(app, f, chunks[1]);
    match app.view {
        View::Dashboard => draw_dashboard(app, f, chunks[2]),
        View::Events => draw_list(app, f, chunks[2], event_lines(app)),
        View::Uart => draw_list(app, f, chunks[2], app.site().uart_lines()),
        View::Result => draw_list(app, f, chunks[2], result_lines(app)),
        View::Recipe => draw_recipe(app, f, chunks[2]),
        View::Mcu => draw_mcu(app, f, chunks[2]),
    }
    draw_footer(app, f, chunks[3]);

    if app.login_open {
        draw_login_overlay(app, f, size);
    } else if app.help {
        draw_help(f);
    } else if app.mode_open {
        draw_mode_picker(app, f, size);
    } else if app.health_open {
        draw_health_overlay(app, f, size);
    } else if app.trace_open {
        draw_trace_overlay(app, f, size);
    } else if app.detail_open && app.view == View::Dashboard {
        draw_detail_overlay(app, f, size);
    }
}

/// The plain-text lines of the current pane, when the pane *is* a list that
/// visual mode can select over. One source of truth for both the renderer
/// and `y` (yank), so what you select is literally what gets copied.
pub fn pane_lines(app: &App) -> Option<Vec<String>> {
    match app.view {
        View::Events => Some(event_lines(app)),
        View::Uart => Some(app.site().uart_lines()),
        View::Result => Some(result_lines(app)),
        _ => None,
    }
}

/// Visual selection range as (first, last-excl) absolute line indices, or
/// None outside visual mode.
pub fn visual_range(app: &App) -> Option<(usize, usize)> {
    if !app.visual {
        return None;
    }
    let a = app.anchor.min(app.cursor);
    let b = app.anchor.max(app.cursor) + 1;
    Some((a, b))
}

/// The clickable pane strip: short label + jump digit, no decoration. The
/// recorded rects are what a mouse click is tested against — the visual and
/// the hit target can never drift apart.
const TAB_LABELS: [&str; 6] = ["SITES", "EVENTS", "UART", "RESULT", "RECIPE", "MCU"];

fn draw_tabs(app: &mut App, f: &mut Frame, area: Rect) {
    app.hit.tabs_y = area.y;
    let mut spans: Vec<Span> = Vec::new();
    let mut x = area.x;
    for (i, v) in View::ALL.iter().enumerate() {
        let label = format!("{}:{} ", i + 1, TAB_LABELS[i]);
        let style = if *v == app.view {
            Style::default().fg(Color::Black).bg(Color::Cyan).bold()
        } else {
            Style::default().fg(Color::Cyan)
        };
        let span = Span::styled(label, style);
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
        // Aborted is an operator action, not a danger and not a success: it
        // gets its own colour so it never reads as either.
        Phase::Aborted => Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD),
    }
}

/// Two lines, no border: the terminal edge already frames the app, and the
/// tab strip below separates header from body.
///
/// Line 1 is the operating identity Rev5 §4 reserves the header for: mode
/// (SIM), and safety/handler/MES health — each a *word*, never colour alone.
/// Line 2 is the run context (lot/route/operator, run id, scenario, recipe).
/// Health is derived from recorded facts, never asserted: `safety` reflects
/// whether any site faulted; `handler` is SIM because the handler is
/// simulated; `mes` is absent because SIM ships no MES client.
fn draw_header(app: &App, f: &mut Frame, area: Rect) {
    let faulted = app.sites.iter().any(|s| s.phase == Phase::Fault);
    let (safety, safety_color) = if faulted {
        ("FAULT", Color::Red)
    } else {
        ("OK", Color::Green)
    };
    let online = app.mcu_rows.iter().filter(|r| r.state == "ONLINE").count();
    let mcu_part = if app.mcu_rows.is_empty() {
        String::new()
    } else {
        format!("  ·  mcu {online}/{}", app.mcu_rows.len())
    };
    // Signed-in identity (`L`). "—" when nobody is signed in — absent data
    // renders as absent data, never as a blank that could be misread. The
    // role tag is text (ENG/OPR), so the header never depends on colour.
    let user_part = match &app.session {
        Some(s) => format!("  ·  user:{}({})", s.name, s.role.tag()),
        None => String::from("  ·  user:—"),
    };
    let top = Line::from(vec![
        Span::styled(
            " BPIC ",
            Style::default().fg(Color::Black).bg(Color::Cyan).bold(),
        ),
        // The mode badge is the station's active mode — always visible, so
        // "what mode am I in?" never needs a manual (and `M` answers "how do
        // I change it?"). Text first: colour is never the only signal.
        Span::styled(
            format!(" {} ", app.mode.badge()),
            Style::default().fg(Color::Black).bg(Color::Yellow).bold(),
        ),
        Span::raw("  safety:"),
        Span::styled(
            safety,
            Style::default().fg(safety_color).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  handler:SIM  mes:—"),
        Span::styled(mcu_part, Style::default().fg(Color::DarkGray)),
        Span::styled(user_part, Style::default().fg(Color::DarkGray)),
    ]);
    let recipe_id = app.recipe.as_ref().map(|r| r.id.as_str()).unwrap_or("—");
    let bottom = Line::from(Span::styled(
        format!(
            "  lot:{}  route:{}  op:{}  ·  profile:{}  ·  run {}  ·  scenario {}  ·  recipe {}",
            app.lot.as_deref().unwrap_or("—"),
            app.route.as_deref().unwrap_or("—"),
            app.operator.as_deref().unwrap_or("sim"),
            app.profile,
            app.run_id,
            app.scenario_name,
            recipe_id
        ),
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(Paragraph::new(vec![top, bottom]), area);
}

/// Dashboard site-table columns: (header, width, priority). Priority 0 is
/// mandatory and never hidden (Rev5: `site` and `state` are mandatory); the
/// rest fold from the right as width runs out. A hidden column's data stays
/// one `Enter` away in the detail overlay, so folding de-emphasises — it never
/// loses. Equal priority keeps declaration order (deterministic, plan G5).
const SITE_COLS: &[(&str, u16, u8)] = &[
    ("SITE", 5, 0),
    ("STATE", 11, 0),
    ("STEP", 13, 1),
    ("ELAPSED", 7, 2),
    ("LAST VAL", 9, 3),
    ("FIRST FAIL", 12, 4),
    ("DUT ID", 9, 5),
    ("LL/UL", 9, 6),
    ("BIN", 5, 7),
    ("PHASE", 8, 8),
    ("EVENTS", 6, 9),
    ("NOTE", 20, 10),
];

/// One cell of a site row, by column index into [`SITE_COLS`]. Every value is
/// a recorded fact or an honest `—`; nothing is invented to fill a column.
fn site_cell(s: &state::SiteState, ci: usize) -> Cell<'_> {
    match ci {
        0 => Cell::from(format!("{}", s.site)),
        1 => Cell::from(Span::styled(s.state_text.clone(), phase_style(s.phase))),
        2 => Cell::from(s.current_step.clone().unwrap_or_else(|| "—".into())),
        3 => Cell::from(match s.elapsed_ms() {
            Some(ms) => format!("{:.1}s", ms as f64 / 1000.0),
            None => "—".into(),
        }),
        4 => Cell::from(s.last_value_display()),
        5 => Cell::from(s.first_failure.clone().unwrap_or_else(|| "—".into())),
        6 => Cell::from(s.dut_id.clone().unwrap_or_else(|| "—".into())),
        7 => Cell::from(match (&s.ll, &s.ul) {
            (Some(l), Some(u)) => format!("{l}/{u}"),
            _ => "—".into(),
        }),
        8 => Cell::from(match (&s.hbin, &s.sbin) {
            (Some(h), Some(b)) => format!("{h}/{b}"),
            _ => "—".into(),
        }),
        9 => Cell::from(Span::styled(s.phase.label(), phase_style(s.phase))),
        10 => Cell::from(format!("{}", s.events.len())),
        11 => Cell::from(ellipsize(s.reason.as_deref().unwrap_or(""), 19)),
        _ => Cell::from(""),
    }
}

/// Greedy column fit in priority order: mandatory columns (priority 0) always
/// land; the rest land while they fit, and the first that does not ends the
/// ladder. Deterministic — the same width always yields the same columns — and
/// pinned by tests (plan G5). Returns column indices into [`SITE_COLS`], in
/// display order.
fn fit_columns(table_width: u16) -> Vec<usize> {
    let mut shown = Vec::new();
    let mut used = 0u16;
    for (i, &(_, cw, pri)) in SITE_COLS.iter().enumerate() {
        if pri == 0 || used + cw <= table_width {
            shown.push(i);
            used += cw;
        } else {
            break;
        }
    }
    shown
}

fn draw_dashboard(app: &mut App, f: &mut Frame, area: Rect) {
    let w = area.width;
    let show_detail = w >= state::DETAIL_FOLD_WIDTH;

    // Detail-on-drill: the side pane needs ~42 columns beside the table;
    // below that it folds away and `Enter` opens it as an overlay.
    let (table_area, detail_area) = if show_detail {
        let cols = Layout::horizontal([Constraint::Min(40), Constraint::Length(42)]).split(area);
        (cols[0], Some(cols[1]))
    } else {
        (area, None)
    };

    let visible = app.visible_sites();
    let table_width = table_area.width.saturating_sub(2); // borders

    // Greedy fit in priority order (plan G5); deterministic, pinned by tests.
    let shown = fit_columns(table_width);

    let mut constraints: Vec<Constraint> = Vec::new();
    let mut header_cells: Vec<Cell> = Vec::new();
    for &i in &shown {
        let (h, cw, _) = SITE_COLS[i];
        constraints.push(Constraint::Length(cw));
        header_cells.push(Cell::from(h));
    }
    let header = Row::new(header_cells).style(Style::default().add_modifier(Modifier::REVERSED));

    let rows: Vec<Row> = visible
        .iter()
        .map(|&si| {
            let s = &app.sites[si];
            Row::new(shown.iter().map(|&ci| site_cell(s, ci)).collect::<Vec<_>>())
        })
        .collect();

    let title = if app.filter.is_empty() {
        String::from(" sites ")
    } else {
        format!(
            " sites — filter: {} — {}/{} sites ",
            app.filter,
            visible.len(),
            app.sites.len()
        )
    };
    let table = Table::new(rows, constraints)
        .header(header)
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .block(Block::default().title(title).borders(Borders::ALL));

    // Record where each *visible* row landed — mapped back to its site index —
    // but only while the table is unobstructed: a click behind the help modal,
    // the detail overlay, or a health/trace overlay must not select a row the
    // operator cannot see.
    if !app.help && !app.detail_open && !app.health_open && !app.trace_open {
        app.hit.site_rows = visible
            .iter()
            .enumerate()
            .map(|(row, &si)| (table_area.y + 2 + row as u16, si))
            .collect();
    }

    let mut state = ratatui::widgets::TableState::default();
    if let Some(pos) = visible.iter().position(|&i| i == app.selected) {
        state.select(Some(pos));
    }
    f.render_stateful_widget(table, table_area, &mut state);

    if let Some(da) = detail_area {
        f.render_widget(
            Paragraph::new(site_detail_lines(app)).block(
                Block::default()
                    .title(" site detail ")
                    .borders(Borders::ALL),
            ),
            da,
        );
    }
}

/// The selected site at a glance — identity of the run, the verdict
/// vocabulary, and the recorded reason. Text first, colour second. Shared by
/// the dashboard's side pane and the narrow-terminal overlay, so the two can
/// never show different facts. This is also where a column folded away by
/// width is recovered: every `SITE_COLS` value lives here.
fn site_detail_lines(app: &App) -> Vec<Line<'static>> {
    let s = app.site();
    let verdict = s
        .summary
        .as_ref()
        .map(|sum| sum.render())
        .unwrap_or_else(|| vec![String::from("(no run yet)")]);
    let elapsed = match s.elapsed_ms() {
        Some(ms) => format!("{:.1} s", ms as f64 / 1000.0),
        None => String::from("—"),
    };
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            format!(" site {} ", s.site),
            Style::default().fg(Color::Cyan).bold(),
        )),
        Line::from(format!("phase     : {}", s.phase.label())),
        Line::from(format!("state     : {}", s.state_text)),
        Line::from(format!("dut       : {}", s.dut_id.as_deref().unwrap_or("—"))),
        Line::from(format!("elapsed   : {elapsed}")),
        Line::from(format!("last val  : {}", s.last_value_display())),
        Line::from(format!(
            "ll/ul     : {} / {}",
            s.ll.as_deref().unwrap_or("—"),
            s.ul.as_deref().unwrap_or("—")
        )),
        Line::from(format!(
            "bin       : {} / {}",
            s.hbin.as_deref().unwrap_or("—"),
            s.sbin.as_deref().unwrap_or("—")
        )),
        Line::from(format!(
            "first fail: {}",
            s.first_failure.as_deref().unwrap_or("—")
        )),
        // Verdict and sort authorisation are separate facts (plan G3): a PASS
        // verdict does not release a part to sort. Showing them on one line
        // keeps the distinction visible exactly where someone might conflate
        // them.
        Line::from(format!(
            "sort      : {}  (verdict: {})",
            s.sort_state.label(),
            s.summary
                .as_ref()
                .map(|sum| sum.verdict.tag())
                .unwrap_or("—")
        )),
    ];
    if let Some(r) = &s.reason {
        lines.push(Line::from(Span::styled(
            format!("reason    : {r}"),
            Style::default().fg(Color::Red),
        )));
    }
    lines.push(Line::from(""));
    lines.extend(verdict.into_iter().map(Line::raw));
    lines
}

/// The folded detail pane, opened as an overlay (Enter / Esc toggle it).
fn draw_detail_overlay(app: &App, f: &mut Frame, area: Rect) {
    let lines = site_detail_lines(app);
    let h = (lines.len() as u16 + 4).clamp(6, area.height.saturating_sub(2));
    let w = 64.min(area.width.saturating_sub(4));
    let rect = centered(w, h, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(" site detail — Enter/Esc close ")
                .borders(Borders::ALL),
        ),
        rect,
    );
}

fn event_lines(app: &App) -> Vec<String> {
    app.all_events()
        .iter()
        .map(|e| crate::uart_log::render_event(e))
        .collect()
}

/// Station health summary (F2 overlay, Rev5 §4): mode, safety/handler/MES,
/// storage, MCU, profile — every line derived from a recorded fact, nothing
/// asserted and nothing actuating.
fn health_lines(app: &App) -> Vec<Line<'static>> {
    let faulted = app.sites.iter().any(|s| s.phase == Phase::Fault);
    let online = app.mcu_rows.iter().filter(|r| r.state == "ONLINE").count();
    let journal = app
        .journal_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "— (no run yet)".into());
    vec![
        Line::from(Span::styled(" station health ", Style::default().bold())),
        Line::from(""),
        Line::from(" mode     : SIM — production modes are unwired (plan §4)"),
        Line::from(vec![
            Span::raw(" safety   : "),
            Span::styled(
                if faulted { "FAULT" } else { "OK" },
                Style::default()
                    .fg(if faulted { Color::Red } else { Color::Green })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(if faulted {
                " — a site faulted; safedown engaged"
            } else {
                " — no site faulted"
            }),
        ]),
        Line::from(" handler  : SIM — simulated, no physical handler attached"),
        Line::from(" mes      : — not connected in SIM"),
        Line::from(format!(
            " storage  : journal {} ({})",
            journal,
            if app.journal_written { "written" } else { "not written" }
        )),
        Line::from(format!(
            " mcu      : {online}/{} devices online — pane 6 (m) for detail",
            app.mcu_rows.len()
        )),
        Line::from(format!(" profile  : {}", app.profile)),
        Line::from(format!(" run      : {}", app.run_id)),
        Line::from(""),
        Line::from(Span::styled(
            " every value above is derived from recorded facts; nothing here",
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(Span::styled(
            " is asserted, and nothing here actuates hardware.",
            Style::default().fg(Color::DarkGray),
        )),
    ]
}

/// The raw event journal (F3 overlay, Rev5 §4) — the audit view: every recorded
/// fact with its envelope, in monotonic order. Complements the Events pane
/// (the human view); this is what an engineer diagnoses from.
fn trace_lines(app: &App) -> Vec<String> {
    let events = app.all_events();
    if events.is_empty() {
        return vec![String::from(
            "(no events recorded — press r to run, then F3 again)",
        )];
    }
    let mut out = vec![format!(
        "engineering trace — {} events, monotonic order (audit view)",
        events.len()
    )];
    out.push(String::new());
    for e in &events {
        let jump = if e.clock_jump { " [CLOCK JUMP]" } else { "" };
        let payload = e.payload.to_string();
        // Ellipsize by display width so a huge payload cannot blow the row.
        let payload = if payload.chars().count() > 64 {
            format!("{}…", payload.chars().take(63).collect::<String>())
        } else {
            payload
        };
        out.push(format!(
            "{:>9}  s{:<2} {:<14} {}{}  {}",
            e.ts_mono_ms,
            e.site,
            format!("{:?}", e.kind),
            e.event_id,
            jump,
            payload
        ));
    }
    out
}

/// The health overlay: a centered box, fixed content (no scroll — it is short).
fn draw_health_overlay(app: &App, f: &mut Frame, area: Rect) {
    let lines = health_lines(app);
    let h = (lines.len() as u16 + 4).clamp(8, area.height.saturating_sub(2));
    let w = 74.min(area.width.saturating_sub(4));
    let rect = centered(w, h, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(" station health — F2/Esc close ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Black)),
        ),
        rect,
    );
}

/// The trace overlay: a centered, scrollable box over the raw journal. It does
/// not auto-follow — an inspection view you scroll back through is the point.
fn draw_trace_overlay(app: &App, f: &mut Frame, area: Rect) {
    let lines = trace_lines(app);
    let total = lines.len();
    let visible = area.height.saturating_sub(4) as usize;
    let start = (app.scroll as usize).min(total.saturating_sub(1));
    let end = (start + visible).min(total);
    let window: Vec<Line> = lines[start..end].iter().map(|l| Line::from(l.clone())).collect();
    let h = area.height.saturating_sub(4).max(8);
    let w = 96.min(area.width.saturating_sub(4));
    let rect = centered(w, h, area);
    f.render_widget(Clear, rect);
    let title = if total > visible {
        format!(
            " engineering trace {}-{} of {} — j/k scroll, Esc close ",
            start + 1,
            end,
            total
        )
    } else {
        String::from(" engineering trace — Esc close ")
    };
    f.render_widget(
        Paragraph::new(window)
            .block(Block::default().title(title).borders(Borders::ALL)),
        rect,
    );
}

/// The mode picker (`M`): every station mode with what it would need. The
/// highlighted entry is the candidate, the current mode is labelled, and an
/// unservable mode shows its refusal reason right beside it — this overlay is
/// the whole answer to "how do I switch modes, and why can't I?".
/// The sign-in overlay (`L`). The password renders as one `*` per character —
/// what was typed never appears on screen, and the store keeps only hashes.
fn draw_login_overlay(app: &App, f: &mut Frame, area: Rect) {
    let focus = |on: bool| {
        if on {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        }
    };
    let mut body = vec![
        Line::from(Span::styled(
            "sign in — engineer views",
            Style::default().bold(),
        )),
        Line::from(""),
        Line::from(vec![
            Span::raw(" name      "),
            Span::styled(app.login_name.clone(), focus(!app.login_pw_focus)),
        ]),
        Line::from(vec![
            Span::raw(" password  "),
            Span::styled(
                "*".repeat(app.login_pw.chars().count()),
                focus(app.login_pw_focus),
            ),
        ]),
        Line::from(""),
    ];
    if let Some(e) = &app.login_error {
        body.push(Line::from(Span::styled(
            format!(" {e}"),
            Style::default().fg(Color::Red),
        )));
    }
    body.push(Line::from(Span::styled(
        " accounts: bpic users add — Tab field · Enter sign in · Esc cancel",
        Style::default().fg(Color::DarkGray),
    )));
    let rect = centered(64, body.len() as u16 + 2, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(body).block(
            Block::default()
                .title(" sign in ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Black)),
        ),
        rect,
    );
}

fn draw_mode_picker(app: &App, f: &mut Frame, area: Rect) {
    let mut body = vec![
        Line::from(Span::styled(
            format!("station mode — current: {}", app.mode.badge()),
            Style::default().bold(),
        )),
        Line::from(""),
    ];
    for (i, m) in StationMode::ALL.iter().enumerate() {
        let selected = i == app.mode_selected;
        let marker = if selected { ">" } else { " " };
        let name_style = if selected {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let (avail, avail_style, reason) = match m.availability() {
            ModeAvailability::Served => (
                "served",
                Style::default().fg(Color::Green),
                String::new(),
            ),
            ModeAvailability::Refused(r) => (
                "refused",
                Style::default().fg(Color::Yellow),
                format!(" — {r}"),
            ),
        };
        let current = if *m == app.mode { "  (current)" } else { "" };
        body.push(Line::from(vec![
            Span::styled(format!(" {marker} "), Style::default().fg(Color::Cyan)),
            Span::styled(format!("{:<12}", m.badge()), name_style),
            Span::styled(format!("{avail}{current}"), avail_style),
            Span::styled(reason, Style::default().fg(Color::DarkGray)),
        ]));
    }
    body.push(Line::from(""));
    body.push(Line::from(Span::styled(
        " j/k select · Enter apply · M/Esc close",
        Style::default().fg(Color::DarkGray),
    )));
    let rect = centered(78, body.len() as u16 + 2, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(body).block(
            Block::default()
                .title(" mode ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Black)),
        ),
        rect,
    );
}

fn result_lines(app: &App) -> Vec<String> {
    let mut out = Vec::new();
    for s in &app.sites {
        out.push(format!("── site {} ──────────────────────────", s.site));
        match &s.summary {
            Some(sum) => {
                out.extend(sum.render());
                // The summary's `result` line is the DUT verdict; this is the
                // separate sort authorisation (plan G3) — a verdict alone never
                // releases a part.
                out.push(format!(
                    "sort          : {} (verdict alone never releases)",
                    s.sort_state.label()
                ));
            }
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
    let sel = visual_range(app);
    let items: Vec<ListItem> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let mut style = if l.contains("FAULT") || l.contains("!!") || l.contains("fail") {
                Style::default().fg(Color::Red)
            } else if l.contains("pass") || l.contains("done") {
                Style::default().fg(Color::Green)
            } else {
                Style::default()
            };
            // Visual selection wins over the fault/pass tint: what you are
            // about to yank must read as selected.
            if let Some((a, b)) = sel {
                if i >= a && i < b {
                    style = style.add_modifier(Modifier::REVERSED);
                }
            }
            ListItem::new(Line::from(Span::styled(l.clone(), style)))
        })
        .collect();

    let total = items.len();
    let visible = area.height.saturating_sub(2) as usize;
    if app.follow {
        app.scroll = total.saturating_sub(visible) as u16;
    }
    let start = app.scroll as usize;
    let end = (start + visible).min(total);

    // The title says where you are in the list (line range, not a raw
    // offset) and whether follow is holding it there.
    let title = if app.visual {
        let (a, b) = sel.unwrap_or((0, 0));
        format!(
            " {} — VISUAL {}-{} of {} — y:yank Esc:normal ",
            app.view.title(),
            a + 1,
            b,
            total
        )
    } else if total == 0 {
        format!(" {} — site {} — empty ", app.view.title(), app.site().site)
    } else {
        let follow = if app.follow { " · FOLLOW" } else { "" };
        format!(
            " {} — site {} · {}-{} of {}{}",
            app.view.title(),
            app.site().site,
            start + 1,
            end,
            total,
            follow
        )
    };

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

/// The MCU liveness pane: one row per configured WIB/TIB link. The probe
/// (open the port, send the probe command, wait for `_done`) lives in the
/// `mcu` module and is the only definition of ONLINE, so this pane can never
/// disagree with the journal about what ONLINE means.
///
/// Column ladder: EVIDENCE folds below 90 columns, LAST ONLINE below 72 —
/// LABEL/PORT/STATE are the load-bearing columns.
fn draw_mcu(app: &App, f: &mut Frame, area: Rect) {
    let w = area.width;
    let show_age = w >= state::MCU_AGE_FOLD_WIDTH;
    let show_evidence = w >= state::MCU_EVIDENCE_FOLD_WIDTH;

    let online = app.mcu_rows.iter().filter(|r| r.state == "ONLINE").count();
    let title = format!(
        " MCU LINKS — {} online of {} — {} ",
        online,
        app.mcu_rows.len(),
        app.mcu_cfg_path.display()
    );

    let mut constraints = vec![
        Constraint::Length(16),
        Constraint::Length(14),
        Constraint::Length(12),
    ];
    let mut header_cells = vec![Cell::from("LABEL"), Cell::from("PORT"), Cell::from("STATE")];
    if show_age {
        constraints.push(Constraint::Length(14));
        header_cells.push(Cell::from("LAST ONLINE"));
    }
    if show_evidence {
        constraints.push(Constraint::Min(20));
        header_cells.push(Cell::from("EVIDENCE"));
    }
    let header = Row::new(header_cells).style(Style::default().add_modifier(Modifier::REVERSED));

    let rows: Vec<Row> = app
        .mcu_rows
        .iter()
        .map(|m| {
            let style = match m.state.as_str() {
                "ONLINE" => Style::default().fg(Color::Green).bold(),
                "OFFLINE" => Style::default().fg(Color::Red),
                "LINK ERROR" => Style::default().fg(Color::Yellow).bold(),
                _ => Style::default().fg(Color::DarkGray),
            };
            let age = match m.age_ms {
                Some(ms) if ms < 60_000 => format!("{ms} ms ago"),
                Some(ms) => format!("{} s ago", ms / 1000),
                None => String::from("never"),
            };
            let mut cells = vec![
                Cell::from(m.label.clone()),
                Cell::from(m.port.clone()),
                Cell::from(Span::styled(m.state.clone(), style)),
            ];
            if show_age {
                cells.push(Cell::from(age));
            }
            if show_evidence {
                cells.push(Cell::from(ellipsize(&m.detail, 46)));
            }
            Row::new(cells)
        })
        .collect();

    let table = Table::new(rows, constraints)
        .header(header)
        .block(Block::default().title(title).borders(Borders::ALL));

    if app.mcu_rows.is_empty() {
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    format!(" {} ", app.mcu_note),
                    Style::default().fg(Color::DarkGray),
                )),
                Line::raw("(no MCU configured — edit mcu_devices.toml)"),
            ])
            .block(Block::default().borders(Borders::ALL)),
            area,
        );
    } else {
        // The note sits under the table so the evidence column keeps its width.
        let split = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(area);
        f.render_widget(table, split[0]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {} ", app.mcu_note),
                Style::default().fg(Color::DarkGray),
            ))),
            split[1],
        );
    }
}

fn draw_recipe(app: &App, f: &mut Frame, area: Rect) {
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

/// The two-line footer (Rev5 §4): yield with denominators and the oldest
/// alert on top, the status message and key hints below.
fn draw_footer(app: &App, f: &mut Frame, area: Rect) {
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);
    f.render_widget(Paragraph::new(yield_line(app, area.width)), rows[0]);
    draw_status(app, f, rows[1]);
}

/// Footer line 1: yield with denominators + the oldest alert. Retest/final
/// need FT1/RT1/RT2 lineage and uploads need an outbox — neither exists in
/// SIM, so they read as absent, never as a misleading zero.
fn yield_line(app: &App, width: u16) -> Line<'static> {
    let (pass, ran) = app.yield_stats();
    let mut spans = vec![Span::styled(
        format!(" tested {ran}"),
        Style::default().fg(Color::Cyan),
    )];
    if ran > 0 {
        let pct = pass as f64 / ran as f64 * 100.0;
        spans.push(Span::raw(format!(
            "  ·  first-pass {pass}/{ran} ({pct:.1}%)"
        )));
    } else {
        spans.push(Span::raw("  ·  first-pass —"));
    }
    spans.push(Span::styled(
        "  ·  retest —  ·  final —  ·  uploads —",
        Style::default().fg(Color::DarkGray),
    ));
    match oldest_alert(app) {
        Some(alert) => {
            // The row is one line tall: a long alert is truncated with an
            // ellipsis instead of wrapping, which would clip the rest of the
            // line away. The alert keeps its place — it is the oldest fault
            // an operator must not miss — but never at the cost of the row.
            let prefix = "  ·  alert: ".chars().count() as u16;
            let used = spans.iter().map(|s| s.width()).sum::<usize>() as u16;
            let room = width.saturating_sub(used + prefix).max(4) as usize;
            spans.push(Span::styled(
                format!("  ·  alert: {}", ellipsize(&alert, room)),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
        }
        None => spans.push(Span::styled(
            "  ·  no alerts",
            Style::default().fg(Color::DarkGray),
        )),
    }
    Line::from(spans)
}

/// The oldest recorded fault/hold — the alert an operator must not miss
/// (Rev5 footer). Age is relative to the latest recorded event: the console
/// keeps no clock of its own, and the journal's monotonic time is the
/// reference everything else is measured against.
fn oldest_alert(app: &App) -> Option<String> {
    let now = app
        .sites
        .iter()
        .filter_map(|s| s.last_ts_mono)
        .max()
        .unwrap_or(0);
    let mut oldest: Option<(&state::SiteState, u64)> = None;
    for s in &app.sites {
        let held = s.phase == Phase::Fault || s.state_text.to_lowercase().contains("hold");
        if held {
            let ts = s.first_ts_mono.unwrap_or(0);
            if oldest.map(|(_, t)| ts < t).unwrap_or(true) {
                oldest = Some((s, ts));
            }
        }
    }
    oldest.map(|(s, ts)| {
        let reason = s.reason.as_deref().unwrap_or("no reason recorded");
        format!(
            "site {} {} — {} ({}s ago)",
            s.site,
            s.state_text,
            reason,
            now.saturating_sub(ts) / 1000
        )
    })
}

/// Status message + key hints, or the filter prompt while `/` is typing.
///
/// The row is one line tall, so nothing on it may wrap: a wrapped half is
/// clipped, and that is how a long notification used to take the guidelines
/// with it. Instead the message and the filter each yield room — truncated
/// with an ellipsis — to the furniture beside them: the most frequent hint
/// (and behind it, as width allows, the rest, least-frequent-first dropped),
/// or the fixed apply/clear prompt while filtering.
fn draw_status(app: &App, f: &mut Frame, area: Rect) {
    let mut spans = Vec::new();
    let mut used = 0u16;
    if app.visual {
        let tag = Span::styled(
            " -- VISUAL -- ",
            Style::default().fg(Color::Black).bg(Color::Yellow).bold(),
        );
        used += tag.width() as u16;
        spans.push(tag);
    }

    if app.filtering {
        // While typing a filter the prompt replaces the hints: navigation
        // hints are not what someone mid-filter needs. The apply/clear prompt
        // is fixed furniture on this row, so the filter text yields room to
        // it instead of wrapping the prompt away.
        let fixed = " /".chars().count() as u16
            + 1 // the block cursor
            + 1 // trailing space before the prompt
            + "  Enter:apply  Esc:clear".chars().count() as u16;
        let room = area.width.saturating_sub(used + fixed).max(4) as usize;
        spans.push(Span::styled(
            format!(" /{}\u{2588} ", ellipsize(&app.filter, room)),
            Style::default().fg(Color::Black).bg(Color::Yellow).bold(),
        ));
        spans.push(Span::styled(
            "  Enter:apply  Esc:clear",
            Style::default().fg(Color::DarkGray),
        ));
    } else {
        // The status keeps the guidelines visible: it is truncated with an
        // ellipsis, and the most frequent hint always keeps its room, so a
        // long message can never cover the keys.
        let reserve = hint_strings(app)
            .first()
            .map(|h| h.chars().count() as u16 + 2)
            .unwrap_or(0);
        let room = area
            .width
            .saturating_sub(used + reserve + 2 + 2)
            .max(4) as usize;
        let status = Span::styled(
            format!(" {} ", ellipsize(&app.status, room)),
            Style::default().fg(Color::Black).bg(Color::Gray),
        );
        used += status.width() as u16;
        spans.push(status);

        let mut hints = String::new();
        for h in hint_strings(app) {
            let candidate = if hints.is_empty() {
                h
            } else {
                format!("{hints}  {h}")
            };
            // Hints are ASCII, so char count is the display width.
            if used + 2 + candidate.chars().count() as u16 > area.width {
                break;
            }
            hints = candidate;
        }
        if !hints.is_empty() {
            spans.push(Span::raw(format!("  {hints}")));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Hint strings, most frequent action first (they are appended left to
/// right; the right end is what a narrow terminal drops).
fn hint_strings(app: &App) -> Vec<String> {
    if app.visual {
        return vec![
            String::from("j/k:extend"),
            String::from("y:yank"),
            String::from("v/Esc:normal"),
        ];
    }
    if app.running() {
        return vec![
            String::from("h/l:pane"),
            String::from("j/k:site"),
            String::from("A:abort"),
            String::from("?:help"),
            String::from("q:quit"),
        ];
    }
    vec![
        String::from("r:run"),
        String::from("s:scenario"),
        String::from("x:reset"),
        String::from("/:filter"),
        String::from("1-6:pane"),
        String::from("M:mode"),
        String::from("L:sign-in"),
        String::from("h/l:pane"),
        String::from("j/k:move"),
        String::from("d/u:page"),
        String::from("f:follow"),
        String::from("v:visual"),
        String::from("?:help"),
        String::from("q:quit"),
    ]
}

fn draw_help(f: &mut Frame) {
    // Compact: fits a 24-row terminal with a row to spare — a help modal
    // that does not fit is help nobody reads. Below the floor the whole frame
    // is the too-small notice, so this only ever renders at ≥ MIN_HEIGHT.
    let area = centered(66, 23, f.area());
    let body = vec![
        Line::from(Span::styled(
            " BPIC station console — keys ",
            Style::default().bold(),
        )),
        Line::from(""),
        Line::from(" r        run the recipe on all sites (sim, streamed live)"),
        Line::from(" s        cycle scenario        x   reset the board"),
        Line::from(" A        abort in-flight run (its journal is still written)"),
        Line::from(" /        filter sites (display only)     Esc  clear filter"),
        Line::from(" 1-6      jump to pane   M mode picker · m MCU links"),
        Line::from(" h / l    pane left/right       j/k down / select site"),
        Line::from(" d / u    half-page             gg/G top/bottom · f follow"),
        Line::from(" Enter    site detail (when the pane is folded, < 100 cols)"),
        Line::from(" F2       station health        F3  engineering trace — engineer (L)"),
        Line::from(" v        visual mode: j/k extend · y yank to clipboard"),
        Line::from(" ?  this help    L  sign in/out   q / Ctrl+C  quit"),
        Line::from(" Esc      close help/overlay, leave visual — never quits"),
        Line::from(" mouse    click tabs/rows · wheel scrolls (Shift = text select)"),
        Line::from(""),
        Line::from("(a run in flight needs a second quit press — its journal is"),
        Line::from(" written when the run finishes)"),
        Line::from(""),
        Line::from(Span::styled(
            " Only SIM is served by this build — M lists what ONLINE/OFFLINE/",
            Style::default(),
        )),
        Line::from(Span::styled(
            " CALIBRATION would need; events shown == journal.",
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

/// Below the floor: say so honestly, name the dimensions, keep the quit keys
/// working (the event loop keeps running behind this frame).
fn draw_too_small(f: &mut Frame, area: Rect) {
    let body = vec![
        Line::from(Span::styled("terminal too small", Style::default().bold())),
        Line::from(format!(
            "bpic needs at least {}x{} (now {}x{})",
            state::MIN_WIDTH,
            state::MIN_HEIGHT,
            area.width,
            area.height
        )),
        Line::from("resize the window — q or Ctrl+C still quits"),
    ];
    let rect = centered(52, 6, area);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(body).block(
            Block::default()
                .title(" bpic ")
                .borders(Borders::ALL),
        ),
        rect,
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
#[cfg(test)]
mod tests {
    use super::*;
    use super::state::Session;
    use crate::users::Role;
    use ratatui::{backend::TestBackend, Terminal};

    /// Render one frame of the given app at `w`x`h` and return the buffer as
    /// trimmed rows of text. A panic inside `frame` surfaces as a test failure.
    fn render(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| frame(app, f)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .map(|r| r.trim_end().to_string())
            .collect()
    }

    /// Below the floor the console says so honestly instead of drawing a broken
    /// frame (skill: responsive design), and it names the dimensions.
    #[test]
    fn below_the_floor_it_says_so() {
        let mut app = App::new("R1", 4, "run-snap");
        let text = render(&mut app, 40, 10).join("\n");
        assert!(
            text.contains("terminal too small"),
            "expected the too-small notice, got:\n{text}"
        );
        assert!(
            text.contains(&format!("{}x{}", state::MIN_WIDTH, state::MIN_HEIGHT)),
            "the notice must name the minimum, got:\n{text}"
        );
    }

    /// At and above the floor every pane renders, and the load-bearing columns
    /// (SITE/STATE — priority 0) are always present. Rev5 §4 / plan G5: the
    /// mandatory columns never fold away, whatever the width.
    #[test]
    fn renders_at_every_size_with_mandatory_columns() {
        for &(w, h) in &[(60, 12), (80, 24), (120, 30), (160, 40)] {
            let mut app = App::new("R1", 4, "run-snap");
            let text = render(&mut app, w, h).join("\n");
            assert!(
                text.contains("SITE"),
                "{w}x{h} lost the SITE column:\n{text}"
            );
            assert!(
                text.contains("STATE"),
                "{w}x{h} lost the STATE column:\n{text}"
            );
            assert!(
                !text.contains("terminal too small"),
                "{w}x{h} is above the floor but reported too small"
            );
        }
    }

    /// Rendering is a pure function of (app, size): the same inputs produce the
    /// same frame. Pins that the column fold is deterministic — no hidden
    /// ordering, no wall clock, no randomness (plan G5).
    #[test]
    fn rendering_is_deterministic() {
        for &(w, h) in &[(80, 24), (120, 30), (160, 40)] {
            let mut a = App::new("R1", 4, "run-snap");
            let mut b = App::new("R1", 4, "run-snap");
            assert_eq!(
                render(&mut a, w, h),
                render(&mut b, w, h),
                "{w}x{h} frame drifted between two identical apps"
            );
        }
    }

    /// The greedy column ladder (plan G5): mandatory columns always land, the
    /// shown set is always a declaration-order prefix (the first column that
    /// does not fit ends the ladder — nothing is skipped over), and it grows
    /// monotonically with width. Pinning this stops an accidental reorder from
    /// silently changing which columns fold first.
    #[test]
    fn column_fold_is_a_deterministic_prefix() {
        // Zero width: only the mandatory (priority 0) columns survive.
        let mandatory: Vec<usize> = SITE_COLS
            .iter()
            .enumerate()
            .filter(|&(_, &(_, _, pri))| pri == 0)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(fit_columns(0), mandatory, "mandatory columns must always land");

        // A very wide table shows every column, in declaration order.
        let all: Vec<usize> = (0..SITE_COLS.len()).collect();
        assert_eq!(fit_columns(10_000), all, "a wide table must show every column");

        // Monotonic + prefix: widening never removes a column, and the shown
        // set is always a prefix of the declaration order.
        let mut prev = 0usize;
        for width in 0..200u16 {
            let shown = fit_columns(width);
            assert!(shown.len() >= prev, "width {width}: widening removed a column");
            assert_eq!(
                shown,
                (0..shown.len()).collect::<Vec<_>>(),
                "width {width}: shown columns are not a declaration-order prefix"
            );
            prev = shown.len();
        }

        // The lowest-priority column (NOTE) is the first to fold: present when
        // wide enough, absent when narrow.
        let last = SITE_COLS.len() - 1;
        assert!(fit_columns(200).contains(&last), "NOTE should show when wide");
        assert!(!fit_columns(20).contains(&last), "NOTE should fold when narrow");
    }

    /// The notification must never take the guidelines with it: the footer row
    /// is one line tall, so a long status is truncated with an ellipsis and
    /// the most frequent hint keeps its room. (A wrapped status used to clip
    /// the whole hint line away — the report this test pins.)
    #[test]
    fn a_long_status_never_hides_the_key_hints() {
        let mut app = App::new("R1", 4, "run-snap");
        app.status = String::from(
            "run complete — journal: /tmp/bpic-journals/site-0/run-R-LOCAL/bpic-journal.jsonl",
        );
        let rows = render(&mut app, 60, 12);
        let footer = rows[rows.len() - 1].as_str();
        assert!(
            footer.contains('…'),
            "a status wider than the row must be truncated, got: {footer}"
        );
        assert!(
            footer.contains("r:run"),
            "the first hint must survive a long status, got: {footer}"
        );
    }

    /// The apply/clear prompt is fixed furniture on the same one-line row: a
    /// long filter yields room to it instead of wrapping the prompt away.
    #[test]
    fn a_long_filter_keeps_the_apply_prompt() {
        let mut app = App::new("R1", 4, "run-snap");
        app.filtering = true;
        app.filter = "SN".repeat(120);
        let rows = render(&mut app, 60, 12);
        let footer = rows[rows.len() - 1].as_str();
        assert!(
            footer.contains("Enter:apply"),
            "the apply prompt must survive a long filter, got: {footer}"
        );
        assert!(
            footer.contains('…'),
            "the filter text must be truncated, got: {footer}"
        );
    }

    #[test]
    fn ellipsize_marks_the_cut_and_keeps_short_text() {
        assert_eq!(ellipsize("abc", 5), "abc");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
        assert_eq!(ellipsize("", 3), "");
        assert_eq!(ellipsize("abc", 0), "…");
    }

    /// The header always shows the active mode — "what mode am I in?" never
    /// needs a manual, and the badge follows the mode rather than lying.
    #[test]
    fn the_header_shows_the_station_mode() {
        let mut app = App::new("R1", 4, "run-mode");
        let text = render(&mut app, 100, 30).join("\n");
        assert!(text.contains(" SIM "), "the default mode must be visible");
        app.mode = StationMode::Online;
        let text = render(&mut app, 100, 30).join("\n");
        assert!(text.contains(" ONLINE "));
        assert!(
            !text.contains(" SIM "),
            "the badge must not keep showing a stale mode"
        );
    }

    /// The picker lists every mode with its availability: served or refused
    /// with a reason — a refusal is a message, never a dead end.
    #[test]
    fn the_mode_picker_lists_every_mode_with_availability() {
        let mut app = App::new("R1", 4, "run-picker");
        app.mode_open = true;
        app.mode_selected = 2;
        let text = render(&mut app, 100, 30).join("\n");
        for badge in ["SIM", "ONLINE", "OFFLINE", "CALIBRATION"] {
            assert!(text.contains(badge), "picker missing {badge}");
        }
        assert!(text.contains("served"), "SIM must show as served");
        assert!(text.contains("refused"), "the others must show as refused");
        assert!(text.contains("(current)"), "the active mode must be labelled");
        assert!(text.contains('>'), "the highlighted candidate must be marked");
    }
    /// The header shows who is signed in — "—" when nobody is (absent data
    /// renders as absent data), and the role tag is text, never colour alone.
    #[test]
    fn the_header_shows_signed_in_identity() {
        let mut app = App::new("R1", 4, "run-user");
        let text = render(&mut app, 100, 30).join("\n");
        assert!(text.contains("user:\u{2014}"), "unsigned header: {text}");
        app.session = Some(Session {
            name: "eng1".into(),
            role: Role::Engineer,
        });
        let text = render(&mut app, 100, 30).join("\n");
        assert!(text.contains("user:eng1(ENG)"), "signed header: {text}");
    }

    /// The overlay masks the password: the name is visible, the password is
    /// stars, and the hint says where accounts come from.
    #[test]
    fn the_login_overlay_masks_the_password() {
        let mut app = App::new("R1", 4, "run-login");
        app.login_open = true;
        app.login_name = "eng1".into();
        app.login_pw = "hunter2".into();
        let text = render(&mut app, 100, 30).join("\n");
        assert!(text.contains("eng1"));
        assert!(!text.contains("hunter2"), "the password must never render");
        assert!(text.contains("******"), "one star per character");
        assert!(text.contains("bpic users add"), "the overlay names the account source");
    }
}
