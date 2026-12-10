//! Layout snapshots (plan §4, X4). These assert the frame as text, which is
//! exactly what `bpic ui preview` prints, so a regression here is visible to an
//! operator as well as to CI.

use bpic_ui::{render_lines, Health, Mode, RunView, SiteRow, StationInfo, YieldStats};
use bpic_ui_profile::UiProfile;

const PROFILE: &str = include_str!("../../../examples/ui.toml");

fn profile() -> UiProfile {
    UiProfile::from_toml_str(PROFILE).unwrap()
}

fn site(n: u16, state: &str) -> SiteRow {
    SiteRow {
        site: n,
        dut_id: format!("LOT01-DUT-{n:04}-XYZ"),
        state: state.to_string(),
        current_test: "VDD_leakage".to_string(),
        elapsed_s: 12,
        last_value: Some("0.42".to_string()),
        unit: "uA".to_string(),
        ll: "0.1".into(),
        ul: "1.0".into(),
        hbin: None,
        sbin: None,
        first_failure: None,
        value_fresh: true,
        skipped: false,
        released_to_sort: false,
    }
}

fn view() -> RunView {
    RunView {
        mode: Mode::Sim,
        station: StationInfo {
            adapter: "cyg".into(),
            profile_hash: "a1b2c3d4e5f6".into(),
            lot: "L01".into(),
            route: "FT1".into(),
            ft_stage: "FT1".into(),
            operator_role: "operator".into(),
        },
        safety: Health::Ok,
        handler: Health::Unknown,
        mes: Health::Unknown,
        sites: (1..=4).map(|n| site(n, "Running")).collect(),
        selected: 0,
        scroll: 0,
        stats: YieldStats {
            tested: 4,
            first_pass: 3,
            retest: 1,
            final_pass: 4,
        },
        pending_uploads: 2,
        alerts: vec!["site 3: handler NACK".into()],
    }
}

fn frame(w: u16, h: u16) -> Vec<String> {
    render_lines(&view(), &profile(), w, h)
}

fn frame_of(v: &RunView, w: u16, h: u16) -> Vec<String> {
    render_lines(v, &profile(), w, h)
}

fn joined(w: u16, h: u16) -> String {
    frame(w, h).join("\n")
}

#[test]
fn at_80x24_mandatory_fields_and_abort_are_present() {
    let f = joined(80, 24);
    assert!(f.contains("site"), "mandatory site column missing:\n{f}");
    assert!(f.contains("state"), "mandatory state column missing:\n{f}");
    assert!(f.contains("[F10] ABORT"), "abort missing:\n{f}");
    assert!(f.contains("SIM"), "mode missing:\n{f}");
    assert!(
        f.contains("safety:ok") && f.contains("handler:unknown"),
        "health missing:\n{f}"
    );
}

#[test]
fn columns_the_resolver_hides_stay_reachable_in_details() {
    // A narrow-but-legal terminal hides low-priority columns; their values must
    // move to the details block rather than disappear (plan §4).
    let mut p = profile();
    p.min_width = 40;
    let wide = render_lines(&view(), &p, 120, 30).join("\n");
    let narrow = render_lines(&view(), &p, 40, 30).join("\n");
    let wide_cols = wide.lines().nth(3).unwrap();
    let narrow_cols = narrow.lines().nth(3).unwrap();
    // Labels are ellipsized to the profile's label_cap, so match the prefix.
    assert!(
        wide_cols.contains("current_t"),
        "wide frame should show current_test:\n{wide}"
    );
    assert!(
        wide.contains("VDD_leaka"),
        "current_test value missing from the table:\n{wide}"
    );
    assert!(
        !narrow_cols.contains("current_t"),
        "narrow frame should have hidden it:\n{narrow}"
    );
    assert!(
        narrow.contains("current_test=VDD_leakage"),
        "hidden value lost:\n{narrow}"
    );
    assert!(
        narrow.contains("ll=0.1") && narrow.contains("ul=1.0"),
        "undeclared fields lost:\n{narrow}"
    );
}

#[test]
fn below_minimum_width_renders_the_minimal_safety_screen() {
    let f = joined(40, 12);
    assert!(
        f.contains("MINIMAL SAFETY SCREEN"),
        "missing safety screen:\n{f}"
    );
    assert!(
        f.contains("INHIBITED"),
        "must state that new starts are inhibited:\n{f}"
    );
    assert!(f.contains("ABORT"), "abort must survive every width:\n{f}");
    assert!(
        f.contains("safety:ok"),
        "safety state must survive every width:\n{f}"
    );
}

#[test]
fn rendering_is_deterministic_and_selection_survives_resize() {
    assert_eq!(joined(80, 24), joined(80, 24));
    let v = view();
    let before = render_lines(&v, &profile(), 160, 40);
    let after = render_lines(&v, &profile(), 80, 24);
    // The selected site does not move when the terminal shrinks.
    assert!(before.iter().any(|l| l.contains("site 1")), "{before:?}");
    assert!(
        after.iter().any(|l| l.contains("site 1")),
        "selection moved on resize:\n{after:?}"
    );
}

