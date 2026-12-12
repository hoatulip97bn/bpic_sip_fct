//! The durable side of a run (plan §6/§7): preflight, pinned manifest, and
//! journal appends with bounded trace accounting.
//!
//! Shared by the CLI and the integration tests, so the offline golden tests
//! exercise the same code path a station run takes — the duplication that let
//! the two drift apart is gone.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use bpic_domain::event::{EventBuilder, EventKind, RunEvent};
use bpic_domain::Result;
use bpic_sim::Scenario;
use bpic_station_io::manifest::{sha256_bytes, BundleRef, RuntimeManifest, StorageEvidence};
use bpic_station_io::storage::{
    check_storage_evidence, Eviction, OsProbe, StoragePolicy, TraceSpool,
};
use bpic_station_io::Journal;

use crate::{result, session, step, uart_log};

/// Manifest schema this engine writes; a reader rejects anything else (G1).
pub const RUNTIME_MANIFEST_SCHEMA: u32 = 1;

/// Placeholder trace budgets (bytes) until the signed station profile supplies
/// them (R0 input). Refusing a run is safe; inventing a factory number is not.
pub const TRACE_PER_RUN_CAP_BYTES: u64 = 8 * 1024 * 1024;
pub const TRACE_STATION_QUOTA_BYTES: u64 = 64 * 1024 * 1024;

/// Exit code the runbook promises for a storage preflight refusal (README,
/// "Durable run path"). Distinct from any other failure so a station
/// controller can tell "the mount is gone" from "the run was wrong".
pub const EXIT_PREFLIGHT_REFUSED: u8 = 3;
/// Every other failure.
pub const EXIT_FAILURE: u8 = 1;

/// A run that never started because durable storage could not be proven.
///
/// Wrapping (rather than flattening to a string) is what keeps the refusal
/// distinguishable for the CLI exit status and for whoever consumes the stderr.
#[derive(Debug)]
pub struct PreflightRefused(pub bpic_station_io::storage::StorageError);

impl std::fmt::Display for PreflightRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "preflight refused: {}", self.0)
    }
}

impl std::error::Error for PreflightRefused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The exit status the operator sees for a failed command.
///
/// A preflight refusal is only distinguishable because [`write_run`] boxes a
/// [`PreflightRefused`] instead of a plain string; keep that if this changes.
pub fn exit_code(err: &bpic_domain::Error) -> u8 {
    if err.downcast_ref::<PreflightRefused>().is_some() {
        EXIT_PREFLIGHT_REFUSED
    } else {
        EXIT_FAILURE
    }
}

/// What the caller needs to tell the operator about a finished run.
#[derive(Debug)]
pub struct RunReport {
    pub journal: PathBuf,
    pub manifest: PathBuf,
    /// The per-step UART log, when one was written.
    pub uart_log: Option<PathBuf>,
    /// What the run amounted to, derived from the events actually recorded.
    pub summary: result::RunSummary,
    pub durable: bool,
    pub sdk_version: String,
    pub topology: String,
    pub trace_used: u64,
    pub trace_quota: u64,
    pub state: bpic_runtime::State,
    /// The fixture link a live run used (`label (port @ baud)`); `None` for
    /// SIM runs. Evidence should say which fixture answered, not just that
    /// one did.
    pub fixture_link: Option<String>,
}

/// Pin a bundle by digest, so a later audit can tell what actually ran (G1).
pub fn bundle_ref(path: &Path) -> Result<BundleRef> {
    let bytes = std::fs::read(path)?;
    Ok(BundleRef {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        sha256: sha256_bytes(&bytes),
    })
}

pub fn bundle_ref_opt(path: Option<&Path>) -> Result<Option<BundleRef>> {
    path.map(bundle_ref).transpose()
}

/// G2/X1 preflight. Measured *before* the journal is created: a lost mount must
/// not be papered over by `mkdir -p`.
pub fn preflight(
    journal: &Path,
) -> std::result::Result<StorageEvidence, bpic_station_io::storage::StorageError> {
    check_storage_evidence(&OsProbe, journal, &StoragePolicy::default())
}

