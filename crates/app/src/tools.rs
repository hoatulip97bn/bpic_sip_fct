//! Every operation the station app can perform, in one place.
//!
//! The CLI, the integration tests, and the MCP server all go through these
//! functions. There is deliberately no second copy of the run lifecycle for the
//! agent surface: an agent must see exactly what an operator would see on the
//! same terminal, down to the wording.
//!
//! Each function returns a [`Report`] — lines plus an [`Outcome`] — rather than
//! printing. Rendering belongs to the caller, so the exit-status contract
//! (0 / 1 = diagnostics, 2 = divergence, 3 = preflight refusal) stays visible in
//! one file instead of being scattered through `println!` calls.

use std::path::Path;

use serde_json::json;

use bpic_station_io::{dedupe, Journal};

use crate::durable;

/// How a command ended, in the terms the operator contract uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Everything checked out.
    Ok,
    /// Diagnostics were found; the CLI exits 1.
    Diagnostics,
    /// The two journals diverge at this event index; the CLI exits 2.
    Divergence(usize),
    /// Durable storage could not be proven, so nothing was written. The CLI
    /// exits 3, the status the runbook promises for a lost mount.
    Refused,
}

/// The lines a command produced, plus how it ended.
#[derive(Debug, Clone)]
pub struct Report {
    pub lines: Vec<String>,
    pub outcome: Outcome,
}

impl Report {
    fn new(lines: Vec<String>, outcome: Outcome) -> Self {
        Self { lines, outcome }
    }

    /// The whole report as one string, for a terminal or an MCP text result.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Process exit status for this report.
    pub fn exit_code(&self) -> u8 {
        match self.outcome {
            Outcome::Ok => 0,
            Outcome::Diagnostics => 1,
            Outcome::Divergence(_) => 2,
            Outcome::Refused => durable::EXIT_PREFLIGHT_REFUSED,
        }
    }
}

/// The event schema as shipped. Published to agents so a generated payload can
/// be checked against the same file the tests validate against.
pub const EVENT_SCHEMA: &str = include_str!("../../../schemas/event.schema.json");

/// Read-only station/profile sanity checks (plan §4). Never energises.
pub fn doctor(profile: &str) -> Report {
    // The mode line answers "what can this build run": SIM always; ONLINE
    // where the live UART transport exists and a fixture link is configured.
    let online = if cfg!(windows) {
        "online: `bpic run --mode online` runs the recipe against the fixture link in mcu_devices.toml"
    } else {
        "online: refused here — the live UART transport exists only on Windows"
    };
    Report::new(
        vec![
            format!("mode            : sim (default); {online}"),
            format!("adapter profile : {profile}"),
            format!("known caps      : {:?}", crate::R1_CAPABILITIES),
            format!("known functions : {:?}", crate::R1_FUNCTIONS),
            "journal support : jsonl append + replay + dedupe".to_string(),
            "NOTE: calibration/signature/topology checks require the".to_string(),
            "      signed station manifest (R0 input) — not yet present.".to_string(),
        ],
        Outcome::Ok,
    )
}

/// Machine-readable capabilities, for a caller that needs to branch rather than
/// read. Answers "what can this build do", never "what will it do for you".
pub fn capabilities() -> String {
    serde_json::to_string_pretty(&json!({
        "server": "bpic",
        "engine_version": env!("CARGO_PKG_VERSION"),
        "mode": "sim",
        // The live modes this build can run: `online` exists where the live
        // UART transport does (Windows). A mode absent from this list is
        // refused with a reason, never silently served.
        "live_modes": if cfg!(windows) {
            serde_json::json!(["online"])
        } else {
            serde_json::json!([])
        },
        // `transmit` answers "will a tool move hardware by default": no. A
        // live run is an explicit operator action (`bpic run --mode online`,
        // published in `live_modes`), and no MCP tool exposes it.
        "transmit": false,
        "adapters": ["cyg", "tt"],
        "capabilities": crate::R1_CAPABILITIES,
        "functions": crate::R1_FUNCTIONS,
        "scenarios": ["ok", "missing-suffix", "wrong-fixture", "partial-frame", "uncalibrated"],
        "event_schema_version": bpic_domain::SCHEMA_VERSION,
        "manifest_schema_version": durable::RUNTIME_MANIFEST_SCHEMA,
        "trace_budgets": {
            "per_run_bytes": durable::TRACE_PER_RUN_CAP_BYTES,
            "station_quota_bytes": durable::TRACE_STATION_QUOTA_BYTES,
            "source": "placeholder until the signed station profile lands (R0)",
        },
        "exit_codes": {"ok": 0, "diagnostics": 1, "divergence": 2, "preflight_refused": 3},
    }))
    .unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"))
}

