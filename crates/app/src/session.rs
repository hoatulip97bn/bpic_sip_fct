//! Headless run session shared by the CLI, the MCP tools and the tests.
//!
//! The session owns the *station lifecycle* (identify → preflight/hold →
//! safe-down → result durable) and delegates the *work* to [`crate::step`], the
//! executor that turns a compiled recipe into journaled steps. Keeping the two
//! apart is what makes a recipe more than a lint target: the steps a run
//! performs are the steps the recipe says, in the recipe's order, with the
//! recipe's own names in the journal.

use bpic_domain::event::EventKind;
use bpic_domain::Result;
use bpic_flow::IrRecipe;
use bpic_runtime::{State, StationStateMachine};
use bpic_sim::{Scenario, SimCygSession};

use crate::step::{self, EventSink, FlowResult, StepGate, StepPlan};

fn engine_sdk_range() -> bpic_plugin_host::SupportedRange {
    bpic_plugin_host::SupportedRange {
        min: bpic_plugin_host::SdkVersion::new(1, 0),
        max: bpic_plugin_host::SdkVersion::new(1, 0),
    }
}

fn sim_worker_sdk() -> bpic_plugin_host::SdkVersion {
    bpic_plugin_host::SdkVersion::new(1, 0)
}

/// Run a compiled recipe headlessly and return the journal events plus the
/// state the station ended in.
///
/// `gate` may stop the run between steps (the step-through debug gate); it is
/// `None` for an ordinary run.
pub fn run_recipe(
    recipe: &IrRecipe,
    scenario: Scenario,
    expected_sn: Option<&str>,
    gate: Option<&mut dyn StepGate>,
) -> Result<(Vec<bpic_domain::event::RunEvent>, State)> {
    let mut backend = step::SimBackend {
        session: SimCygSession::new(scenario),
        expected_sn,
    };
    run_with_backend(recipe, gate, &mut backend)
}

/// Like [`run_recipe`], but the recipe runs against real hardware: the
/// backend is bound to an opened fixture port instead of the scripted one.
///
/// The lifecycle is identical because the backend is the only thing that
/// differs — the same station facts (negotiate → Identify → execute →
/// disposition) and the same journal shape. That parity is what
/// [`crate::live`] pins: a bench run and a CI run of the same recipe mean the
/// same thing.
pub fn run_recipe_online(
    recipe: &IrRecipe,
    expected_sn: Option<&str>,
    gate: Option<&mut dyn StepGate>,
    port: &mut dyn bpic_hal::UartPort,
) -> Result<(Vec<bpic_domain::event::RunEvent>, State)> {
    let mut backend = crate::live::LiveBackend::new(port, expected_sn);
    run_with_backend(recipe, gate, &mut backend)
}

/// The run lifecycle every transport shares: G1 negotiation before any
/// production event, the station in Identify before any step runs, the
/// recipe executed against the given backend, and the outcome applied to the
/// state machine. The backend is the only difference between SIM and
/// hardware, so the lifecycle is written once. The backend carries the
/// expected serial, so this function does not.
fn run_with_backend(
    recipe: &IrRecipe,
    gate: Option<&mut dyn StepGate>,
    backend: &mut dyn step::StepBackend,
) -> Result<(Vec<bpic_domain::event::RunEvent>, State)> {
    // G1: negotiate the SDK range BEFORE any production event is accepted.
    let negotiated = negotiate_sdk()?;
    let mut sm = StationStateMachine::new();
    sm.transition(State::Identify)?;

    let mut sink = EventSink::new("R-TEST", "A1");
    sink.with_sdk_version(negotiated.to_string());

    // The station is in Identify before any recipe step runs: the state change
    // is a fact about the station, not about a step.
    sink.emit(
        0,
        EventKind::StationState,
        serde_json::json!({"state": format!("{:?}", sm.state())}),
    )?;

    let plan = StepPlan::new(recipe);
    let result = step::execute(&plan, backend, &mut sink, gate)?;

    apply_outcome(&mut sm, &mut sink, &result)?;
    Ok((sink.events().to_vec(), sm.state()))
}

