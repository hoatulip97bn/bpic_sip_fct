//! Deterministic rendering on top of the layout resolver (plan §4, X4).
//!
//! Rules enforced here, not left to the caller:
//! * `site` and `state` are drawn at every supported width, and colour is never
//!   the only signal — every condition also has text.
//! * Columns hidden for width move into the details block, so their values stay
//!   reachable (never dropped).
//! * A value that is not fresh is labeled stale; skipped is labeled skipped.
//! * Long labels and DUT IDs are ellipsized by display width.
//! * Below the profile's minimum width the minimal safety screen is drawn, and
//!   it always contains Abort.

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout as TLayout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Widget;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use bpic_ui_profile::{Layout, UiProfile};

use crate::view::RunView;

/// Health fields in header order. Kept here so a profile edit cannot rename a
/// safety field.
const HEALTH_LABELS: [&str; 3] = ["safety", "handler", "mes"];

/// Draw the operator screen into `buf`.
pub fn draw(buf: &mut Buffer, view: &RunView, profile: &UiProfile) {
    let area = *buf.area();
    let layout = profile.layout_for(area.width);
    if !layout.fits_minimum {
        minimal_safety_screen(buf, view, area, profile);
        return;
    }
    let [header, body, footer] = TLayout::vertical([
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(2),
    ])
    .areas(area);
    draw_header(buf, header, view);
    draw_body(buf, body, view, profile, &layout);
    draw_footer(buf, footer, view);
}

fn draw_header(buf: &mut Buffer, area: Rect, view: &RunView) {
    let s = &view.station;
    let ident = [
        format!("adapter:{}", s.adapter),
        format!("profile:{}", short_hash(&s.profile_hash)),
        format!("lot:{}", s.lot),
        format!("route:{}", s.route),
        format!("stage:{}", s.ft_stage),
        format!("role:{}", s.operator_role),
    ]
    .join("  ");
    let health = HEALTH_LABELS
        .iter()
        .zip([view.safety, view.handler, view.mes])
        .map(|(name, h)| format!("{name}:{}", h.label()))
        .collect::<Vec<_>>()
        .join("  ");
    let line0 = Line::from(vec![
        Span::styled(
            format!(" {} ", view.mode.label()),
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED),
        ),
        Span::raw(ident),
    ]);
    Paragraph::new(Text::from(vec![line0, Line::from(health)])).render(area, buf);
}

fn draw_body(buf: &mut Buffer, area: Rect, view: &RunView, profile: &UiProfile, layout: &Layout) {
    let cap = usize::from(profile.label_cap);
    let visible = &layout.visible;
    let widths: Vec<u16> = visible
        .iter()
        .map(|f| column_width(f, view, cap).saturating_add(1))
        .collect();

    let rows: Vec<Row> = view
        .sites
        .iter()
        .enumerate()
        .skip(view.scroll.min(view.sites.len()))
        .map(|(i, row)| {
            let cells: Vec<Cell> = visible
                .iter()
                .map(|f| {
                    // DUT IDs are masked in the table; the details block below
                    // keeps the full value (plan §4).
                    let text = if f == "dut_id" {
                        mask(&row.dut_id)
                    } else {
                        row.field(f)
                    };
                    Cell::from(fit(&text, cap))
                })
                .collect();
            let mut r = Row::new(cells);
            if i == view.selected {
                r = r.style(Style::default().add_modifier(Modifier::BOLD));
            }
            r
        })
        .collect();

    let table = Table::new(rows, widths)
        .header(Row::new(
            visible.iter().map(|f| fit(f, cap)).collect::<Vec<String>>(),
        ))
        .column_spacing(1)
        .block(Block::new().title(format!(" sites ({}) ", view.sites.len())));

    // Size the details block to the text it has to wrap into, so a value moved
    // out of the table is never clipped away by a fixed two-line panel. The
    // table keeps at least three rows.
    let mut details = details_text(view, &details_fields(profile, layout));
    let needed = wrapped_line_count(&details, area.width) as u16 + 1; // +1 border
    let budget = area.height.saturating_sub(3).max(1);
    if needed + 1 > budget {
        // Say that there is more rather than silently truncating (plan §4).
        let extra = needed + 1 - budget;
        details.push_str(&format!("\n(+{extra} more)"));
    }
    let details_height = needed.min(budget).max(1);
    let [table_area, details_area] =
        TLayout::vertical([Constraint::Min(3), Constraint::Length(details_height)]).areas(area);

    table.render(table_area, buf);
    Paragraph::new(details)
        .wrap(Wrap { trim: false })
        .block(Block::new().borders(Borders::TOP).title(" details "))
        .render(details_area, buf);
}

/// Greedy wrap count by display width (the same measure the table uses), used
/// to size the details panel without guessing.
fn wrapped_line_count(text: &str, width: u16) -> usize {
    let width = usize::from(width).max(1);
    text.split('\n')
        .map(|line| {
            let mut lines = 1;
            let mut used = 0usize;
            for ch in line.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0).max(1);
                if used + cw > width {
                    lines += 1;
                    used = cw;
                } else {
                    used += cw;
                }
            }
            lines
        })
        .sum()
}

