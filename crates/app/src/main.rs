//! One CLI entry point (plan §4). Offline surface: doctor, lint, run --mode
//! sim, replay, diff, ui-preview, ui-layout, handler-check. No live I/O paths
//! exist in this binary; production modes are added behind preflight in later
//! increments. The run itself lives in `durable`, shared with the tests.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use bpic_station_io::{dedupe, Journal};

#[derive(Parser)]
#[command(
    name = "bpic",
    version,
    about = "BPIC unified Rust station (R1 offline slice)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read-only station/profile sanity checks. Never energizes (plan §4).
    Doctor {
        /// Station profile: cyg | tt (adapter selection only; signed profile
        /// binding lands with station_io manifests)
        #[arg(long, default_value = "cyg")]
        profile: String,
        #[arg(long)]
        read_only: bool,
    },
    /// Lint a recipe against a profile's known capabilities.
    Lint {
        recipe: PathBuf,
        #[arg(long, default_value = "cyg")]
        profile: String,
    },
    /// Run a recipe in simulation. Deterministic journal, no device handles.
    Run {
        #[arg(long, default_value = "sim")]
        mode: String,
        #[arg(long, default_value = "cyg")]
        profile: String,
        #[arg(long, default_value = "ok")]
        scenario: String,
        /// Recipe file (identity flow family)
        #[arg(long)]
        recipe: PathBuf,
        /// Journal output path
        #[arg(long, default_value = "bpic-journal.jsonl")]
        journal: PathBuf,
        #[arg(long, default_value = "R-LOCAL")]
        run_id: String,
        /// Handler bundle to pin in the run manifest (G4 profile)
        #[arg(long)]
        handler: Option<PathBuf>,
        /// UI layout bundle to pin in the run manifest (G5 profile)
        #[arg(long)]
        ui: Option<PathBuf>,
        /// Offline debug only: append without fsync. Never use for a run whose
        /// result must survive a power cut (G2).
        #[arg(long)]
        buffered: bool,
    },
    /// Replay a journal: same parser, no transmission (plan §4).
    Replay { journal: PathBuf },
    /// First divergence between two journals (plan §4 diff, event-level).
    Diff { a: PathBuf, b: PathBuf },
    /// Resolve the deterministic UI layout for a terminal width (G5).
    UiLayout {
        profile: PathBuf,
        #[arg(long)]
        width: u16,
    },
    /// Render the operator view headlessly at a given size (X4). Same frame the
    /// terminal would draw; `--replay` derives it from a journal.
    UiPreview {
        /// UI layout profile (G5)
        profile: PathBuf,
        /// Journal to derive the view from (read-only)
        #[arg(long)]
        replay: Option<PathBuf>,
        #[arg(long, default_value_t = 80)]
        width: u16,
        #[arg(long, default_value_t = 24)]
        height: u16,
    },
    /// Validate an editable handler profile (G4); never talks to a handler.
    HandlerCheck { profile: PathBuf },
}

use bpic::{scenario_from, R1_CAPABILITIES};

fn main() {
    if let Err(e) = real_main() {
        eprintln!("error: {e}");
        // Exit codes are part of the operator contract, not an implementation
        // detail: a storage preflight refusal exits 3 (see `durable::exit_code`).
        std::process::exit(bpic::durable::exit_code(&e) as i32);
    }
}