/// G1 negotiation, isolated so the failure mode has one home.
///
/// Public because the run manifest pins the negotiated version *before* any
/// event exists: the manifest is written first, and it must not invent the value.
pub fn negotiate_sdk() -> Result<bpic_plugin_host::SdkVersion> {
    bpic_plugin_host::negotiate(&engine_sdk_range(), &sim_worker_sdk())
        .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.to_string().into() })
}

/// Like [`run_recipe`], but for a live console: the run is stamped with the
/// caller's `run_id`/`attempt_id`/`site`, and every event is mirrored to `tx`
/// as it is recorded. The journal content rules are identical — the stream is
/// an additive tap, never a second source of truth.
// Eight parameters, but they are the run's whole contract: the plan, the
// scenario, the expected identity, the run stamp, the event tap, and the
// cancellation handle. Bundling any of them into a struct would hide a fact
// the caller must supply explicitly.
#[allow(clippy::too_many_arguments)]
pub fn run_recipe_live(
    recipe: &IrRecipe,
    scenario: Scenario,
    expected_sn: Option<&str>,
    run_id: &str,
    attempt_id: &str,
    site: u16,
    tx: std::sync::mpsc::Sender<bpic_domain::event::RunEvent>,
    cancel: &step::AbortToken,
) -> Result<(Vec<bpic_domain::event::RunEvent>, State)> {
    let negotiated = negotiate_sdk()?;
    let mut sm = StationStateMachine::new();
    sm.transition(State::Identify)?;

    let mut sink = EventSink::new(run_id, attempt_id);
    sink.with_sdk_version(negotiated.to_string());
    sink.with_site(site);
    sink.with_stream(tx);

    // The run boundary is a station fact too: a console summary (and `result`)
    // keys off started/finished, so the live session records them as well.
    sink.emit(
        site,
        EventKind::RunStarted,
        serde_json::json!({"mode": "sim", "adapter": "cyg", "scenario": format!("{:?}", scenario)}),
    )?;

    sink.emit(
        site,
        EventKind::StationState,
        serde_json::json!({"state": format!("{:?}", sm.state())}),
    )?;

    let plan = StepPlan::new(recipe);
    let mut backend = step::SimBackend {
        session: SimCygSession::new(scenario),
        expected_sn,
    };
    let mut abort_gate = step::AbortGate::new(cancel.clone());
    let result = step::execute(&plan, &mut backend, &mut sink, Some(&mut abort_gate))?;

    // An operator abort is its own disposition, not a flow failure: the station
    // goes to Abort (the state machine's explicit branch), safes down, and the
    // journal names the operator as the reason. It must never read as a quiet
    // pass, nor be folded into a fault hold that implies something broke.
    if cancel.is_cancelled() {
        sm.transition(State::Abort)?;
        sink.emit(
            site,
            EventKind::StationState,
            serde_json::json!({"state": format!("{:?}", sm.state()), "reason": "aborted by operator"}),
        )?;
        sm.transition(State::SafeDown)?;
        sink.emit(site, EventKind::SafeDown, serde_json::json!({}))?;
        sm.transition(State::ResultDurable)?;
        sink.emit(
            site,
            EventKind::RunFinished,
            serde_json::json!({"final_state": format!("{:?}", sm.state()), "aborted": true}),
        )?;
        return Ok((sink.events().to_vec(), sm.state()));
    }

    // Same disposition rules as the headless run; the state events carry the
    // site stamp too, so a console can colour each site by its own outcome.
    if result.all_passed() {
        sm.transition(State::Preflight)?;
        sink.emit(
            site,
            EventKind::StationState,
            serde_json::json!({"state": format!("{:?}", sm.state())}),
        )?;
        sink.emit(
            site,
            EventKind::RunFinished,
            serde_json::json!({"final_state": format!("{:?}", sm.state())}),
        )?;
        return Ok((sink.events().to_vec(), sm.state()));
    }
    let reason = match &result.stopped_at {
        Some((step, outcome)) => format!(
            "step {} ({}) {}: {}",
            step.index,
            step.name,
            outcome.tag(),
            outcome.reason().unwrap_or("no reason given")
        ),
        None => match result.first_failure() {
            Some(r) => r.to_string(),
            None => "flow did not pass".to_string(),
        },
    };
    sm.transition(State::Hold)?;
    sink.emit(
        site,
        EventKind::StationState,
        serde_json::json!({"state": format!("{:?}", sm.state()), "reason": reason}),
    )?;
    if sm.state() == State::Hold {
        sm.transition(State::SafeDown)?;
        sink.emit(site, EventKind::SafeDown, serde_json::json!({}))?;
        sm.transition(State::ResultDurable)?;
    }
    sink.emit(
        site,
        EventKind::RunFinished,
        serde_json::json!({"final_state": format!("{:?}", sm.state())}),
    )?;
    Ok((sink.events().to_vec(), sm.state()))
}

