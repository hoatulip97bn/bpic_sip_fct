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
    assert_eq!(
        kinds(&events),
        vec![
            "station_state",
            "command_tx",
            "command_rx",
            "measurement",
            "verdict"
        ]
    );
    assert_eq!(state, bpic_runtime::State::Preflight);
    let verdict = &events[4].payload;
    assert_eq!(verdict["verdict"], "pass");
}

#[test]
fn golden_wrong_fixture_goes_to_hold_then_safe_down() {
    let (events, state) =
        bpic::session::run_identity_session(Scenario::WrongFixture, Some("SIM-FIX-0001")).unwrap();
    assert_eq!(
        kinds(&events),
        vec![
            "station_state",
            "command_tx",
            "command_rx",
            "measurement",
            "verdict",
            "station_state",
            "safe_down"
        ]
    );
    assert_eq!(state, bpic_runtime::State::ResultDurable);
    assert_eq!(events[4].payload["verdict"], "fail");
    // The hold is recorded with its reason, not just a bare state change.
    assert_eq!(events[5].payload["reason"], "fixture identity mismatch");
}

#[test]
fn golden_missing_suffix_raises_error_and_holds() {
    let (events, state) =
        bpic::session::run_identity_session(Scenario::MissingSuffix, None).unwrap();
    assert_eq!(
        kinds(&events),
        vec![
            "station_state",
            "error_raised",
            "station_state",
            "safe_down"
        ]
    );
    assert_eq!(events[2].payload["reason"], "identity read failed");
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
        assert!(matches!(
            e.kind,
            EventKind::StationState
                | EventKind::CommandTx
                | EventKind::CommandRx
                | EventKind::Measurement
                | EventKind::Verdict
                | EventKind::ErrorRaised
                | EventKind::SafeDown
        ));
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
    let report = bpic::durable::write_run(&bpic::durable::RunRequest {
        run_id: "R-DUR",
        mode: "sim",
        adapter: "cyg",
        recipe: &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/recipes/fixture_identity.yaml"),
        handler: None,
        ui: None,
        scenario: Scenario::Ok,
        expected_sn: None,
        journal: &journal,
        buffered: false,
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
    assert_eq!(manifest.storage.probe, "statvfs");
    assert!(report.trace_used > 0, "trace bytes must be accounted");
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
    bpic::durable::write_run(&bpic::durable::RunRequest {
        run_id: "R-START",
        mode: "sim",
        adapter: "cyg",
        recipe: &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/recipes/fixture_identity.yaml"),
        handler: None,
        ui: None,
        scenario: Scenario::Ok,
        expected_sn: Some("SIM-FIX-0001"),
        journal: &journal,
        buffered: true,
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