/// Lint a recipe against the R1 capability allow-list.
pub fn lint(recipe: &Path) -> bpic_domain::Result<Report> {
    let src = std::fs::read_to_string(recipe)?;
    let recipes = bpic_flow::compile_yaml(&src)?;
    let mut lines = Vec::new();
    let mut bad = 0;
    for r in &recipes {
        for d in bpic_flow::lint(r, crate::R1_CAPABILITIES, crate::R1_RULES, crate::R1_FUNCTIONS) {
            lines.push(format!("error: {d}"));
            bad += 1;
        }
    }
    if bad > 0 {
        return Ok(Report::new(lines, Outcome::Diagnostics));
    }
    lines.push(format!("ok: {} recipe(s), 0 diagnostics", recipes.len()));
    Ok(Report::new(lines, Outcome::Ok))
}

/// A simulated run through the durable path (preflight → manifest → events).
///
/// Writes files; that is the one tool here that does. It still refuses before
/// creating anything when durable storage cannot be proven (G2/X1), and refuses
/// a recipe it cannot compile or lint before that.
pub fn run(req: durable::RunRequest<'_>) -> bpic_domain::Result<Report> {
    // Mode gate: this build runs SIM, and — on Windows, with a configured
    // fixture link — ONLINE against the hardware. An unknown mode refuses
    // here, before a single file is created; `durable::write_run` repeats
    // every check for its direct callers, so each entry sees the same
    // refusal with the same reason.
    if req.mode != "sim" && req.mode != "online" {
        return Err(format!(
            "unknown mode '{}': this build runs 'sim', and 'online' on Windows",
            req.mode
        )
        .into());
    }
    let uart_log = req.uart_log.map(|p| p.to_path_buf());
    let run_id = req.run_id.to_string();
    let report = durable::write_run(req)?;
    let mut lines = vec![format!(
        "run {} complete: journal at {}",
        run_id,
        report.journal.display()
    )];
    // A live run names the link it used: the evidence should say which
    // fixture answered, not just that one did.
    if let Some(link) = &report.fixture_link {
        lines.push(format!("fixture link    : {link} (mode online)"));
    }
    lines.push(format!(
        "manifest: {} (sdk {}, topology {})",
        report.manifest.display(),
        report.sdk_version,
        report.topology
    ));
    lines.push(format!(
        "journal durable: {} (fsync {})",
        report.durable,
        if report.durable {
            "on"
        } else {
            "OFF - replay/debug only"
        }
    ));
    lines.push(format!(
        "trace spool: {}/{} bytes accounted",
        report.trace_used, report.trace_quota
    ));
    // The result block is appended, not woven in: what the run amounted to is a
    // separate fact from where the evidence was written.
    lines.extend(report.summary.render());
    if let Some(u) = uart_log.or(report.uart_log) {
        lines.push(format!("uart log      : {}", u.display()));
    }
    let outcome = if report.summary.is_pass() {
        Outcome::Ok
    } else {
        // A run whose steps did not all pass exits non-zero. Diagnostics is the
        // right code: the run happened, it just did not succeed.
        Outcome::Diagnostics
    };
    Ok(Report::new(lines, outcome))
}

/// Replay a journal with the production parser (plan §4). Read-only.
pub fn replay(journal: &Path) -> bpic_domain::Result<Report> {
    let events = replay_events(journal)?;
    let mut lines = Vec::with_capacity(events.len() + 1);
    for e in &events {
        lines.push(format!(
            "{} site={} {} {}",
            e.event_id,
            e.site,
            e.kind_tag(),
            serde_json::to_string(&e.payload)?
        ));
    }
    lines.push(format!("-- {} events", events.len()));
    Ok(Report::new(lines, Outcome::Ok))
}

/// The per-step UART log for a journal, regenerated from the events. Read-only.
///
/// Read-only because it *reads the journal*, not because it is inert: writing the
/// file is a separate, explicit act (`bpic uart-log --out`).
pub fn uart_log(journal: &Path) -> bpic_domain::Result<Report> {
    let events = replay_events(journal)?;
    let text = crate::uart_log::render(&events);
    let mut lines = text.lines().map(str::to_string).collect::<Vec<_>>();
    let outcome = Outcome::Ok;
    #[allow(clippy::needless_range_loop)]
    if lines.is_empty() {
        lines.push("no events in journal".to_string());
    }
    Ok(Report::new(lines, outcome))
}