/// Move the station to the state the flow earned, recording why.
///
/// A run that stopped is a hold, never a quiet pass: the station goes to Hold,
/// says why, and is safed down. That is the same disposition the identity
/// mismatch always had — the executor just decides it from the flow now.
fn apply_outcome(
    sm: &mut StationStateMachine,
    sink: &mut EventSink,
    result: &FlowResult,
) -> Result<()> {
    if result.all_passed() {
        sm.transition(State::Preflight)?;
        return Ok(());
    }
    let reason = match &result.stopped_at {
        Some((step, outcome)) => format!(
            "step {} ({}) {}: {}",
            step.index,
            step.name,
            outcome.tag(),
            outcome.reason().unwrap_or("no reason given")
        ),
        None => match result.first_failure() {
            Some(r) => r.to_string(),
            None => "flow did not pass".to_string(),
        },
    };
    sm.transition(State::Hold)?;
    sink.emit(
        0,
        EventKind::StationState,
        serde_json::json!({"state": format!("{:?}", sm.state()), "reason": reason}),
    )?;
    if sm.state() == State::Hold {
        sm.transition(State::SafeDown)?;
        sink.emit(0, EventKind::SafeDown, serde_json::json!({}))?;
        sm.transition(State::ResultDurable)?;
    }
    Ok(())
}

/// The recipe the shipped examples author, for callers that only have a path.
///
/// Kept here so the CLI, the MCP tools and the tests all compile the same file
/// the same way rather than each finding their own copy.
pub fn load_recipe(path: &std::path::Path) -> Result<IrRecipe> {
    let src = std::fs::read_to_string(path)?;
    let recipes = bpic_flow::compile_yaml(&src)?;
    // Any recipe id, first one in the file: the run executes the recipe the file
    // names, not a hard-coded one. `bpic lint` checks the same file.
    recipes
        .into_iter()
        .next()
        .ok_or_else(|| format!("recipe file defines no recipe: {}", path.display()).into())
}

/// Run the shipped identity example, for tests and for the offline happy path.
///
/// Compiles the shipped example recipe, so what this exercises is the recipe a
/// station would run, not a second copy of it in Rust.
pub fn run_identity_session(
    scenario: Scenario,
    expected_sn: Option<&str>,
) -> Result<(Vec<bpic_domain::event::RunEvent>, State)> {
    let recipe = load_recipe(&example_recipe())?;
    run_recipe(&recipe, scenario, expected_sn, None)
}

/// Path to the shipped example recipe, resolved from the workspace root.
pub fn example_recipe() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/recipes/fixture_identity.yaml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_example_recipe_compiles_and_runs() {
        let (events, state) = run_identity_session(Scenario::Ok, Some("SIM-FIX-0001")).unwrap();
        assert_eq!(state, State::Preflight);
        assert!(events.iter().any(|e| e.kind_tag() == "step_begin"));
    }

    #[test]
    fn a_recipe_the_build_cannot_run_never_reaches_the_station() {
        // An unknown capability must stop the run before a state change is
        // recorded as a pass, and the refusal must say which capability.
        let src = std::fs::read_to_string(example_recipe()).unwrap();
        let src = src.replace("fixture.identity.read", "laser.trim");
        let recipes = bpic_flow::compile_yaml(&src).unwrap();
        let recipe = recipes.into_iter().next().unwrap();
        let (events, state) = run_recipe(&recipe, Scenario::Ok, None, None).unwrap();
        assert_ne!(state, State::Preflight);
        let refused = events
            .iter()
            .find(|e| e.kind_tag() == "step_end")
            .expect("the step boundary is recorded even when it refuses");
        assert_eq!(refused.payload["outcome"], "refused");
        assert!(
            refused.payload["reason"]
                .as_str()
                .unwrap()
                .contains("laser.trim"),
            "{refused:?}"
        );
    }
}
