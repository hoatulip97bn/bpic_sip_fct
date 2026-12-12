//! Offline golden tests (plan §7): deterministic journal comparison across
//! scenarios, schema conformance, dedupe, and diff exit behavior.
//! No live I/O; CI-safe.

use std::path::Path;

use bpic_domain::event::{EventBuilder, EventKind};
use bpic_sim::Scenario;

fn kinds(events: &[bpic_domain::event::RunEvent]) -> Vec<&'static str> {
    events.iter().map(|e| e.kind_tag()).collect()
}

#[test]
fn golden_ok_path_event_sequence() {
    let (events, state) =
        bpic::session::run_identity_session(Scenario::Ok, Some("SIM-FIX-0001")).unwrap();
    // Every recipe step is bracketed, and the bracket carries the step's own
    // name and position: an event stream with no step identity cannot say which
    // step a measurement belonged to.
    assert_eq!(
        kinds(&events),
        vec![
            "station_state",
            "step_begin",
            "command_tx",
            "command_rx",
            "measurement",
            "step_end",
            "step_begin",
            "verdict",
            "step_end"
        ]
    );
    assert_eq!(state, bpic_runtime::State::Preflight);
    let verdict = &events[7].payload;
    assert_eq!(verdict["verdict"], "pass");
    assert_eq!(events[1].payload["step"], "fixture_sn");
    assert_eq!(events[1].payload["step_index"], 0);
    assert_eq!(events[6].payload["step_index"], 1);
}

#[test]
fn golden_wrong_fixture_goes_to_hold_then_safe_down() {
    let (events, state) =
        bpic::session::run_identity_session(Scenario::WrongFixture, Some("SIM-FIX-0001")).unwrap();
    assert_eq!(
        kinds(&events),
        vec![
            "station_state",
            "step_begin",
            "command_tx",
            "command_rx",
            "measurement",
            "step_end",
            "step_begin",
            "verdict",
            "step_end",
            "station_state",
            "safe_down"
        ]
    );
    assert_eq!(state, bpic_runtime::State::ResultDurable);
    assert_eq!(events[7].payload["verdict"], "fail");
    assert_eq!(
        events[8].payload["outcome"], "fail",
        "the step boundary records that it did not pass"
    );
    // The hold is recorded with its reason, not just a bare state change.
    let hold = events[9].payload["reason"].as_str().unwrap();
    assert!(
        hold.contains("SIM-WRONG-9999"),
        "the hold quotes the evidence: {hold}"
    );
    assert!(hold.contains("step 1"), "the hold names the step: {hold}");
}

#[test]
fn golden_missing_suffix_raises_error_and_holds() {
    let (events, state) =
        bpic::session::run_identity_session(Scenario::MissingSuffix, None).unwrap();
    // A failing identity read is still bracketed by its step: the run stopped
    // *inside* a step, and that is exactly what an operator needs to know.
    assert_eq!(
        kinds(&events),
        vec![
            "station_state",
            "step_begin",
            "command_tx",
            "error_raised",
            "step_end",
            "station_state",
            "safe_down"
        ]
    );
    assert!(
        events[3].payload["error"]
            .as_str()
            .unwrap()
            .contains("no completion"),
        "{:?}",
        events[3]
    );
    // "refused", not "fail": nothing was measured, so no number may be reported.
    assert_eq!(events[4].payload["outcome"], "refused");
    assert_eq!(state, bpic_runtime::State::ResultDurable);
}

#[test]
fn golden_partial_frame_recovers() {
    let (events, _) =
        bpic::session::run_identity_session(Scenario::PartialFrame, Some("SIM-FIX-0001")).unwrap();
    assert!(kinds(&events).contains(&"measurement"));
}