/// Write the UART log for a journal to `out`.
pub fn uart_log_to(journal: &Path, out: &Path) -> bpic_domain::Result<Report> {
    let events = replay_events(journal)?;
    std::fs::write(out, crate::uart_log::render(&events))?;
    Ok(Report::new(
        vec![format!(
            "uart log: {} events -> {}",
            events.len(),
            out.display()
        )],
        Outcome::Ok,
    ))
}

/// What the run amounted to. Read-only: derived from the events on disk.
pub fn result(journal: &Path) -> bpic_domain::Result<Report> {
    let events = dedupe(replay_events(journal)?)?;
    let summary = crate::result::summarise(&events);
    let mut lines = summary.render();
    let mut outcome = if summary.is_pass() {
        Outcome::Ok
    } else {
        Outcome::Diagnostics
    };
    if summary.run_ids.is_empty() {
        lines.push("(no run recorded in this journal)".to_string());
        lines.push("-- an empty journal is not a passing run".to_string());
        outcome = Outcome::Diagnostics;
    }
    Ok(Report::new(lines, outcome))
}

/// First divergence between two journals (plan §4, event-level). Read-only.
pub fn diff(a: &Path, b: &Path) -> bpic_domain::Result<Report> {
    let ea = replay_events(a)?;
    let eb = replay_events(b)?;
    for i in 0..ea.len().max(eb.len()) {
        match (&ea.get(i), &eb.get(i)) {
            (Some(x), Some(y)) if x.kind == y.kind && x.payload == y.payload => {}
            (Some(x), Some(y)) => {
                return Ok(Report::new(
                    vec![
                        format!("divergence at event {i}:"),
                        format!(
                            "  a: {} {} {}",
                            x.event_id,
                            x.kind_tag(),
                            serde_json::to_string(&x.payload)?
                        ),
                        format!(
                            "  b: {} {} {}",
                            y.event_id,
                            y.kind_tag(),
                            serde_json::to_string(&y.payload)?
                        ),
                    ],
                    Outcome::Divergence(i),
                ))
            }
            (Some(x), None) => {
                return Ok(Report::new(
                    vec![format!(
                        "divergence at event {i}: only in a ({} {})",
                        x.event_id,
                        x.kind_tag()
                    )],
                    Outcome::Divergence(i),
                ))
            }
            (None, Some(y)) => {
                return Ok(Report::new(
                    vec![format!(
                        "divergence at event {i}: only in b ({} {})",
                        y.event_id,
                        y.kind_tag()
                    )],
                    Outcome::Divergence(i),
                ))
            }
            (None, None) => break,
        }
    }
    Ok(Report::new(
        vec!["identical event streams".to_string()],
        Outcome::Ok,
    ))
}

/// Resolve the deterministic UI layout for a terminal width (G5). Read-only.
pub fn ui_layout(profile: &Path, width: u16) -> bpic_domain::Result<Report> {
    let p = ui_profile(profile)?;
    let layout = p.layout_for(width);
    let mut lines = vec![
        format!("width {width} : fits_minimum={}", layout.fits_minimum),
        format!("visible: {}", layout.visible.join(", ")),
    ];
    if !layout.hidden.is_empty() {
        lines.push(format!("details: {}", layout.hidden.join(", ")));
    }
    if !layout.fits_minimum {
        lines.push("NOTE: below minimum supported layout — operator view shows the minimal safety/resize screen (plan §4)".to_string());
    }
    Ok(Report::new(lines, Outcome::Ok))
}

/// Render the operator view headlessly at a given size (X4). Read-only.
pub fn ui_preview(
    profile: &Path,
    replay_journal: Option<&Path>,
    width: u16,
    height: u16,
) -> bpic_domain::Result<Report> {
    let p = ui_profile(profile)?;
    // Derived from the journal when given; otherwise an empty view. Nothing
    // here energises or transmits (plan §4).
    let view = match replay_journal {
        Some(path) => bpic_ui::view::from_events(&replay_events(path)?),
        None => bpic_ui::RunView::default(),
    };
    let lines = bpic_ui::render_lines(&view, &p, width, height)
        .into_iter()
        .collect();
    Ok(Report::new(lines, Outcome::Ok))
}