#[test]
fn stale_and_skipped_values_are_labeled_never_presented_as_fresh() {
    let mut v = view();
    v.sites[0].value_fresh = false;
    let f = render_lines(&v, &profile(), 160, 40).join("\n");
    assert!(
        f.contains("last_value=0.42uA (stale)"),
        "stale value not labeled:\n{f}"
    );

    let mut v = view();
    v.sites[0].skipped = true;
    let f = render_lines(&v, &profile(), 160, 40).join("\n");
    assert!(
        f.contains("last_value=skipped"),
        "skipped measurement not labeled:\n{f}"
    );
}

#[test]
fn long_and_wide_ids_are_ellipsized_in_the_table_but_kept_in_details() {
    let long = "_lot_01_设备编号_九八七六五四三二一_超长DUT标识";
    let mut v = view();
    v.sites[0].dut_id = long.to_string();
    let f = frame_of(&v, 120, 30);
    let text = f.join("\n");
    assert!(
        text.contains('…'),
        "long label should be ellipsized:\n{text}"
    );
    for line in &f {
        // Wide (CJK) characters count twice; nothing may overflow the frame.
        assert!(
            unicode_width::UnicodeWidthStr::width(line.as_str()) <= 120,
            "line overflows width: {line:?}"
        );
    }
    // A value that is wider than the panel wraps; it must still be fully
    // present in the details block.
    // Wide glyphs are padded to two cells, so compare ignoring whitespace.
    let unwrapped: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        unwrapped.contains(&format!("dut_id={long}")),
        "full value lost from details:\n{text}"
    );
}

#[test]
fn yields_report_their_denominator_and_pending_uploads() {
    let f = joined(120, 30);
    assert!(
        f.contains("first-pass 3 (75%)"),
        "first-pass percentage missing:\n{f}"
    );
    assert!(
        f.contains("final yield 4 (100%)"),
        "final yield missing:\n{f}"
    );
    assert!(
        f.contains("uploads pending 2"),
        "pending uploads missing:\n{f}"
    );
    assert!(
        f.contains("alert: site 3: handler NACK"),
        "oldest alert missing:\n{f}"
    );
}

#[test]
fn dut_ids_are_masked_in_the_table() {
    let v = view();
    let f = frame_of(&v, 160, 40);
    let table_rows: Vec<&String> = f
        .iter()
        .filter(|l| l.starts_with('1') || l.starts_with('2'))
        .collect();
    assert!(!table_rows.is_empty(), "no site rows rendered:\n{f:?}");
    for row in table_rows {
        assert!(
            !row.contains("LOT01-DUT-0001-XYZ"),
            "DUT id leaked into the table: {row}"
        );
    }
    let joined = f.join("\n");
    assert!(
        joined.contains("XYZ"),
        "masked id should keep its suffix:\n{joined}"
    );
    // The operator can still recover the full id from the details block.
    assert!(joined.contains("dut_id=LOT01-DUT-0001-XYZ"), "{joined}");
}

/// The header shortens the station profile hash. Profiles are human-edited, so
/// the value may be non-ASCII: shortening must not slice mid-character and must
/// not panic (S2).
#[test]
fn non_ascii_profile_hash_is_shortened_without_panicking() {
    let mut v = view();
    v.station.profile_hash = "設定ファイル-_0123456789".to_string();
    let f = render_lines(&v, &profile(), 160, 40).join("\n");
    // Wide glyphs are padded to two cells, so compare ignoring whitespace.
    let unwrapped: String = f.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        unwrapped.contains("profile:設定ファイル-_"),
        "first eight characters, not bytes: {f}"
    );
    assert!(
        !unwrapped.contains("0123456789"),
        "the tail must be dropped: {f}"
    );
    for line in f.lines() {
        assert!(
            unicode_width::UnicodeWidthStr::width(line) <= 160,
            "line overflows: {line:?}"
        );
    }
}

/// Proves the same frame survives a real terminal draw loop, not just the
/// headless path the CLI uses.
#[test]
fn draws_into_a_test_backend_terminal() {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let (v, p) = (view(), profile());
    term.draw(|f| bpic_ui::draw(f.buffer_mut(), &v, &p))
        .unwrap();
    let buf = term.backend().buffer().clone();
    let rendered: Vec<String> = (0..24)
        .map(|y| {
            let row: String = (0..80u16)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect();
            row.trim_end().to_string()
        })
        .collect();
    let text = rendered.join("\n");
    assert!(text.contains("site") && text.contains("ABORT"), "{text}");
    // Headless and terminal paths agree on the mandatory content.
    assert_eq!(
        rendered.iter().filter(|l| l.contains("ABORT")).count(),
        frame(80, 24).iter().filter(|l| l.contains("ABORT")).count()
    );
}