fn real_main() -> bpic_domain::Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Doctor {
            profile,
            read_only: _,
        } => {
            println!("mode            : offline (R1 slice; no live I/O compiled in)");
            println!("adapter profile : {profile}");
            println!("known caps      : {:?}", R1_CAPABILITIES);
            println!("journal support : jsonl append + replay + dedupe");
            println!("NOTE: calibration/signature/topology checks require the");
            println!("      signed station manifest (R0 input) — not yet present.");
        }
        Cmd::Lint { recipe, profile: _ } => {
            let src = std::fs::read_to_string(&recipe)?;
            let recipes = bpic_flow::compile_yaml(&src)?;
            let mut bad = 0;
            for r in &recipes {
                for d in bpic_flow::lint(r, R1_CAPABILITIES) {
                    println!("error: {d}");
                    bad += 1;
                }
            }
            if bad > 0 {
                std::process::exit(1);
            }
            println!("ok: {} recipe(s), 0 diagnostics", recipes.len());
        }
        Cmd::Run {
            mode,
            profile,
            scenario,
            recipe,
            journal,
            run_id,
            handler,
            ui,
            buffered,
        } => {
            if mode != "sim" {
                return Err("only --mode sim exists in R1; no live modes are wired".into());
            }
            let scenario = scenario_from(&scenario)?;
            let recipe_path = recipe.clone();
            let src = std::fs::read_to_string(&recipe)?;
            let recipes = bpic_flow::compile_yaml(&src)?;
            let recipe = recipes
                .into_iter()
                .find(|r| r.id == "fixture.identity")
                .ok_or("recipe file must define 'fixture.identity'")?;
            if let Some(d) = bpic_flow::lint(&recipe, R1_CAPABILITIES).into_iter().next() {
                return Err(d.into());
            }

            // One durable path shared with the integration tests: preflight
            // (G2/X1), pinned manifest (G1/G7), journaled events under bounded
            // trace accounting (G9).
            let expected = std::env::var("BPIC_EXPECTED_FIXTURE_SN").ok();
            let report = bpic::durable::write_run(&bpic::durable::RunRequest {
                run_id: &run_id,
                mode: &mode,
                adapter: &profile,
                recipe: &recipe_path,
                handler: handler.as_deref(),
                ui: ui.as_deref(),
                scenario,
                expected_sn: expected.as_deref(),
                journal: &journal,
                buffered,
            })?;
            println!(
                "run {run_id} complete: journal at {}",
                report.journal.display()
            );
            println!(
                "manifest: {} (sdk {}, topology {})",
                report.manifest.display(),
                report.sdk_version,
                report.topology
            );
            println!(
                "journal durable: {} (fsync {})",
                report.durable,
                if report.durable {
                    "on"
                } else {
                    "OFF - replay/debug only"
                }
            );
            println!(
                "trace spool: {}/{} bytes accounted",
                report.trace_used, report.trace_quota
            );
            println!("final state: {:?}", report.state);
        }
        Cmd::Replay { journal } => {
            let j = Journal::open_buffered(journal)?;
            let events = dedupe(j.replay()?)?;
            for e in &events {
                println!(
                    "{} site={} {} {}",
                    e.event_id,
                    e.site,
                    e.kind_tag(),
                    serde_json::to_string(&e.payload)?
                );
            }
            println!("-- {} events", events.len());
        }
        Cmd::UiLayout { profile, width } => {
            let src = std::fs::read_to_string(&profile)?;
            let p = bpic_ui_profile::UiProfile::from_toml_str(&src)?;
            let layout = p.layout_for(width);
            println!("width {} : fits_minimum={}", width, layout.fits_minimum);
            println!("visible: {}", layout.visible.join(", "));
            if !layout.hidden.is_empty() {
                println!("details: {}", layout.hidden.join(", "));
            }
            if !layout.fits_minimum {
                println!("NOTE: below minimum supported layout — operator view shows the minimal safety/resize screen (plan §4)");
            }
        }
        Cmd::UiPreview {
            profile,
            replay,
            width,
            height,
        } => {
            let src = std::fs::read_to_string(&profile)?;
            let p = bpic_ui_profile::UiProfile::from_toml_str(&src)?;
            // Derived from the journal when given; otherwise an empty view.
            // Nothing here energizes or transmits (plan §4).
            let view = match replay {
                Some(path) => {
                    let events = dedupe(Journal::open_buffered(path)?.replay()?)?;
                    bpic_ui::view::from_events(&events)
                }
                None => bpic_ui::RunView::default(),
            };
            for line in bpic_ui::render_lines(&view, &p, width, height) {
                println!("{line}");
            }
        }
        Cmd::HandlerCheck { profile } => {
            let src = std::fs::read_to_string(&profile)?;
            let p = bpic_handler::profile::HandlerProfile::from_toml_str(&src)?;
            println!("profile {} (model {}) OK", p.name, p.model);
            println!(
                "checksum algo : {:?} (reviewed set only — G4)",
                p.checksum.algo
            );
            println!("field order   : {:?}", p.field_order.order);
            println!("delimiter     : {:?}, end {:?}", p.delimiter, p.request_end);
            // X3: the profile's own claim, never inferred from its contents.
            match p.contract_status {
                bpic_handler::profile::ContractStatus::Illustrative => {
                    println!("contract status : ILLUSTRATIVE - encode_live() will refuse");
                    println!("                    (X3: direction, byte samples, firmware and");
                    println!("                    timing bounds still owed by TDE/Automation)");
                }
                bpic_handler::profile::ContractStatus::Verified => {
                    println!("contract status : VERIFIED (live encode permitted)");
                }
            }
        }
        Cmd::Diff { a, b } => {
            let ea = dedupe(Journal::open_buffered(a)?.replay()?)?;
            let eb = dedupe(Journal::open_buffered(b)?.replay()?)?;
            for i in 0..ea.len().max(eb.len()) {
                match (&ea.get(i), &eb.get(i)) {
                    (Some(x), Some(y)) if x.kind == y.kind && x.payload == y.payload => {}
                    (Some(x), Some(y)) => {
                        println!("divergence at event {i}:");
                        println!(
                            "  a: {} {} {}",
                            x.event_id,
                            x.kind_tag(),
                            serde_json::to_string(&x.payload)?
                        );
                        println!(
                            "  b: {} {} {}",
                            y.event_id,
                            y.kind_tag(),
                            serde_json::to_string(&y.payload)?
                        );
                        std::process::exit(2);
                    }
                    (Some(x), None) => {
                        println!(
                            "divergence at event {i}: only in a ({} {})",
                            x.event_id,
                            x.kind_tag()
                        );
                        std::process::exit(2);
                    }
                    (None, Some(y)) => {
                        println!(
                            "divergence at event {i}: only in b ({} {})",
                            y.event_id,
                            y.kind_tag()
                        );
                        std::process::exit(2);
                    }
                    (None, None) => break,
                }
            }
            println!("identical event streams");
        }
    }
    Ok(())
}