/// How the run treats step boundaries.
#[derive(Default)]
pub enum StepMode<'a> {
    /// Run every step without pausing. The ordinary case.
    #[default]
    Run,
    /// Pause before every step and wait for the operator (debug, sim only).
    ///
    /// The reader is where the instruction comes from and the writer where the
    /// prompt goes; both are injected so a test can drive a step-through session
    /// without a terminal. Nothing typed here reaches the station: the gate
    /// accepts only "continue" or "stop" and refuses anything else.
    StepByStep {
        input: Box<dyn BufRead + 'a>,
        out: Box<dyn Write + 'a>,
    },
}

/// Everything a run needs, so the entry point stays a short list of arguments.
pub struct RunRequest<'a> {
    pub run_id: &'a str,
    pub mode: &'a str,
    pub adapter: &'a str,
    /// The station device config (`mcu_devices.toml`) for `mode: "online"`.
    /// A live run must not guess which port is the fixture: `None` — or a
    /// config that declares no device — refuses the run with a reason.
    pub devices: Option<&'a Path>,
    pub recipe: &'a Path,
    pub handler: Option<&'a Path>,
    pub ui: Option<&'a Path>,
    pub scenario: Scenario,
    pub expected_sn: Option<&'a str>,
    pub journal: &'a Path,
    /// Buffered journaling is for sim/replay/tests only (G2).
    pub buffered: bool,
    /// Where to write the human-readable per-step UART log; derived from the
    /// journal path when `None` and `uart_log_default` is set.
    pub uart_log: Option<&'a Path>,
    /// Step-through debugging. Sim only: there is no live I/O to pause.
    pub step_mode: StepMode<'a>,
}