fn column_width(field: &str, view: &RunView, cap: usize) -> u16 {
    let mut w = field.width();
    for row in &view.sites {
        w = w.max(row.field(field).width());
    }
    u16::try_from(w.clamp(3, cap)).unwrap_or(3)
}

/// Fields whose values must stay reachable in the details block: the ones the
/// resolver hid for width, plus the view-model fields this profile never
/// declares (otherwise a value is simply lost).
fn details_fields(profile: &UiProfile, layout: &Layout) -> Vec<String> {
    let mut out = layout.hidden.clone();
    for f in bpic_ui_profile::VIEW_MODEL_FIELDS {
        let declared = profile.columns.iter().any(|c| &c.field == f);
        if !declared && !layout.visible.iter().any(|v| v == f) {
            out.push((*f).to_string());
        }
    }
    out
}

fn details_text(view: &RunView, hidden: &[String]) -> String {
    let Some(row) = view.selected_row() else {
        return "no site selected".to_string();
    };
    let mut parts = vec![
        format!("site {}", row.site),
        // "DUT PASS" and "released to sort" are different facts.
        format!("dut_id={}", row.dut_id),
        format!("state={}", row.state),
        format!(
            "sort={}",
            if row.released_to_sort {
                "released"
            } else {
                "not released"
            }
        ),
    ];
    for f in hidden {
        // Already shown above; do not repeat it.
        if f == "site" || f == "state" || f == "dut_id" {
            continue;
        }
        parts.push(format!("{f}={}", row.field(f)));
    }
    // One field per line: a value is never split across columns, and a wide
    // value stays readable instead of being scattered by word wrapping.
    parts.join("\n")
}

fn draw_footer(buf: &mut Buffer, area: Rect, view: &RunView) {
    let st = view.stats;
    // Widened first: percentages must not overflow on a huge denominator.
    let pct = |n: u32| {
        if st.tested == 0 {
            0
        } else {
            (u64::from(n) * 100 / u64::from(st.tested)) as u32
        }
    };
    let line0 = format!(
        "tested {}  first-pass {} ({}%)  retest {}  final yield {} ({}%)  uploads pending {}",
        st.tested,
        st.first_pass,
        pct(st.first_pass),
        st.retest,
        st.final_pass,
        pct(st.final_pass),
        view.pending_uploads,
    );
    // Oldest alert first; the Abort binding is never conditional on width.
    let alert = view
        .alerts
        .first()
        .map(|a| format!("alert: {a}"))
        .unwrap_or_else(|| "alert: none".into());
    let line1 = format!("{alert}    [F10] ABORT");
    Paragraph::new(Text::from(vec![Line::from(line0), Line::from(line1)])).render(area, buf);
}

/// Below the minimum supported layout: a screen that still shows state and
/// Abort, and states that new starts are inhibited (plan §4).
fn minimal_safety_screen(buf: &mut Buffer, view: &RunView, area: Rect, profile: &UiProfile) {
    let holding = view
        .sites
        .iter()
        .filter(|r| r.state == "HOLD" || r.state == "QUARANTINE")
        .count();
    // Every line is kept short enough for the narrowest supported terminal
    // (40 columns): a safety screen that wraps is a safety screen that hides.
    let lines = vec![
        Line::from(Span::styled(
            " !! MINIMAL SAFETY SCREEN ",
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD),
        )),
        Line::from(format!("width {}, needs {}", area.width, profile.min_width)),
        Line::from(format!(
            "mode {}  sites {}",
            view.mode.label(),
            view.sites.len()
        )),
        Line::from(format!("hold/quarantine {}", holding)),
        Line::from(format!("safety:{}", view.safety.label())),
        Line::from(format!("handler:{}", view.handler.label())),
        Line::from(format!("mes:{}", view.mes.label())),
        Line::from("new runs INHIBITED"),
        Line::from("[F10] ABORT (always here)"),
    ];
    Paragraph::new(Text::from(lines)).render(area, buf);
}

/// Mask a DUT ID for the table: everything but the last four characters.
pub fn mask(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 4 {
        return id.to_string();
    }
    let hidden = chars.len() - 4;
    format!(
        "{}{}",
        "*".repeat(hidden),
        chars[hidden..].iter().collect::<String>()
    )
}

/// Ellipsize by display width so wide (CJK) text cannot overflow a column.
pub fn fit(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if s.width() <= width {
        return s.to_string();
    }
    let limit = width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > limit {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// First eight **characters** of a digest/identifier for display.
///
/// Counting characters, not bytes: slicing bytes would panic on any non-ASCII
/// input, and the value here comes from a profile a human edits.
fn short_hash(h: &str) -> String {
    match h.chars().count() {
        0 => "none".to_string(),
        n if n <= 8 => h.to_string(),
        _ => h.chars().take(8).collect(),
    }
}

/// Headless render: the frame as plain lines. Used by `bpic ui preview` and by
/// the snapshot tests, so what CI asserts is what the CLI prints.
pub fn render_lines(view: &RunView, profile: &UiProfile, width: u16, height: u16) -> Vec<String> {
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    draw(&mut buf, view, profile);
    (0..height)
        .map(|y| {
            let line: String = (0..width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect();
            line.trim_end().to_string()
        })
        .collect()
}