/// Validate an editable handler profile (G4). Never talks to a handler.
pub fn handler_check(profile: &Path) -> bpic_domain::Result<Report> {
    use bpic_handler::profile::ContractStatus;
    let p =
        bpic_handler::profile::HandlerProfile::from_toml_str(&std::fs::read_to_string(profile)?)?;
    let mut lines = vec![
        format!("profile {} (model {}) OK", p.name, p.model),
        format!(
            "checksum algo : {:?} (reviewed set only — G4)",
            p.checksum.algo
        ),
        format!("field order   : {:?}", p.field_order.order),
        format!("delimiter     : {:?}, end {:?}", p.delimiter, p.request_end),
    ];
    // X3: the profile's own claim, never inferred from its contents.
    match p.contract_status {
        ContractStatus::Illustrative => {
            lines.push("contract status : ILLUSTRATIVE - encode_live() will refuse".to_string());
            lines
                .push("                    (X3: direction, byte samples, firmware and".to_string());
            lines.push(
                "                    timing bounds still owed by TDE/Automation)".to_string(),
            );
        }
        ContractStatus::Verified => {
            lines.push("contract status : VERIFIED (live encode permitted)".to_string());
        }
    }
    Ok(Report::new(lines, Outcome::Ok))
}

/// Measure durable storage for a would-be journal, writing nothing (G2/X1).
///
/// Lets an agent ask "could a run go there?" before it asks for a run. The
/// answer comes from the same check the run itself performs.
pub fn storage_preflight(path: &Path) -> bpic_domain::Result<Report> {
    match durable::preflight(path) {
        Ok(e) => Ok(Report::new(
            vec![
                format!("path          : {}", e.path.display()),
                format!("probe         : {}", e.probe),
                match e.free_bytes {
                    Some(free) => format!(
                        "free bytes    : {free} (policy minimum {})",
                        e.policy_min_bytes
                    ),
                    None => format!(
                        "free bytes    : unknown (policy minimum {}) — a run would be refused",
                        e.policy_min_bytes
                    ),
                },
                "wrote nothing: this is a measurement only".to_string(),
            ],
            Outcome::Ok,
        )),
        Err(e) => Ok(Report::new(
            vec![
                format!("path  : {}", path.display()),
                format!("refused: {e}"),
                "wrote nothing: no directory was created to satisfy this check".to_string(),
            ],
            // Same status a run would exit with for the same refusal, so the
            // preflight tool cannot be more optimistic than the run it previews.
            Outcome::Refused,
        )),
    }
}

/// Open and replay a journal with the production parser, de-duplicated.
fn replay_events(path: &Path) -> bpic_domain::Result<Vec<bpic_domain::event::RunEvent>> {
    let events = dedupe(Journal::open_buffered(path)?.replay()?)?;
    Ok(events)
}

