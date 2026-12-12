//! Drawing: one function per pane, all of them pure over [`App`].
//!
//! Colour is never the only signal — every state also carries its word
//! (`RUNNING`, `DONE`, `FAULT`, ...) and, where a narrow-class symbol exists,
//! that symbol beside it (`◉ ONLINE`, `✗ FAULT`). No colour literal lives in
//! this file: every style comes from [`super::theme::Theme`], the semantic
//! token layer (skill: visual-patterns → semantic tokens), so `NO_COLOR`
//! degrades the whole console to words, weight and symbols at once.
//!
//! Layout rules (skill: responsive design): panes fold away below their
//! minimum instead of shrinking; the dashboard keeps its load-bearing columns
//! (SITE/PHASE/STATE/STEP) and drops the rest as width runs out; below the
//! floor the console says it is too small instead of drawing a broken frame.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, Wrap, Borders},
    Frame,
};

use super::settings;
use super::state::{self, App, Phase, View};
use super::theme::{icon, Theme};
use crate::{ModeAvailability, StationMode};

pub fn frame(app: &mut App, f: &mut Frame) {
    // Hit regions belong to this frame only: clear first, so a click can never
    // land on a rect a previous layout drew.
    app.hit.tabs.clear();
    app.hit.site_rows.clear();

    let size = f.area();
    if size.width < state::MIN_WIDTH || size.height < state::MIN_HEIGHT {
        draw_too_small(&app.theme, f, size);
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
        draw_help(&app.theme, f);
    } else if app.mode_open {
        draw_mode_picker(app, f, size);
    } else if app.health_open {
        draw_health_overlay(app, f, size);
    } else if app.trace_open {
        draw_trace_overlay(app, f, size);
    } else if app.settings.is_some() {
        draw_settings_overlay(app, f, size);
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
    let t = &app.theme;
    let mut spans: Vec<Span> = Vec::new();
    let mut x = area.x;
    for (i, v) in View::ALL.iter().enumerate() {
        let active = *v == app.view;
        // The active tab's marker sits exactly where an inactive tab carries
        // its leading space, so switching panes never shifts the strip — and
        // marker + bold survive `NO_COLOR`, which a background block does not
        // (skill: a focus cue must survive monochrome).
        let label = if active {
            format!("{}{}:{} ", icon::ACTIVE, i + 1, TAB_LABELS[i])
        } else {
            format!(" {}:{} ", i + 1, TAB_LABELS[i])
        };
        let style = if active { t.accent() } else { t.muted() };
        let span = Span::styled(label, style);
        let w = span.width() as u16;
        app.hit.tabs.push((x, x + w, *v));
        x += w;
        spans.push(span);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The narrow-class symbol that accompanies each phase — beside its word,
/// never instead of it (skill: pair colour with a symbol; width-safe set).
fn phase_icon(p: Phase) -> &'static str {
    match p {
        Phase::Idle => icon::IDLE,
        Phase::Running => icon::ACTIVE,
        Phase::Done => icon::OK,
        Phase::Fault => icon::FAULT,
        Phase::Aborted => icon::ABORTED,
    }
}

fn phase_style(p: Phase, t: &Theme) -> Style {
    match p {
        Phase::Idle => t.idle(),
        // Running is the one "act in progress" state: warning colour, bold.
        Phase::Running => t.warn(),
        Phase::Done => t.ok(),
        Phase::Fault => t.err(),
        // Aborted is an operator action, not a danger and not a success: it
        // gets its own colour so it never reads as either.
        Phase::Aborted => t.special(),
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
    let t = &app.theme;
    let faulted = app.sites.iter().any(|s| s.phase == Phase::Fault);
    let (safety, safety_style) = if faulted {
        (format!("{} FAULT", icon::FAULT), t.err())
    } else {
        (format!("{} OK", icon::OK), t.ok())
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
        // The identity is bold accent text, not a background block: one heavy
        // block on the screen is enough (the mode badge below), and blocks die
        // under `NO_COLOR` while weight and words do not.
        Span::styled("BPIC", t.accent()),
        // The mode badge is the station's active mode — always visible, so
        // "what mode am I in?" never needs a manual (and `M` answers "how do
        // I change it?"). Text first: colour is never the only signal.
        Span::styled(
            format!(" {} ", app.mode.badge()),
            t.block(),
        ),
        Span::styled("  safety:", t.muted()),
        Span::styled(safety, safety_style),
        Span::styled("  handler:SIM  mes:—", t.muted()),
        Span::styled(mcu_part, t.muted()),
        Span::styled(user_part, t.muted()),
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
        t.muted(),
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
fn site_cell<'a>(s: &'a state::SiteState, ci: usize, t: &'a Theme) -> Cell<'a> {
    match ci {
        0 => Cell::from(format!("{}", s.site)),
        1 => Cell::from(Span::styled(
            format!("{} {}", phase_icon(s.phase), s.state_text),
            phase_style(s.phase, t),
        )),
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
        9 => Cell::from(Span::styled(s.phase.label(), phase_style(s.phase, t))),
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
    let t = &app.theme;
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
    let header = Row::new(header_cells).style(t.selection());

    let rows: Vec<Row> = visible
        .iter()
        .map(|&si| {
            let s = &app.sites[si];
            Row::new(shown.iter().map(|&ci| site_cell(s, ci, t)).collect::<Vec<_>>())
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
        .row_highlight_style(t.selection())
        .block(t.pane_block().title(title).borders(Borders::ALL));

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
                t.pane_block()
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
    let t = &app.theme;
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
            t.accent(),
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
            t.err(),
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
            app.theme
                .modal_block()
                .title(" site detail — Enter/Esc close "),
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
    let t = &app.theme;
    let faulted = app.sites.iter().any(|s| s.phase == Phase::Fault);
    let online = app.mcu_rows.iter().filter(|r| r.state == "ONLINE").count();
    let journal = app
        .journal_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "— (no run yet)".into());
    vec![
        Line::from(Span::styled(" station health ", t.accent())),
        Line::from(""),
        Line::from(" mode     : SIM — production modes are unwired (plan §4)"),
        Line::from(vec![
            Span::raw(" safety   : "),
            Span::styled(
                if faulted {
                    format!("{} FAULT", icon::FAULT)
                } else {
                    format!("{} OK", icon::OK)
                },
                if faulted { t.err() } else { t.ok() },
            ),
            Span::styled(
                if faulted {
                    " — a site faulted; safedown engaged"
                } else {
                    " — no site faulted"
                },
                t.muted(),
            ),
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
        // The declared TIB count, as declared: the console states what the
        // integrator wrote in the config and never implies it probed them.
        Line::from(format!(
            " tib      : {}",
            if app.tib_count > 0 {
                format!(
                    "{} declared behind the WIB — per-TIB state not probed",
                    app.tib_count
                )
            } else {
                String::from("— not declared (F4 settings)")
            }
        )),
        Line::from(format!(" profile  : {}", app.profile)),
        Line::from(format!(" run      : {}", app.run_id)),
        Line::from(Span::styled(
            " every value above is derived from recorded facts; nothing here",
            t.muted(),
        )),
        Line::from(Span::styled(
            " is asserted, and nothing here actuates hardware.",
            t.muted(),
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
            app.theme
                .modal_block()
                .title(" station health — F2/Esc close "),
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
        Paragraph::new(window).block(
            app.theme
                .modal_block()
                .title(title),
        ),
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
    let t = &app.theme;
    let focus = |on: bool| {
        if on {
            t.accent()
        } else {
            Style::default()
        }
    };
    let mut body = vec![
        Line::from(Span::styled("sign in — engineer views", t.accent())),
        Line::from(""),
        Line::from(vec![
            Span::styled(" name      ", t.muted()),
            Span::styled(app.login_name.clone(), focus(!app.login_pw_focus)),
        ]),
        Line::from(vec![
            Span::styled(" password  ", t.muted()),
            Span::styled(
                "*".repeat(app.login_pw.chars().count()),
                focus(app.login_pw_focus),
            ),
        ]),
        Line::from(""),
    ];
    if let Some(e) = &app.login_error {
        body.push(Line::from(Span::styled(format!(" {e}"), t.err())));
    }
    body.push(Line::from(Span::styled(
        " accounts: bpic users add — Tab field · Enter sign in · Esc cancel",
        t.muted(),
    )));
    let rect = centered(64, body.len() as u16 + 2, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(body).block(t.modal_block().title(" sign in ")),
        rect,
    );
}

fn draw_mode_picker(app: &App, f: &mut Frame, area: Rect) {
    let t = &app.theme;
    let mut body = vec![
        Line::from(Span::styled(
            format!("station mode — current: {}", app.mode.badge()),
            t.accent(),
        )),
        Line::from(""),
    ];
    for (i, m) in StationMode::ALL.iter().enumerate() {
        let selected = i == app.mode_selected;
        // The candidate marker is the same narrow-class symbol the tab strip
        // uses — one symbol vocabulary for "this is the active thing".
        let (marker, marker_style) = if selected {
            (icon::ACTIVE, t.accent())
        } else {
            (" ", t.muted())
        };
        let name_style = if selected { t.accent() } else { Style::default() };
        let (avail, avail_style, reason) = match m.availability() {
            ModeAvailability::Served => ("served", t.ok(), String::new()),
            ModeAvailability::Refused(r) => (
                "refused",
                t.warn(),
                format!(" — {r}"),
            ),
        };
        let current = if *m == app.mode { "  (current)" } else { "" };
        body.push(Line::from(vec![
            Span::styled(format!(" {marker} "), marker_style),
            Span::styled(format!("{:<12}", m.badge()), name_style),
            Span::styled(format!("{avail}{current}"), avail_style),
            Span::styled(reason, t.muted()),
        ]));
    }
    body.push(Line::from(""));
    body.push(Line::from(Span::styled(
        " j/k select · Enter apply · M/Esc close",
        t.muted(),
    )));
    let rect = centered(78, body.len() as u16 + 2, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(body).block(t.modal_block().title(" mode ")),
        rect,
    );
}

/// The station settings overlay (`F4`, engineer only): the draft of
/// `mcu_devices.toml` as a flat field list — device settings first, then one
/// block of six fields per link. Enter edits the cursor's field in place,
/// `s` writes the file once the whole draft validates, so the poller never
/// sees a half-typed config and a refused save changes nothing.
fn draw_settings_overlay(app: &App, f: &mut Frame, area: Rect) {
    let t = &app.theme;
    let Some(s) = app.settings.as_ref() else {
        return;
    };
    let fs = settings::fields(s.draft.mcu.len());

    // Display rows: a section header before each section's first field, then
    // one row per field. The cursor only ever lands on field rows.
    #[derive(Clone)]
    enum SRow {
        Head(String),
        Field(usize),
    }
    let mut rows: Vec<SRow> = Vec::new();
    let mut last: Option<String> = None;
    for (idx, fld) in fs.iter().enumerate() {
        let section = fld.section(&s.draft);
        if last.as_deref() != Some(section.as_str()) {
            rows.push(SRow::Head(section.clone()));
        }
        last = Some(section);
        rows.push(SRow::Field(idx));
    }

    // Borders (2) + three footer lines (refusal, field hint, keys). When the
    // list is taller than the box the window follows the cursor, and a
    // section header is restated at its top so no visible row is ever
    // orphaned from its link.
    let max_h = area.height.saturating_sub(2).max(6);
    let vis = max_h.saturating_sub(5) as usize;
    let sel_row = rows
        .iter()
        .position(|r| matches!(r, SRow::Field(i) if *i == s.sel))
        .unwrap_or(0);
    let start = if sel_row >= vis { sel_row + 1 - vis } else { 0 };
    let end = (start + vis).min(rows.len());
    let mut window: Vec<SRow> = rows[start..end].to_vec();
    if start > 0 {
        if let Some(SRow::Field(i)) = rows.get(start) {
            window.insert(0, SRow::Head(fs[*i].section(&s.draft)));
            window.pop();
        }
    }
    let h = (window.len() + 5) as u16;

    let mut body: Vec<Line<'static>> = Vec::new();
    for r in &window {
        match r {
            SRow::Head(text) => body.push(Line::from(Span::styled(text.clone(), t.muted()))),
            SRow::Field(idx) => {
                let fld = fs[*idx];
                let selected = *idx == s.sel;
                let editing = selected && s.editing;
                // Absent data renders as absent data: an empty field shows
                // the dash, never a blank that could pass for "set to nothing".
                let value = if editing {
                    format!("{}{}", s.buf, icon::CURSOR)
                } else {
                    let v = fld.get(&s.draft);
                    if v.is_empty() {
                        String::from("—")
                    } else {
                        ellipsize(&v, 34)
                    }
                };
                body.push(Line::from(vec![
                    Span::styled(
                        if selected { icon::ACTIVE } else { " " },
                        if selected { t.accent() } else { t.muted() },
                    ),
                    Span::styled(format!("{:<18}", fld.label()), t.muted()),
                    Span::styled(value, if editing { t.accent() } else { Style::default() }),
                ]));
            }
        }
    }
    // The three footer lines are fixed so the box does not jump while
    // editing: the refusal (or a blank), the cursor field's hint, the keys.
    match &s.err {
        Some(e) => body.push(Line::from(Span::styled(
            format!(" {} {e}", icon::FAULT),
            t.err(),
        ))),
        None => body.push(Line::from("")),
    }
    let hint = fs.get(s.sel).map(|f| f.hint()).unwrap_or("");
    body.push(Line::from(Span::styled(format!(" {hint}"), t.muted())));
    let keys = if s.editing {
        "type · Enter commit · Esc cancel edit"
    } else {
        "j/k move · Enter edit · a add link · x remove · s save · Esc close"
    };
    body.push(Line::from(Span::styled(format!(" {keys}"), t.muted())));

    let w = 72.min(area.width.saturating_sub(4));
    let rect = centered(w, h, area);
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(body).block(
            t.modal_block().title(format!(
                " station settings — engineer{} ",
                if s.dirty { "  · unsaved" } else { "" }
            )),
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
    let t = &app.theme;
    let sel = visual_range(app);
    let items: Vec<ListItem> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let mut style = if l.contains("FAULT") || l.contains("!!") || l.contains("fail") {
                t.err()
            } else if l.contains("pass") || l.contains("done") {
                t.ok()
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
            .block(t.pane_block().title(title).borders(Borders::ALL))
            // Reverse video — the canonical current-row signal, the same one
            // the dashboard table and visual mode use (skill: typography).
            .highlight_style(t.selection()),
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
    let t = &app.theme;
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
    let header = Row::new(header_cells).style(t.selection());

    let rows: Vec<Row> = app
        .mcu_rows
        .iter()
        .map(|m| {
            // Symbol beside the word, never instead of it — and the word stays
            // the signal under `NO_COLOR`.
            let (style, glyph) = match m.state.as_str() {
                "ONLINE" => (
                    Style::default().fg(t.ok).add_modifier(Modifier::BOLD),
                    icon::ONLINE,
                ),
                "OFFLINE" => (Style::default().fg(t.err), icon::OFFLINE),
                "LINK ERROR" => (t.warn(), icon::WARN),
                _ => (t.idle(), icon::UNKNOWN),
            };
            let age = match m.age_ms {
                Some(ms) if ms < 60_000 => format!("{ms} ms ago"),
                Some(ms) => format!("{} s ago", ms / 1000),
                None => String::from("never"),
            };
            let mut cells = vec![
                Cell::from(m.label.clone()),
                Cell::from(m.port.clone()),
                Cell::from(Span::styled(format!("{glyph} {}", m.state), style)),
            ];
            if show_age {
                cells.push(Cell::from(Span::styled(age, t.muted())));
            }
            if show_evidence {
                cells.push(Cell::from(ellipsize(&m.detail, 46)));
            }
            Row::new(cells)
        })
        .collect();

    let table = Table::new(rows, constraints)
        .header(header)
        .block(t.pane_block().title(title).borders(Borders::ALL));

    if app.mcu_rows.is_empty() {
        f.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    format!(" {} ", app.mcu_note),
                    t.info(),
                )),
                Line::raw("(no MCU configured — edit mcu_devices.toml)"),
            ])
            .block(t.pane_block().borders(Borders::ALL)),
            area,
        );
    } else {
        // The note sits under the table so the evidence column keeps its width.
        let split = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(area);
        f.render_widget(table, split[0]);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {} ", app.mcu_note),
                t.info(),
            ))),
            split[1],
        );
    }
}

fn draw_recipe(app: &App, f: &mut Frame, area: Rect) {
    let t = &app.theme;
    let mut lines: Vec<Line> = Vec::new();
    match &app.recipe {
        Some(recipe) => {
            lines.push(Line::from(Span::styled(
                format!(" recipe: {} ({} steps)", recipe.id, recipe.steps.len()),
                t.accent(),
            )));
            for (i, step) in recipe.steps.iter().enumerate() {
                lines.push(Line::from(format!("  {i}. {}", step.name())));
            }
        }
        None => lines.push(Line::raw("(no recipe loaded — pass --recipe)")),
    }
    lines.push(Line::from(""));
    if app.lint_warnings.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("{} lint: no warnings", icon::OK),
            t.ok(),
        )));
    } else {
        for w in &app.lint_warnings {
            lines.push(Line::from(Span::styled(
                format!("{} lint: {w}", icon::WARN),
                t.warn(),
            )));
        }
    }
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            t.pane_block()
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
    let t = &app.theme;
    let (pass, ran) = app.yield_stats();
    // The footer is furniture: labels recede, and the one number an operator
    // scans (first-pass yield) carries weight instead of colour.
    let mut spans = vec![Span::styled(format!(" tested {ran}"), t.muted())];
    if ran > 0 {
        let pct = pass as f64 / ran as f64 * 100.0;
        spans.push(Span::styled(
            format!("  ·  first-pass {pass}/{ran} ({pct:.1}%)"),
            Style::default().add_modifier(Modifier::BOLD),
        ));
    } else {
        spans.push(Span::raw("  ·  first-pass —"));
    }
    spans.push(Span::styled(
        "  ·  retest —  ·  final —  ·  uploads —",
        t.muted(),
    ));
    match oldest_alert(app) {
        Some(alert) => {
            // The row is one line tall: a long alert is truncated with an
            // ellipsis instead of wrapping, which would clip the rest of the
            // line away. The alert keeps its place — it is the oldest fault
            // an operator must not miss — but never at the cost of the row.
            let prefix = format!("  ·  {} alert: ", icon::WARN).chars().count() as u16;
            let used = spans.iter().map(|s| s.width()).sum::<usize>() as u16;
            let room = width.saturating_sub(used + prefix).max(4) as usize;
            spans.push(Span::styled(
                format!("  ·  {} alert: {}", icon::WARN, ellipsize(&alert, room)),
                t.err(),
            ));
        }
        None => spans.push(Span::styled("  ·  no alerts", t.muted())),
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
    let t = &app.theme;
    let mut spans = Vec::new();
    let mut used = 0u16;
    if app.visual {
        let tag = Span::styled(" -- VISUAL -- ", t.block());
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
            format!(" /{}{} ", ellipsize(&app.filter, room), icon::CURSOR),
            t.block(),
        ));
        spans.push(Span::styled(
            "  Enter:apply  Esc:clear",
            t.muted(),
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
            t.status_block(),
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
            spans.push(Span::styled(format!("  {hints}"), t.muted()));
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
        String::from("F4:settings"),
        String::from("?:help"),
        String::from("q:quit"),
    ]
}

fn draw_help(t: &Theme, f: &mut Frame) {
    // Compact: fits a 24-row terminal with a row to spare — a help modal
    // that does not fit is help nobody reads. Below the floor the whole frame
    // is the too-small notice, so this only ever renders at ≥ MIN_HEIGHT.
    let area = centered(66, 23, f.area());
    let body = vec![
        Line::from(Span::styled(
            " BPIC station console — keys ",
            Style::default(),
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
        Line::from(" F2 health · F3 trace — engineer · F4 settings — engineer edits"),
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
            t.muted(),
        )),
        Line::from(Span::styled(
            " CALIBRATION would need; events shown == journal.",
            t.muted(),
        )),
    ];
    f.render_widget(ratatui::widgets::Clear, area);
    f.render_widget(Paragraph::new(body).block(t.modal_block().title(" help ")), area);
}

/// Below the floor: say so honestly, name the dimensions, keep the quit keys
/// working (the event loop keeps running behind this frame).
fn draw_too_small(t: &Theme, f: &mut Frame, area: Rect) {
    let body = vec![
        Line::from(Span::styled("terminal too small", t.accent())),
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
        Paragraph::new(body).block(t.modal_block().title(" bpic ")),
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
    use super::state::{McuRow, Session};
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
        assert!(text.contains(icon::ACTIVE), "the highlighted candidate must be marked");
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

    /// The settings overlay (`F4`) renders the draft as a field list: the
    /// device section, one block of six fields per link, the cursor marker on
    /// the selected field, and the keys. What the engineer edits is exactly
    /// what the poller will read — the draft comes from the config file.
    #[test]
    fn the_settings_overlay_renders_the_draft_and_the_cursor() {
        let mut app = App::new("R1", 2, "run-settings");
        app.session = Some(Session { name: "eng1".into(), role: Role::Engineer });
        let draft: crate::mcu::config::DeviceConfig =
            toml::from_str(crate::mcu::config::SAMPLE_CONFIG).unwrap();
        app.settings = Some(super::super::settings::Settings {
            draft,
            sel: 3, // tib_count
            editing: false,
            buf: String::new(),
            err: None,
            dirty: true,
            discard_armed: false,
        });
        let text = render(&mut app, 120, 30).join("\n");
        assert!(text.contains("station settings"), "got:\n{text}");
        assert!(text.contains("[device]"), "the device section:\n{text}");
        assert!(text.contains("tib_count"), "the declared-TIB field:\n{text}");
        assert!(text.contains("[link 1:"), "the link section:\n{text}");
        assert!(
            text.contains(&format!("{}tib_count", icon::ACTIVE)),
            "the cursor marks the selected field (adjacent, like the tab row):\n{text}"
        );
        assert!(text.contains("unsaved"), "a dirty draft says so:\n{text}");
    }

    /// The mono tier keeps the settings overlay fully readable: every field
    /// name, value, hint and key survives with no colour at all — dropping
    /// colour must drop no information.
    #[test]
    fn the_settings_overlay_survives_mono() {
        let mut app = App::new("R1", 2, "run-settings-mono");
        app.theme = Theme::mono();
        app.session = Some(Session { name: "eng1".into(), role: Role::Engineer });
        let draft: crate::mcu::config::DeviceConfig =
            toml::from_str(crate::mcu::config::SAMPLE_CONFIG).unwrap();
        app.settings = Some(super::super::settings::Settings {
            draft,
            sel: 5, // the link's transport field
            editing: false,
            buf: String::new(),
            err: None,
            dirty: false,
            discard_armed: false,
        });
        let text = render(&mut app, 120, 30).join("\n");
        assert!(text.contains("poll_interval_ms"), "got:\n{text}");
        assert!(text.contains("j/k move"), "the keys survive mono:\n{text}");
        assert!(
            text.contains(&format!("{}transport", icon::ACTIVE)),
            "the cursor survives mono:\n{text}"
        );
    }

    /// The health overlay states the TIB count as declared — and when nothing
    /// is declared it says so plainly, never as a misleading zero.
    #[test]
    fn health_states_the_tib_count_as_declared() {
        let mut app = App::new("R1", 2, "run-tib");
        app.health_open = true;
        let text = render(&mut app, 120, 30).join("\n");
        assert!(
            text.contains("tib      : — not declared"),
            "the undeclared state renders as absent data:\n{text}"
        );
        app.tib_count = 4;
        let text = render(&mut app, 120, 30).join("\n");
        assert!(text.contains("4 declared behind the WIB"), "got:\n{text}");
        assert!(text.contains("not probed"), "the honest caveat:\n{text}");
    }

    /// Every verdict carries its symbol beside its word — the word is the
    /// signal, the symbol the scannable cue (skill: colour is never the only
    /// signal; pair it with a symbol).
    #[test]
    fn states_carry_their_symbol_beside_the_word() {
        let mut app = App::new("R1", 4, "run-icons");
        // A fresh site's recorded state is "—"; give site 1 a state word so
        // the assertion is about a real STATE cell, not the absent-data dash.
        let ev = bpic_domain::event::RunEvent {
            schema_version: 1,
            sdk_version: None,
            event_id: "e1".into(),
            run_id: "run-icons".into(),
            attempt_id: "a1".into(),
            site: 1,
            kind: bpic_domain::event::EventKind::StationState,
            ts_mono_ms: 0,
            ts_wall: String::from("1970-01-01T00:00:00Z"),
            clock_jump: false,
            payload: serde_json::json!({ "state": "IDLE" }),
        };
        app.sites[0].absorb(&ev);
        // Dashboard: site 1 carries the idle symbol beside its state word.
        let text = render(&mut app, 120, 30).join("\n");
        assert!(
            text.contains(&format!("{} IDLE", icon::IDLE)),
            "the idle site pairs its symbol with its state word:\n{text}"
        );
        // MCU pane: all four verdict words with their symbols.
        app.view = View::Mcu;
        app.mcu_rows = vec![
            McuRow { label: "WIB".into(), port: "COM3".into(), state: "ONLINE".into(), detail: "ok".into(), age_ms: Some(120) },
            McuRow { label: "TIB2".into(), port: "tcp://".into(), state: "OFFLINE".into(), detail: "down".into(), age_ms: None },
            McuRow { label: "TIB3".into(), port: "COM9".into(), state: "LINK ERROR".into(), detail: "timeout".into(), age_ms: None },
            McuRow { label: "TIB4".into(), port: "COM8".into(), state: "NOT PROBED".into(), detail: "off".into(), age_ms: None },
        ];
        let text = render(&mut app, 120, 30).join("\n");
        for (glyph, word) in [
            (icon::ONLINE, "ONLINE"),
            (icon::OFFLINE, "OFFLINE"),
            (icon::WARN, "LINK ERROR"),
            (icon::UNKNOWN, "NOT PROBED"),
        ] {
            assert!(
                text.contains(&format!("{glyph} {word}")),
                "missing '{glyph} {word}' in:\n{text}"
            );
        }
        // Health overlay: the safety line pairs its symbol with its word.
        app.health_open = true;
        let text = render(&mut app, 120, 30).join("\n");
        assert!(
            text.contains(&format!("{} OK", icon::OK)),
            "health safety line:\n{text}"
        );
    }

    /// The mono tier (`NO_COLOR`) keeps every word and every symbol: dropping
    /// colour must drop no information (skill: the console's colour is never
    /// its only signal).
    #[test]
    fn the_mono_tier_keeps_every_word_and_symbol() {
        let mut app = App::new("R1", 4, "run-mono");
        app.theme = Theme::mono();
        app.view = View::Mcu;
        app.mcu_rows = vec![McuRow {
            label: "WIB".into(),
            port: "COM3".into(),
            state: "ONLINE".into(),
            detail: String::new(),
            age_ms: None,
        }];
        let text = render(&mut app, 120, 30).join("\n");
        assert!(text.contains("MCU LINKS"), "the pane itself survives mono:\n{text}");
        assert!(
            text.contains(&format!("{} ONLINE", icon::ONLINE)),
            "link symbols survive mono:\n{text}"
        );
        assert!(text.contains(" SIM "), "the mode badge survives mono");
        assert!(text.contains("user:—"), "the identity survives mono");
    }

    /// The active tab is marked where an inactive tab carries its leading
    /// space, so switching panes never shifts the strip — and the marker
    /// survives monochrome, unlike a background block.
    #[test]
    fn the_active_tab_is_marked_and_the_marker_moves() {
        let mut app = App::new("R1", 4, "run-tab");
        let text = render(&mut app, 120, 30).join("\n");
        assert!(
            text.contains(&format!("{}1:SITES", icon::ACTIVE)),
            "the sites tab is marked active:\n{text}"
        );
        app.view = View::Events;
        let text = render(&mut app, 120, 30).join("\n");
        assert!(text.contains(&format!("{}2:EVENTS", icon::ACTIVE)));
        assert!(
            !text.contains(&format!("{}1:SITES", icon::ACTIVE)),
            "the marker must move to the active tab, not duplicate:\n{text}"
        );
    }
}
