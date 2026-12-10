//! The durable side of a run (plan §6/§7): preflight, pinned manifest, and
//! journal appends with bounded trace accounting.
//!
//! Shared by the CLI and the integration tests, so the offline golden tests
//! exercise the same code path a station run takes — the duplication that let
//! the two drift apart is gone.

use std::path::{Path, PathBuf};

use bpic_domain::event::{EventBuilder, EventKind};
use bpic_domain::Result;
use bpic_sim::Scenario;
use bpic_station_io::manifest::{sha256_bytes, BundleRef, RuntimeManifest, StorageEvidence};
use bpic_station_io::storage::{
    check_storage_evidence, Eviction, OsProbe, StoragePolicy, TraceSpool,
};
use bpic_station_io::Journal;

use crate::session;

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
    pub durable: bool,
    pub sdk_version: String,
    pub topology: String,
    pub trace_used: u64,
    pub trace_quota: u64,
    pub state: bpic_runtime::State,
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

/// Everything a run needs, so the entry point stays a short list of arguments.
pub struct RunRequest<'a> {
    pub run_id: &'a str,
    pub mode: &'a str,
    pub adapter: &'a str,
    pub recipe: &'a Path,
    pub handler: Option<&'a Path>,
    pub ui: Option<&'a Path>,
    pub scenario: Scenario,
    pub expected_sn: Option<&'a str>,
    pub journal: &'a Path,
    /// Buffered journaling is for sim/replay/tests only (G2).
    pub buffered: bool,
}

/// Run the identity session and record it durably.
///
/// Order matters and is not negotiable: preflight → manifest → events. A run
/// that cannot prove durable storage refuses to start (exit path is the
/// caller's), and a run that started has already pinned what it used.
pub fn write_run(req: &RunRequest<'_>) -> Result<RunReport> {
    let RunRequest {
        run_id,
        mode,
        adapter,
        recipe,
        handler,
        ui,
        scenario,
        expected_sn,
        journal: journal_path,
        buffered,
    } = req;
    // Digest the file as shipped, before it is compiled into IR (G1).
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

    let (events, state) = session::run_identity_session(*scenario, *expected_sn)?;
    let sdk_version = events
        .first()
        .and_then(|e| e.sdk_version.clone())
        .unwrap_or_else(|| "unknown".to_string());

    let journal = if *buffered {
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
        handler_profile: bundle_ref_opt(*handler)?,
        ui_profile: bundle_ref_opt(*ui)?,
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

    // Journal-before-effect: the run is recorded as *started* before anything it
    // causes happens. Without this record a run that died before its first
    // station event would leave no evidence that it ever began — which is the
    // one fact an audit needs durable first. Charged like any other event.
    //
    // The fixture serial is deliberately absent: this event precedes the identity
    // read, and a DUT id must not appear in a record that exists before it is
    // known (the UI masks it for the same reason).
    append_charged(
        &journal,
        &mut ev,
        &mut spool,
        run_id,
        EventKind::RunStarted,
        serde_json::json!({
            "mode": mode,
            "adapter": adapter,
            "scenario": format!("{scenario:?}"),
            "expected_sn_bound": expected_sn.is_some(),
        }),
    )?;

    for e in &events {
        append_charged(
            &journal,
            &mut ev,
            &mut spool,
            run_id,
            e.kind,
            e.payload.clone(),
        )?;
    }
    append_charged(
        &journal,
        &mut ev,
        &mut spool,
        run_id,
        EventKind::RunFinished,
        serde_json::json!({"final_state": format!("{state:?}"), "adapter": adapter}),
    )?;

    // The run is closed and its result durable: release its trace hold.
    spool.ack(run_id);
    let (trace_used, trace_quota) = spool.usage();
    Ok(RunReport {
        journal: journal.path().to_path_buf(),
        manifest: manifest_path,
        durable: journal.is_durable(),
        sdk_version,
        topology: manifest.topology,
        trace_used,
        trace_quota,
        state,
    })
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
) -> Result<()> {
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
    if let Some(d) = disposition {
        journal.append(&d)?;
    }
    Ok(())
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