#[test]
fn golden_events_serialize_to_valid_envelopes() {
    let (events, _) = bpic::session::run_identity_session(Scenario::Ok, None).unwrap();
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../schemas/event.schema.json")).unwrap();
    let required = schema["required"].as_array().unwrap();
    for e in &events {
        let v = serde_json::to_value(e).unwrap();
        for field in required {
            assert!(
                v.get(field.as_str().unwrap()).is_some(),
                "missing {field} in {v}"
            );
        }
        assert_eq!(v["schema_version"], 1);
        // Checked against the schema's own enum rather than a hand-kept list:
        // a new kind cannot appear in a journal without the schema knowing it.
        let tags = schema["properties"]["kind"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert!(
            tags.contains(&e.kind_tag().to_string()),
            "kind {} is not in the published schema",
            e.kind_tag()
        );
    }
}

#[test]
fn journal_write_dedupe_replay_cycle() {
    let dir = std::env::temp_dir().join(format!("bpic-golden-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("j.jsonl");
    let journal = bpic_station_io::Journal::open_durable(&path).unwrap();
    assert!(
        journal.is_durable(),
        "station journals are durable by default (G2)"
    );
    let (events, _) = bpic::session::run_identity_session(Scenario::Ok, None).unwrap();
    for e in &events {
        journal.append(e).unwrap();
    }
    // Simulate a duplicated append (crash/retry): same idempotency key.
    journal.append(&events[3]).unwrap();

    // The same retry through the run's own trace accounting (G9): the second
    // charge must be recognizable as a duplicate, not as new work.
    let mut ev = EventBuilder::new("R-GOLDEN", "A1");
    let mut spool = bpic_station_io::storage::TraceSpool::new(
        bpic::durable::TRACE_PER_RUN_CAP_BYTES,
        bpic::durable::TRACE_STATION_QUOTA_BYTES,
    );
    spool.register("R-GOLDEN");
    let payload = serde_json::json!({"key": "fixture.identity", "value": "SIM-FIX-0001"});
    bpic::durable::append_charged(
        &journal,
        &mut ev,
        &mut spool,
        "R-GOLDEN",
        EventKind::Measurement,
        payload.clone(),
    )
    .unwrap();
    bpic::durable::append_charged(
        &journal,
        &mut ev,
        &mut spool,
        "R-GOLDEN",
        EventKind::Measurement,
        payload,
    )
    .unwrap();

    let replayed = bpic_station_io::Journal::open_buffered(&path)
        .unwrap()
        .replay()
        .unwrap();
    assert_eq!(
        replayed.len(),
        events.len() + 3,
        "raw file keeps every line"
    );
    let deduped = bpic_station_io::dedupe(replayed).unwrap();
    assert_eq!(
        deduped.len(),
        events.len() + 1,
        "dedupe collapses both retries"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn durable_run_writes_manifest_preflight_and_trace_accounting() {
    // The CLI path, exercised end to end: manifest pinned, journal durable,
    // and trace bytes accounted rather than assumed.
    let dir = std::env::temp_dir().join(format!("bpic-durable-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("run.jsonl");
    let uart_log = dir.join("run.jsonl.uart.log");
    let report = bpic::durable::write_run(bpic::durable::RunRequest {
        run_id: "R-DUR",
        mode: "sim",
        adapter: "cyg",
        devices: None,
        recipe: &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/recipes/fixture_identity.yaml"),
        handler: None,
        ui: None,
        scenario: Scenario::Ok,
        expected_sn: None,
        journal: &journal,
        buffered: false,
        uart_log: Some(&uart_log),
        step_mode: bpic::durable::StepMode::Run,
    })
    .unwrap();
    assert!(report.durable);
    let manifest = bpic_station_io::manifest::RuntimeManifest::read(&report.manifest).unwrap();
    assert_eq!(
        manifest.schema_version,
        bpic::durable::RUNTIME_MANIFEST_SCHEMA
    );
    assert_eq!(manifest.mode, "sim");
    assert_eq!(
        manifest.topology, "unverified",
        "topology is never claimed verified"
    );
    assert!(!manifest.recipe.sha256.is_empty());
    // The evidence names the API that answered: the platform's own probe,
    // so the same run means the same thing on every station OS.
    #[cfg(windows)]
    assert_eq!(manifest.storage.probe, "GetDiskFreeSpaceExW");
    #[cfg(unix)]
    assert_eq!(manifest.storage.probe, "statvfs");
    assert!(report.trace_used > 0, "trace bytes must be accounted");
    assert!(report.summary.is_pass(), "{:?}", report.summary.render());
    let log = std::fs::read_to_string(&uart_log).unwrap();
    assert!(log.contains("step 0:"), "the log must name the step: {log}");
    assert!(log.contains("TX "), "the log must carry the command: {log}");
    let events = bpic_station_io::dedupe(
        bpic_station_io::Journal::open_buffered(&report.journal)
            .unwrap()
            .replay()
            .unwrap(),
    )
    .unwrap();
    assert!(events.iter().any(|e| e.kind_tag() == "run_finished"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn run_started_is_journaled_before_any_effect_it_causes() {
    // A run that died before its first station event still has to leave the
    // record that it began: `run_started` is the first line of every journal,
    // and it must not carry a DUT identity the run has not read yet.
    let dir = std::env::temp_dir().join(format!("bpic-run-started-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("run.jsonl");
    bpic::durable::write_run(bpic::durable::RunRequest {
        run_id: "R-START",
        mode: "sim",
        adapter: "cyg",
        devices: None,
        recipe: &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/recipes/fixture_identity.yaml"),
        handler: None,
        ui: None,
        scenario: Scenario::Ok,
        expected_sn: Some("SIM-FIX-0001"),
        journal: &journal,
        buffered: true,
        uart_log: None,
        step_mode: bpic::durable::StepMode::Run,
    })
    .unwrap();

    let events = bpic_station_io::dedupe(
        bpic_station_io::Journal::open_buffered(&journal)
            .unwrap()
            .replay()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(events[0].kind_tag(), "run_started", "{:#?}", events[0]);
    assert_eq!(events[0].run_id, "R-START");
    assert_eq!(events[0].payload["mode"], "sim");
    assert_eq!(events[0].payload["expected_sn_bound"], true);

    // The identity is not in the opening record, only in the ones after it.
    let opening = serde_json::to_string(&events[0].payload).unwrap();
    assert!(!opening.contains("SIM-FIX-0001"), "{opening}");
    assert!(
        events
            .iter()
            .skip(1)
            .any(|e| serde_json::to_string(&e.payload)
                .unwrap()
                .contains("SIM-FIX-0001")),
        "the identity must still be recorded once read"
    );

    // Every kind the journal now contains is a kind the schema publishes.
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../schemas/event.schema.json")).unwrap();
    let published = schema["properties"]["kind"]["enum"].as_array().unwrap();
    for e in &events {
        assert!(
            published.iter().any(|k| k == e.kind_tag()),
            "{} is not in the published schema",
            e.kind_tag()
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn preflight_refuses_before_touching_the_journal() {
    // G2/X1: a missing mount is refused, and the refusal never mkdirs it.
    let missing =
        std::env::temp_dir().join(format!("bpic-absent-{}/run.jsonl", std::process::id()));
    let err = bpic::durable::preflight(&missing).unwrap_err();
    assert!(
        matches!(err, bpic_station_io::storage::StorageError::Unusable { .. }),
        "{err}"
    );
    assert!(!missing.exists(), "preflight must not create the mount");
}
