//! Headless identity session shared by CLI run and integration tests.

use bpic_domain::event::{EventBuilder, EventKind};
use bpic_domain::Result;
use bpic_hal::IdentitySource;
use bpic_plugin_host::{negotiate, SdkVersion, SupportedRange};
use bpic_runtime::{State, StationStateMachine};
use bpic_sim::{Scenario, SimCygSession};

fn engine_sdk_range() -> SupportedRange {
    SupportedRange {
        min: SdkVersion::new(1, 0),
        max: SdkVersion::new(1, 0),
    }
}

fn sim_worker_sdk() -> SdkVersion {
    SdkVersion::new(1, 0)
}

/// Run the identity flow headlessly and return journal events
/// (plan §6 first engineering increment, automated).
pub fn run_identity_session(
    scenario: Scenario,
    expected_sn: Option<&str>,
) -> Result<(Vec<bpic_domain::event::RunEvent>, State)> {
    // G1: negotiate the SDK range BEFORE any production event is accepted.
    let negotiated = negotiate(&engine_sdk_range(), &sim_worker_sdk())?;
    let mut sm = StationStateMachine::new();
    sm.transition(State::Identify)?;
    let mut sim = SimCygSession::new(scenario);
    let mut ev = EventBuilder::new("R-TEST", "A1");
    ev.with_sdk_version(negotiated.to_string());
    let mut events = Vec::new();

    events.push(ev.event(
        0,
        EventKind::StationState,
        serde_json::json!({"state": format!("{:?}", sm.state())}),
    ));
    match sim.fixture_identity() {
        Ok(id) => {
            events.push(ev.event(
                0,
                EventKind::CommandTx,
                serde_json::json!({"cmd": "FIXTURE_SN"}),
            ));
            events.push(ev.event(
                0,
                EventKind::CommandRx,
                serde_json::json!({"raw": id.raw_response}),
            ));
            events.push(ev.event(
                0,
                EventKind::Measurement,
                serde_json::json!({"key": "fixture.identity", "value": id.serial,
                    "firmware": id.firmware}),
            ));
            let ok = expected_sn.is_none_or(|e| e == id.serial);
            events.push(ev.event(
                0,
                EventKind::Verdict,
                serde_json::json!({"key": "fixture.identity",
                    "verdict": if ok { "pass" } else { "fail" },
                    "expected": expected_sn, "actual": id.serial}),
            ));
            if ok {
                sm.transition(State::Preflight)?;
            } else {
                sm.transition(State::Hold)?;
                events.push(ev.event(
                    0,
                    EventKind::StationState,
                    serde_json::json!({"state": format!("{:?}", sm.state()),
                        "reason": "fixture identity mismatch"}),
                ));
            }
        }
        Err(e) => {
            events.push(ev.event(
                0,
                EventKind::ErrorRaised,
                serde_json::json!({"error": e.to_string()}),
            ));
            sm.transition(State::Hold)?;
            events.push(ev.event(
                0,
                EventKind::StationState,
                serde_json::json!({"state": format!("{:?}", sm.state()),
                    "reason": "identity read failed"}),
            ));
        }
    }
    if sm.state() == State::Hold {
        sm.transition(State::SafeDown)?;
        events.push(ev.event(0, EventKind::SafeDown, serde_json::json!({})));
        sm.transition(State::ResultDurable)?;
    }
    Ok((events, sm.state()))
}