/// Run the identity session and record it durably.
///
/// Order matters and is not negotiable: preflight → manifest → events. A run
/// that cannot prove durable storage refuses to start (exit path is the
/// caller's), and a run that started has already pinned what it used.
pub fn write_run(req: RunRequest<'_>) -> Result<RunReport> {
    let RunRequest {
        run_id,
        mode,
        adapter,
        devices,
        recipe,
        handler,
        ui,
        scenario,
        expected_sn,
        journal: journal_path,
        buffered,
        uart_log,
        step_mode,
    } = req;

    // Mode dispatch. `online` runs the same recipe against the fixture
    // hardware; everything else is SIM. An unknown mode refuses here — a mode
    // this function does not know how to run never falls back to SIM
    // silently — and so does step-through with a live mode: a paused run
    // needs an operator at a terminal, and a live run has no I/O to pause.
    // All refusals land before anything is created: a refused run writes no
    // journal.
    if mode != "sim" && mode != "online" {
        return Err(format!(
            "unknown run mode '{mode}': this build runs 'sim', and 'online' on Windows"
        )
        .into());
    }
    let online = mode == "online";
    if online && matches!(step_mode, StepMode::StepByStep { .. }) {
        return Err("step-through is sim only: a live run has no I/O to pause".into());
    }

    // A live run opens its fixture port before anything is created, so a
    // platform, config or transport refusal lands like the other start
    // refusals: nothing is written, and nothing claims a run that never
    // started. The port is held for the whole run: one owner, opened once.
    let mut live_port: Option<Box<dyn bpic_hal::UartPort>> = None;
    let mut fixture_link: Option<String> = None;
    if online {
        let devices = match devices {
            Some(d) => d,
            None => {
                return Err(
                    "mode 'online' needs the station device config (mcu_devices.toml); none was given"
                        .into(),
                )
            }
        };
        let (port, entry) = crate::live::open_fixture_port(devices)?;
        // The link as the operator knows it: "WIB (COM3 @ 230400)" for a
        // serial fixture, "WIB-LAN (tcp://ip:port)" for a LAN one — the run
        // report must name the endpoint the bytes actually went to.
        fixture_link = Some(format!("{} ({})", entry.display_label(), entry.link_summary()));
        live_port = Some(port);
    }

    // The recipe is compiled once, here, and the digest is taken from the file as
    // shipped. Reading it twice — once to lint, once to run — is how a run could
    // end up executing something other than what was checked.
    let flow = session::load_recipe(recipe)?;
    let recipe_bundle = bundle_ref(recipe)?;

    let evidence = match preflight(journal_path) {
        Ok(e) => e,
        Err(e) => {
            // The refusal is a station fact: record it if the directory exists.
            record_storage_refusal(journal_path, run_id, &e.to_string());
            // Boxed as a typed refusal — `exit_code` dispatches on it (exit 3).
            return Err(bpic_domain::Error::from(PreflightRefused(e)));
        }
    };

    let mut uart = match uart_log {
        Some(p) => Some(uart_log::UartLog::create(p)?),
        None => None,
    };

    // G1: negotiate before anything is written that names an SDK version.
    let negotiated = session::negotiate_sdk()?;
    let sdk_version = negotiated.to_string();

    let journal = if buffered {
        Journal::open_buffered(journal_path)?
    } else {
        Journal::open_durable(journal_path)?
    };

    let manifest = RuntimeManifest {
        schema_version: RUNTIME_MANIFEST_SCHEMA,
        engine_version: env!("CARGO_PKG_VERSION").to_string(),
        sdk_version: sdk_version.clone(),
        mode: mode.to_string(),
        adapter: adapter.to_string(),
        recipe: recipe_bundle,
        handler_profile: bundle_ref_opt(handler)?,
        ui_profile: bundle_ref_opt(ui)?,
        journal: journal.path().to_path_buf(),
        // R0 station inventory is unsigned: never claim more than `unverified`.
        topology: "unverified".to_string(),
        storage: evidence,
    };
    let manifest_path = RuntimeManifest::path_for(journal.path());
    manifest.write(&manifest_path)?;

    // G9: bounded trace accounting for this run.
    let mut spool = TraceSpool::new(TRACE_PER_RUN_CAP_BYTES, TRACE_STATION_QUOTA_BYTES);
    spool.register(run_id);
    let mut ev = EventBuilder::new(run_id.to_string(), "A1");
    ev.with_sdk_version(sdk_version.clone());

    let requires_calibration = flow.steps.iter().any(|s| {
        matches!(s, bpic_flow::IrStep::Validate { rule_ref, .. } if *rule_ref == "calibration.required")
    });
    let mut recorded = Vec::new();
    let mut rec = RunRecording {
        journal: &journal,
        uart: uart.as_mut(),
        ev: &mut ev,
        spool: &mut spool,
        run_id,
        recorded: &mut recorded,
    };
    record(
        &mut rec,
        EventKind::RunStarted,
        serde_json::json!({
            "mode": mode,
            "adapter": adapter,
            "scenario": format!("{scenario:?}"),
            "expected_sn_bound": expected_sn.is_some(),
            "recipe": flow.id,
            "calibration_required": requires_calibration,
        }),
    )?;

    // The recipe runs *after* its own start is on disk. A run that is refused,
    // stopped at a debug gate, or dies half way through leaves a journal that
    // says so, rather than no evidence at all.
    let run = match step_mode {
        StepMode::Run => match live_port.as_mut() {
            // The port's presence *is* the mode: a live run runs the same
            // plan against hardware, a SIM run against the scripted fixture.
            // `&mut **port` reborrows the trait object out of the box —
            // `&mut Box<dyn UartPort>` does not coerce to `&mut dyn UartPort`
            // on its own.
            Some(port) => session::run_recipe_online(&flow, expected_sn, None, &mut **port),
            None => session::run_recipe(&flow, scenario, expected_sn, None),
        },
        StepMode::StepByStep { input, out } => {
            let mut gate = step::StepThroughGate::new(input, out);
            session::run_recipe(&flow, scenario, expected_sn, Some(&mut gate))
        }
    };
    let (events, state) = match run {
        Ok(pair) => pair,
        Err(e) => {
            record(
                &mut rec,
                EventKind::ErrorRaised,
                serde_json::json!({"error": e.to_string(), "stage": "flow"}),
            )?;
            if let Some(u) = uart {
                u.finish()?;
            }
            spool.ack(run_id);
            return Err(e);
        }
    };

    for e in &events {
        record(&mut rec, e.kind, e.payload.clone())?;
    }
    record(
        &mut rec,
        EventKind::RunFinished,
        serde_json::json!({"final_state": format!("{state:?}"), "adapter": adapter}),
    )?;

    let uart_path = match uart {
        Some(u) => {
            let path = u.path().to_path_buf();
            u.finish()?;
            Some(path)
        }
        None => None,
    };

    // The run is closed and its result durable: release its trace hold.
    spool.ack(run_id);
    let (trace_used, trace_quota) = spool.usage();
    let summary = result::summarise(&recorded);
    Ok(RunReport {
        journal: journal.path().to_path_buf(),
        manifest: manifest_path,
        uart_log: uart_path,
        summary,
        durable: journal.is_durable(),
        sdk_version,
        topology: manifest.topology,
        trace_used,
        trace_quota,
        state,
        fixture_link,
    })
}