fn ui_profile(path: &Path) -> bpic_domain::Result<bpic_ui_profile::UiProfile> {
    let src = std::fs::read_to_string(path)?;
    Ok(bpic_ui_profile::UiProfile::from_toml_str(&src)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_and_capabilities_agree_on_what_the_build_can_do() {
        let d = doctor("cyg");
        assert_eq!(d.exit_code(), 0);
        assert!(d.text().contains("sim"));
        let caps: serde_json::Value = serde_json::from_str(&capabilities()).unwrap();
        // `transmit: false` is the claim that matters: no tool energises a
        // port by default. A live run is explicit — and published in
        // `live_modes`, where the platform decides.
        assert_eq!(caps["transmit"], false);
        let live = caps["live_modes"].as_array().unwrap();
        assert_eq!(live.len(), usize::from(cfg!(windows)));
        if cfg!(windows) {
            assert_eq!(live[0], "online");
        }
        assert_eq!(
            caps["capabilities"].as_array().unwrap().len(),
            crate::R1_CAPABILITIES.len()
        );
        // The measure-function list is published too: an agent branching on
        // it must see exactly what the build scripts, nothing more.
        assert_eq!(
            caps["functions"].as_array().unwrap().len(),
            crate::R1_FUNCTIONS.len()
        );
        assert!(d.text().contains("MCU.selfcheck"));
    }

    #[test]
    fn the_published_event_schema_is_the_one_the_tests_validate_against() {
        let v: serde_json::Value = serde_json::from_str(EVENT_SCHEMA).unwrap();
        // Both directions: a kind the schema publishes that the engine cannot
        // emit, and one it emits that no consumer would recognise.
        let published: Vec<String> = v["properties"]["kind"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        let emitted = bpic_domain::event::EventKind::all_tags();
        assert_eq!(published.len(), emitted.len(), "{published:?}");
        for tag in &emitted {
            assert!(published.iter().any(|k| k == tag), "unpublished kind {tag}");
        }
        assert_eq!(v["properties"]["schema_version"]["const"], 1);
    }

    #[test]
    fn every_outcome_maps_to_its_documented_exit_code() {
        assert_eq!(Report::new(vec![], Outcome::Ok).exit_code(), 0);
        assert_eq!(Report::new(vec![], Outcome::Diagnostics).exit_code(), 1);
        assert_eq!(Report::new(vec![], Outcome::Divergence(4)).exit_code(), 2);
        assert_eq!(Report::new(vec![], Outcome::Refused).exit_code(), 3);
    }

    /// A run request for the mode-gate tests: everything the gate inspects,
    /// pointed at a scratch directory. The recipe is never read when the mode
    /// refuses — that is the point of the gate landing before any I/O.
    fn mode_gate_req<'a>(
        recipe: &'a std::path::Path,
        journal: &'a std::path::Path,
        mode: &'a str,
        devices: Option<&'a std::path::Path>,
        step_mode: durable::StepMode<'a>,
    ) -> durable::RunRequest<'a> {
        durable::RunRequest {
            run_id: "R-GATE",
            mode,
            adapter: "cyg",
            devices,
            recipe,
            handler: None,
            ui: None,
            scenario: bpic_sim::Scenario::Ok,
            expected_sn: None,
            journal,
            buffered: true,
            uart_log: None,
            step_mode,
        }
    }

    #[test]
    fn an_unknown_mode_is_refused_before_anything_is_created() {
        let dir =
            std::env::temp_dir().join(format!("bpic-tools-mode-unknown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let recipe = dir.join("no-such-recipe.yaml");
        let journal = dir.join("never.jsonl");
        let req = mode_gate_req(&recipe, &journal, "live", None, durable::StepMode::Run);
        let err = run(req).unwrap_err();
        assert!(err.to_string().contains("unknown mode"), "{err}");
        assert!(!journal.exists(), "a refused run must not create a journal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_mode_request_is_refused_with_its_reason_before_anything_is_created() {
        // The device config decides how (and whether) the fixture is reached,
        // so it is read first on every platform: with no config there, the
        // refusal names the missing file — and creates nothing. A refused run
        // leaves no journal claiming it started.
        let dir =
            std::env::temp_dir().join(format!("bpic-tools-mode-online-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let recipe = dir.join("no-such-recipe.yaml");
        let journal = dir.join("never.jsonl");
        let devices = dir.join("mcu_devices.toml");
        let req =
            mode_gate_req(&recipe, &journal, "online", Some(&devices), durable::StepMode::Run);
        let err = run(req).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("mcu_devices.toml"), "{msg}");
        assert!(!journal.exists(), "a refused run must not create a journal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Off Windows the serial transport has no backend; the refusal must say
    /// so AND point at the LAN/IP alternative (audit F6: the transport is a
    /// config statement, not a platform dead end). Gated because on Windows
    /// the serial arm would open a real COM port — CI stays hardware-free.
    #[cfg(not(windows))]
    #[test]
    fn a_serial_live_request_off_windows_points_at_the_tcp_alternative() {
        let dir = std::env::temp_dir().join(format!(
            "bpic-tools-mode-serial-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let recipe = dir.join("no-such-recipe.yaml");
        let journal = dir.join("never.jsonl");
        let devices = dir.join("mcu_devices.toml");
        std::fs::write(
            &devices,
            "[[mcu]]\nlabel = \"WIB\"\nport = \"COM3\"\n",
        )
        .unwrap();
        let req =
            mode_gate_req(&recipe, &journal, "online", Some(&devices), durable::StepMode::Run);
        let err = run(req).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Windows UART backend"), "{msg}");
        assert!(msg.contains("transport = \"tcp\""), "the refusal offers the alternative: {msg}");
        assert!(!journal.exists(), "a refused run must not create a journal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn step_through_with_a_live_mode_is_refused() {
        // A paused run needs a terminal at the station; a live run has no
        // I/O to pause. Refused on every platform, before anything is created.
        let dir =
            std::env::temp_dir().join(format!("bpic-tools-mode-step-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let recipe = dir.join("no-such-recipe.yaml");
        let journal = dir.join("never.jsonl");
        let req = mode_gate_req(
            &recipe,
            &journal,
            "online",
            None,
            durable::StepMode::StepByStep {
                input: Box::new(std::io::Cursor::new(b"")),
                out: Box::new(std::io::sink()),
            },
        );
        let err = run(req).unwrap_err();
        assert!(err.to_string().contains("sim only"), "{err}");
        assert!(!journal.exists(), "a refused run must not create a journal");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