/// Journal one event, mirror it into the UART log, and note the event back.
///
/// The mirror happens *after* the append: the log is a view, and a view that
/// claims a step the journal does not contain is worse than no log.
fn record(run: &mut RunRecording<'_>, kind: EventKind, payload: serde_json::Value) -> Result<()> {
    let RunRecording {
        journal,
        uart,
        ev,
        spool,
        run_id,
        recorded,
    } = run;
    let (event, notice) = append_charged_with_notice(journal, ev, spool, run_id, kind, payload)?;
    // The journal is written first; the log mirrors what is already on disk.
    if let Some(u) = uart {
        u.write_line(&uart_log::render_event(&event))?;
        // An eviction is recorded in the journal too; mirroring it keeps the log
        // and the journal agreeing about which bytes were lost.
        if let Some(n) = &notice {
            u.write_line(&uart_log::render_event(n))?;
        }
    }
    recorded.push(event);
    if let Some(n) = notice {
        recorded.push(n);
    }
    Ok(())
}

/// Everything a run journals through, bundled so the journal, its UART mirror,
/// the trace budget and the recorded copy cannot drift apart at a call site.
struct RunRecording<'a> {
    journal: &'a Journal,
    uart: Option<&'a mut uart_log::UartLog>,
    ev: &'a mut EventBuilder,
    spool: &'a mut TraceSpool,
    run_id: &'a str,
    recorded: &'a mut Vec<RunEvent>,
}

/// Charge an event against the run's trace budget, journaling the disposition
/// of any eviction (G9), then append it (journal-before-effect).
///
/// Dispositions and refusals are deliberately *not* charged: charging for the
/// record of a refusal is what turns a bounded spool into unbounded recursion.
pub fn append_charged(
    journal: &Journal,
    ev: &mut EventBuilder,
    spool: &mut TraceSpool,
    run_id: &str,
    kind: EventKind,
    payload: serde_json::Value,
) -> Result<RunEvent> {
    Ok(append_charged_with_notice(journal, ev, spool, run_id, kind, payload)?.0)
}

/// As [`append_charged`], but also hands back the eviction notice that was
/// journaled, so a caller mirroring the journal elsewhere can mirror it too.
pub fn append_charged_with_notice(
    journal: &Journal,
    ev: &mut EventBuilder,
    spool: &mut TraceSpool,
    run_id: &str,
    kind: EventKind,
    payload: serde_json::Value,
) -> Result<(RunEvent, Option<RunEvent>)> {
    let event = ev.event(0, kind, payload);
    let bytes = serde_json::to_string(&event)?.len() as u64;
    let disposition = match spool.append(run_id, bytes) {
        Ok(Eviction::EvictedOldest {
            run_id: victim,
            bytes: lost,
        }) => Some(ev.event(
            0,
            EventKind::TraceEvicted,
            serde_json::json!({"evicted_run": victim, "bytes_lost": lost,
                "reason": "station trace quota", "protected_runs_untouched": true}),
        )),
        Ok(Eviction::None) => None,
        Err(e) => {
            // Refuse, record, and stop the run: never drop trace silently.
            journal.append(&ev.event(
                0,
                EventKind::StorageRefused,
                serde_json::json!({"error": e.to_string(), "stage": "trace"}),
            ))?;
            return Err(format!("trace budget: {e}").into());
        }
    };
    journal.append(&event)?;
    if let Some(d) = &disposition {
        journal.append(d)?;
    }
    Ok((event, disposition))
}

/// Best-effort durable record of a preflight refusal (G2). The journal is only
/// touched when its directory already exists — logging must never create the
/// mount that failed to be found.
pub fn record_storage_refusal(journal: &Path, run_id: &str, error: &str) {
    let Some(parent) = journal.parent() else {
        return;
    };
    if !parent.is_dir() {
        return;
    }
    let mut ev = EventBuilder::new(run_id.to_string(), "A1");
    let event = ev.event(
        0,
        EventKind::StorageRefused,
        serde_json::json!({"error": error, "stage": "preflight"}),
    );
    let _ = Journal::open_durable(journal).and_then(|j| j.append(&event));
}
