//! The step executor: the one place a compiled recipe becomes events.
//!
//! Before this, `run` linted the recipe and then executed a hand-written
//! session, so the journal recorded *frames* with no idea which *step* caused
//! them. Every operator-facing feature that speaks about a step — a per-step
//! UART log, a per-step result, a debug pause, a skipped step — needs the same
//! thing first: a step boundary in the journal that names the step.
//!
//! Two rules shape this file:
//!
//! - **A step is never silent.** It emits `step_begin`, then whatever it caused,
//!   then `step_end` with its outcome; or `step_skipped` with its reason. A step
//!   that vanished from the journal is a step nobody can audit.
//! - **Unknown is refused, never guessed.** A capability or rule this build does
//!   not implement stops the run with a `Refused` outcome before any device is
//!   touched, because a flow that quietly ignores a step it cannot do is how a
//!   station passes a part it never tested.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bpic_domain::event::{EventBuilder, EventKind, RunEvent, StepRef};
use bpic_domain::Result;
use bpic_flow::{IrRecipe, IrStep};
use bpic_hal::IdentitySource;

/// Values captured by earlier steps, keyed by the authoring name.
///
/// Ordered, so a replay of the same recipe sees the same values in the same
/// order and the journal stays reproducible.
#[derive(Debug, Default)]
pub struct Vars(BTreeMap<String, String>);

impl Vars {
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.0.insert(name.into(), value.into());
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }
}

/// How a single step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// The step did what it said and the evidence is in scope.
    Pass,
    /// The step measured, and the measurement is out of specification. The run
    /// stops here; the fact is recorded with its reason.
    Fail(String),
    /// The step could not be performed — unknown capability, unparsable reply,
    /// missing evidence. Distinct from `Fail`: nothing was measured, so no
    /// number may be reported as if it had been.
    Refused(String),
    /// A person stopped the run before this step ran (the step-through gate).
    ///
    /// Not a refusal: the station could have run the step. Keeping it separate is
    /// what lets a summary say "operator stopped it" instead of "we could not".
    Stopped(String),
}

impl StepOutcome {
    pub fn passed(&self) -> bool {
        matches!(self, StepOutcome::Pass)
    }

    /// Short tag for the journal and the UART log.
    pub fn tag(&self) -> &'static str {
        match self {
            StepOutcome::Pass => "pass",
            StepOutcome::Fail(_) => "fail",
            StepOutcome::Refused(_) => "refused",
            StepOutcome::Stopped(_) => "not_run",
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            StepOutcome::Pass => None,
            StepOutcome::Fail(r) | StepOutcome::Refused(r) | StepOutcome::Stopped(r) => Some(r),
        }
    }
}

/// One executable step, resolved from the recipe.
#[derive(Debug, Clone)]
pub struct PlanStep {
    pub index: u32,
    pub name: String,
    pub capability: Option<String>,
    pub rule_ref: Option<String>,
    pub skipped: bool,
}

impl PlanStep {
    pub fn step_ref(&self) -> StepRef {
        StepRef {
            name: self.name.clone(),
            index: self.index,
        }
    }
}

/// The recipe, resolved into steps. Immutable once built.
#[derive(Debug, Clone)]
pub struct StepPlan {
    pub recipe_id: String,
    pub steps: Vec<PlanStep>,
}

impl StepPlan {
    /// Resolve a compiled recipe into a plan.
    ///
    /// Steps are numbered in recipe order and the number is *positional*, not
    /// filtered: a skipped step still occupies its index, so an index in a
    /// journal always means the same step in the recipe a reviewer is reading.
    pub fn new(recipe: &IrRecipe) -> Self {
        Self {
            recipe_id: recipe.id.clone(),
            steps: recipe
                .steps
                .iter()
                .enumerate()
                .map(|(i, s)| PlanStep {
                    index: i as u32,
                    name: step_name(s, i),
                    capability: match s {
                        IrStep::Capture { capability, .. } => Some(capability.clone()),
                        IrStep::Validate { .. } => None,
                    },
                    rule_ref: match s {
                        IrStep::Validate { rule_ref, .. } => Some(rule_ref.clone()),
                        IrStep::Capture { .. } => None,
                    },
                    skipped: s.skipped(),
                })
                .collect(),
        }
    }

    pub fn get(&self, index: u32) -> Option<&PlanStep> {
        self.steps.iter().find(|s| s.index == index)
    }
}

/// The name a step is known by everywhere: journal, log, result, debug prompt.
///
/// The authoring variable name is what a human writes in the recipe, so it is
/// what they should see. Two steps may legitimately share one (a capture and
/// its validation of the same value); the index disambiguates.
fn step_name(step: &IrStep, index: usize) -> String {
    let name = step.name();
    if name.is_empty() {
        format!("step{index}")
    } else {
        name.to_string()
    }
}

/// Where a step's events go.
pub struct EventSink {
    ev: EventBuilder,
    events: Vec<RunEvent>,
    /// What the last wire exchange measured, staged for the step that asked for
    /// it. Staged rather than stored directly so a capture that failed on the
    /// way out cannot leave a value behind as if it had been read.
    pending_value: Option<(String, Option<String>)>,
    /// Optional live tap (TUI/monitor): every recorded event is also sent here.
    /// Additive only — the journal is unchanged, the tap never refuses a record.
    stream: Option<std::sync::mpsc::Sender<RunEvent>>,
    /// Optional site stamp override: events recorded by a shared executor are
    /// re-stamped to the site this sink belongs to, so a multi-site console can
    /// group events without rewriting them afterwards.
    site: Option<u16>,
}

impl EventSink {
    pub fn new(run_id: impl Into<String>, attempt_id: impl Into<String>) -> Self {
        Self {
            ev: EventBuilder::new(run_id, attempt_id),
            events: Vec::new(),
            pending_value: None,
            stream: None,
            site: None,
        }
    }

    pub fn with_clock(
        run_id: impl Into<String>,
        attempt_id: impl Into<String>,
        clock: bpic_domain::clock::ClockObserver,
    ) -> Self {
        Self {
            ev: EventBuilder::with_clock(run_id, attempt_id, clock),
            events: Vec::new(),
            pending_value: None,
            stream: None,
            site: None,
        }
    }

    pub fn with_sdk_version(&mut self, v: impl Into<String>) -> &mut Self {
        self.ev.with_sdk_version(v);
        self
    }

    /// Stamp subsequent events as belonging to a step.
    pub fn enter_step(&mut self, step: &PlanStep) {
        self.ev.with_step(step.step_ref());
    }

    pub fn leave_step(&mut self) {
        self.ev.clear_step();
    }

    /// Record one event. Returns the recorded event so a caller can inspect it.
    pub fn emit(
        &mut self,
        site: u16,
        kind: EventKind,
        payload: serde_json::Value,
    ) -> Result<&RunEvent> {
        let e = self.ev.event(self.site.unwrap_or(site), kind, payload);
        self.events.push(e.clone());
        if let Some(tx) = &self.stream {
            // A dead tap (UI gone) must never break the journal.
            let _ = tx.send(e);
        }
        Ok(self.events.last().expect("just pushed"))
    }

    /// Attach a live tap: recorded events are mirrored to `tx` as they happen.
    pub fn with_stream(&mut self, tx: std::sync::mpsc::Sender<RunEvent>) -> &mut Self {
        self.stream = Some(tx);
        self
    }

    /// Stamp every event from this sink as belonging to `site`.
    pub fn with_site(&mut self, site: u16) -> &mut Self {
        self.site = Some(site);
        self
    }

    pub fn events(&self) -> &[RunEvent] {
        &self.events
    }
}

/// A station capability or rule the executor can perform.
///
/// The backend owns what it puts on the wire and what it journals about it; the
/// executor owns the step boundaries. Neither can fake the other.
pub trait StepBackend {
    /// Perform a capture capability, storing the measured value under the step's
    /// name and reporting how it went.
    fn capture(
        &mut self,
        step: &PlanStep,
        vars: &mut Vars,
        sink: &mut EventSink,
    ) -> Result<StepOutcome>;

    /// Apply a validation rule to a previously captured value.
    fn validate(
        &mut self,
        step: &PlanStep,
        vars: &Vars,
        sink: &mut EventSink,
    ) -> Result<StepOutcome>;
}

/// May a step run, or should the run stop here?
pub trait StepGate {
    /// Called before each *non-skipped* step, with the step about to run.
    fn before_step(&mut self, index: u32, name: &str) -> Result<GateDecision>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum GateDecision {
    Proceed,
    /// Stop before the step. The reason is journaled, not swallowed.
    Stop(String),
}

/// Cooperative cancellation for a live run. The console sets it (`A`); the
/// [`AbortGate`] observes it at the next step boundary. A run stops *between*
/// steps — never mid-step — so the journal never records a half-written step,
/// and the abort is always a clean, auditable fact.
///
/// Cloning shares the same flag: every site worker of one run holds a clone,
/// and one `cancel()` stops them all.
#[derive(Clone, Default, Debug)]
pub struct AbortToken(Arc<AtomicBool>);

impl AbortToken {
    /// Request cancellation. Idempotent; safe from any thread.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A [`StepGate`] that stops the run when a shared [`AbortToken`] is set.
///
/// The gate is only consulted at step boundaries, so an abort is always clean:
/// the current step finishes, the next one is refused with the reason journaled
/// as `not_run`. This is the console's `A` key, expressed in the executor's own
/// vocabulary.
pub struct AbortGate {
    token: AbortToken,
}

impl AbortGate {
    pub fn new(token: AbortToken) -> Self {
        Self { token }
    }
}

impl StepGate for AbortGate {
    fn before_step(&mut self, _index: u32, _name: &str) -> Result<GateDecision> {
        if self.token.is_cancelled() {
            Ok(GateDecision::Stop("aborted by operator".to_string()))
        } else {
            Ok(GateDecision::Proceed)
        }
    }
}

/// The result of running a plan.
#[derive(Debug)]
pub struct FlowResult {
    /// Every step that ran or was skipped, in order, with its outcome.
    pub outcomes: Vec<(PlanStep, StepOutcome)>,
    /// The step the flow stopped at, if it did not run to completion.
    pub stopped_at: Option<(PlanStep, StepOutcome)>,
}

impl FlowResult {
    /// True when every non-skipped step passed.
    pub fn all_passed(&self) -> bool {
        self.stopped_at.is_none() && self.outcomes.iter().all(|(_, o)| o.passed())
    }

    /// First failure reason, for a result summary.
    pub fn first_failure(&self) -> Option<&str> {
        self.outcomes
            .iter()
            .find(|(_, o)| !o.passed())
            .and_then(|(_, o)| o.reason())
    }
}

/// Run a plan step by step, journaling each boundary.
///
/// Stops at the first step that does not pass, because a station that keeps
/// going after a failed step is reporting a result for work it did not do.
pub fn execute(
    plan: &StepPlan,
    backend: &mut dyn StepBackend,
    sink: &mut EventSink,
    mut gate: Option<&mut dyn StepGate>,
) -> Result<FlowResult> {
    let mut vars = Vars::default();
    let mut outcomes = Vec::new();
    for step in &plan.steps {
        sink.enter_step(step);

        if step.skipped {
            // A skipped step is a recorded decision, never an omission.
            sink.emit(
                0,
                EventKind::StepSkipped,
                serde_json::json!({
                    "step": step.name,
                    "reason": "disabled in recipe",
                    "index": step.index,
                }),
            )?;
            outcomes.push((
                step.clone(),
                StepOutcome::Pass, // nothing failed; nothing ran either
            ));
            sink.leave_step();
            continue;
        }

        if let Some(g) = &mut gate {
            match g.before_step(step.index, &step.name)? {
                GateDecision::Proceed => {}
                GateDecision::Stop(reason) => {
                    sink.emit(
                        0,
                        EventKind::StepEnd,
                        serde_json::json!({"outcome": "not_run", "reason": reason}),
                    )?;
                    sink.leave_step();
                    return Ok(FlowResult {
                        outcomes,
                        stopped_at: Some((step.clone(), StepOutcome::Stopped(reason))),
                    });
                }
            }
        }

        sink.emit(
            0,
            EventKind::StepBegin,
            serde_json::json!({"recipe": plan.recipe_id, "index": step.index}),
        )?;

        let outcome = match (&step.capability, &step.rule_ref) {
            (Some(_), None) => backend.capture(step, &mut vars, sink)?,
            (None, Some(_)) => backend.validate(step, &vars, sink)?,
            // A step that is neither a capture nor a rule is an authoring bug,
            // not something to run around.
            _ => StepOutcome::Refused("step has no capability and no rule".into()),
        };

        let mut end = serde_json::json!({"outcome": outcome.tag()});
        if let Some(reason) = outcome.reason() {
            end["reason"] = serde_json::Value::String(reason.to_string());
        }
        sink.emit(0, EventKind::StepEnd, end)?;
        sink.leave_step();

        let stopped = !outcome.passed();
        outcomes.push((step.clone(), outcome.clone()));
        if stopped {
            return Ok(FlowResult {
                outcomes,
                stopped_at: Some((step.clone(), outcome)),
            });
        }
    }
    Ok(FlowResult {
        outcomes,
        stopped_at: None,
    })
}

/// An interactive step gate: pause before every step, like the vendor debug
/// tools, and refuse anything that is not an explicit instruction to continue.
///
/// Deliberately minimal. The vendor debuggers let an operator type an arbitrary
/// command and ship it to the handler; this build does not, because a debug
/// console that can write to a port is a transmit path wearing a hat. Unrecognised
/// input stops the run instead.
pub struct StepThroughGate<R, W> {
    input: R,
    out: W,
}

impl<R: BufRead, W: Write> StepThroughGate<R, W> {
    pub fn new(input: R, out: W) -> Self {
        Self { input, out }
    }

    fn say(&mut self, text: &str) {
        // Best effort: a terminal that closed must not turn a debug session into
        // a crash. The journal still carries the step.
        let _ = writeln!(self.out, "{text}");
        let _ = self.out.flush();
    }
}

impl<R: BufRead, W: Write> StepGate for StepThroughGate<R, W> {
    fn before_step(&mut self, index: u32, name: &str) -> Result<GateDecision> {
        self.say(&format!("[step {index}] {name} — Enter to run, q to stop"));
        let mut line = String::new();
        self.input.read_line(&mut line)?;
        match line.trim() {
            "" | "s" | "step" => Ok(GateDecision::Proceed),
            "q" | "quit" | "stop" | "abort" => Ok(GateDecision::Stop(
                "operator stopped the run at the step gate".to_string(),
            )),
            other => Err(format!(
                "step gate: unrecognised input {other:?}; refusing to inject it into the station \
                 (Enter continues, q stops)"
            )
            .into()),
        }
    }
}

/// The simulated station: answers the R1 capabilities over the scripted port.
///
/// Simulation only. It exists so the executor, the gate, the log and the result
/// can all be exercised in CI without hardware, and so that what CI proves is
/// the same executor a station run uses.
pub struct SimBackend<'a> {
    pub session: bpic_sim::SimCygSession,
    /// The serial a station would expect; `None` means none was bound.
    pub expected_sn: Option<&'a str>,
}

impl SimBackend<'_> {
    /// Emit the wire exchange for a request, exactly as the operator would see it.
    fn exchange(&mut self, cmd: &str, sink: &mut EventSink) -> Result<String> {
        sink.emit(0, EventKind::CommandTx, serde_json::json!({"cmd": cmd}))?;
        // What was asked, what came back, and only then what it measured: the
        // order a technician would read the trace in.
        let (text, measurement) = match cmd {
            "FIXTURE_SN" => {
                let id = self.session.fixture_identity()?;
                let raw = id.raw_response.clone();
                let m = serde_json::json!({"key": "fixture.identity", "value": id.serial,
                    "firmware": id.firmware});
                sink.pending_value = Some((id.serial.clone(), id.firmware.map(|f| f.to_string())));
                (raw, Some(m))
            }
            "CHIP_ID" => {
                let id = self.session.chip_identity()?;
                let raw = format!("ok\r\nPART:{}\r\n_done", id.part);
                let m = serde_json::json!({"key": "chip.identity", "value": id.part});
                sink.pending_value = Some((id.part.clone(), None));
                (raw, Some(m))
            }
            "CAL_STATUS" => {
                let text = self.session.calibration_status()?;
                // Stored exactly as it arrived. Whether it *counts* as
                // calibration evidence is the rule's judgement, not the
                // transport's: parsing it here would turn a missing factor set
                // into a passing capture.
                sink.pending_value = Some((text.clone(), None));
                let m = match calibration_date(&text) {
                    Some(d) => serde_json::json!({"key": "calibration.status", "value": d}),
                    None => serde_json::json!({"key": "calibration.status",
                        "value": serde_json::Value::Null,
                        "detail": "no dated factor set in the reply"}),
                };
                (text, Some(m))
            }
            other => return Err(format!("sim: unknown capability command {other:?}").into()),
        };
        sink.emit(0, EventKind::CommandRx, serde_json::json!({"raw": text}))?;
        if let Some(m) = measurement {
            sink.emit(0, EventKind::Measurement, m)?;
        }
        Ok(text)
    }
}

/// Rules this build knows how to apply. An unknown rule refuses the run.
impl<'a> StepBackend for SimBackend<'a> {
    fn capture(
        &mut self,
        step: &PlanStep,
        vars: &mut Vars,
        sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        let capability = match &step.capability {
            Some(c) => c.clone(),
            None => {
                return Ok(StepOutcome::Refused(
                    "capture step without capability".into(),
                ))
            }
        };
        let (cmd, var) = match capability.as_str() {
            "fixture.identity.read" => ("FIXTURE_SN", step.name.clone()),
            "chip.identity.read" => ("CHIP_ID", step.name.clone()),
            "calibration.status.read" => ("CAL_STATUS", step.name.clone()),
            other => {
                sink.emit(
                    0,
                    EventKind::ErrorRaised,
                    serde_json::json!({"error": format!("unknown capability {other}")}),
                )?;
                return Ok(StepOutcome::Refused(format!(
                    "capability '{other}' is not implemented by this build"
                )));
            }
        };
        match self.exchange(cmd, sink) {
            Ok(_) => {
                // A capture that measured nothing is not a pass: the value is
                // what the rest of the flow and the result summary are made of.
                match sink.pending_value.take() {
                    Some((value, _fw)) => {
                        vars.set(var.clone(), value);
                        Ok(StepOutcome::Pass)
                    }
                    None => Ok(StepOutcome::Refused("no value captured".into())),
                }
            }
            Err(e) => {
                sink.emit(
                    0,
                    EventKind::ErrorRaised,
                    serde_json::json!({"error": e.to_string()}),
                )?;
                Ok(StepOutcome::Refused(e.to_string()))
            }
        }
    }

    fn validate(
        &mut self,
        step: &PlanStep,
        vars: &Vars,
        sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        let rule = match &step.rule_ref {
            Some(r) => r.clone(),
            None => return Ok(StepOutcome::Refused("validate step without rule".into())),
        };
        let (verdict, detail) = match rule.as_str() {
            "station_profile.expected_fixture" => {
                // The rule applies to the variable its step names, so one rule
                // serves every capture rather than a rule per variable name.
                match (vars.get(&step.name), self.expected_sn) {
                    (_, None) => (true, "no expected fixture bound".to_string()),
                    (None, Some(_)) => (false, "no fixture serial captured".to_string()),
                    (Some(actual), Some(expected)) => {
                        if actual == expected {
                            (true, format!("matches {expected}"))
                        } else {
                            (false, format!("{actual} != {expected}"))
                        }
                    }
                }
            }
            "calibration.required" => {
                // Evidence, not a boolean: the reply is judged here so a fixture
                // that answers `cal:missing` fails with its own words on record.
                match vars.get(&step.name) {
                    Some(reply) if calibration_date(reply).is_some() => (
                        true,
                        format!(
                            "calibration factors dated {}",
                            calibration_date(reply).unwrap_or_default()
                        ),
                    ),
                    Some(reply) => (false, format!("no calibration factors in: {reply}")),
                    None => (false, "no calibration evidence captured".to_string()),
                }
            }
            other => {
                sink.emit(
                    0,
                    EventKind::ErrorRaised,
                    serde_json::json!({"error": format!("unknown rule {other}")}),
                )?;
                return Ok(StepOutcome::Refused(format!(
                    "rule '{other}' is not implemented by this build"
                )));
            }
        };
        sink.emit(
            0,
            EventKind::Verdict,
            serde_json::json!({
                "key": rule,
                "verdict": if verdict { "pass" } else { "fail" },
                "detail": detail,
            }),
        )?;
        if verdict {
            Ok(StepOutcome::Pass)
        } else {
            Ok(StepOutcome::Fail(detail))
        }
    }
}

/// Pull the calibration date out of a fixture's status reply, or `None`.
///
/// Deliberately strict: a reply without a dated factor set is not evidence, and
/// guessing at one is how an uncalibrated part gets measured as if it were.
fn calibration_date(reply: &str) -> Option<&str> {
    reply
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("cal"))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpic_sim::Scenario;

    fn plan_from(yaml: &str) -> StepPlan {
        let recipes = bpic_flow::compile_yaml(yaml).unwrap();
        StepPlan::new(&recipes.into_iter().next().unwrap())
    }

    const TWO_STEPS: &str = r#"
recipes:
  - id: fixture.identity
    requires: [fixture.identity.read]
    steps:
      - op: capture
        capture: fixture_sn
        operation: fixture.identity.read
        source: fixture
      - op: validate
        validate: fixture_sn
        rule_ref: station_profile.expected_fixture
    evidence: [site]
"#;

    #[test]
    fn a_step_is_always_bracketed_by_its_own_boundary_events() {
        let plan = plan_from(TWO_STEPS);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: Some("SIM-FIX-0001"),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.all_passed(), "{:?}", result.first_failure());
        let tags: Vec<&str> = sink.events().iter().map(|e| e.kind_tag()).collect();
        assert_eq!(
            tags,
            vec![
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
        // Every event of a step names that step and its position.
        for e in sink.events() {
            assert!(e.payload.get("step").is_some(), "{e:?}");
        }
        assert_eq!(sink.events()[0].payload["step"], "fixture_sn");
        assert_eq!(sink.events()[1].payload["step_index"], 0);
        assert_eq!(sink.events()[5].payload["step"], "fixture_sn");
        assert_eq!(sink.events()[6].payload["step_index"], 1);
        // The end event carries the outcome, not just the fact that it ended.
        assert_eq!(sink.events()[4].payload["outcome"], "pass");
    }

    #[test]
    fn a_skipped_step_is_journaled_rather_than_vanished() {
        let yaml = TWO_STEPS.replace(
            "        capture: fixture_sn",
            "        capture: fixture_sn\n        skip: true",
        );
        let plan = plan_from(&yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: None,
        };
        execute(&plan, &mut backend, &mut sink, None).unwrap();
        let tags: Vec<&str> = sink.events().iter().map(|e| e.kind_tag()).collect();
        assert_eq!(
            tags,
            vec!["step_skipped", "step_begin", "verdict", "step_end"]
        );
        assert_eq!(sink.events()[0].payload["reason"], "disabled in recipe");
        // The index is positional: skipping does not renumber what follows.
        assert_eq!(sink.events()[3].payload["step_index"], 1);
    }

    #[test]
    fn a_step_gate_can_stop_the_run_before_anything_happens() {
        struct StopAt(u32);
        impl StepGate for StopAt {
            fn before_step(&mut self, index: u32, _name: &str) -> Result<GateDecision> {
                if index == self.0 {
                    Ok(GateDecision::Stop("operator stopped".into()))
                } else {
                    Ok(GateDecision::Proceed)
                }
            }
        }
        let plan = plan_from(TWO_STEPS);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: None,
        };
        let result = execute(&plan, &mut backend, &mut sink, Some(&mut StopAt(1))).unwrap();
        assert!(result.stopped_at.is_some());
        let tags: Vec<&str> = sink.events().iter().map(|e| e.kind_tag()).collect();
        // Only the first step ran; the second is recorded as not run.
        assert_eq!(
            tags,
            vec![
                "step_begin",
                "command_tx",
                "command_rx",
                "measurement",
                "step_end",
                "step_end"
            ]
        );
        assert_eq!(sink.events()[5].payload["outcome"], "not_run");
    }

    #[test]
    fn the_step_gate_refuses_to_inject_an_unrecognised_command() {
        // The vendor debuggers send whatever the operator types to the handler.
        // This build stops instead: a debug console that can write to a port is
        // a transmit path with a friendly name.
        let mut gate = StepThroughGate::new("DROP TABLE\n".as_bytes(), Vec::new());
        let err = gate.before_step(0, "s").unwrap_err();
        assert!(err.to_string().contains("refusing to inject"));
    }

    #[test]
    fn the_step_gate_continues_on_an_empty_line() {
        let mut gate = StepThroughGate::new("\n".as_bytes(), Vec::new());
        assert_eq!(
            gate.before_step(3, "fixture_sn").unwrap(),
            GateDecision::Proceed
        );
    }

    #[test]
    fn an_unknown_capability_refuses_rather_than_passing() {
        let yaml = TWO_STEPS.replace("operation: fixture.identity.read", "operation: laser.trim");
        let plan = plan_from(&yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: None,
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(!result.all_passed());
        assert_eq!(
            result.outcomes[0].1.tag(),
            "refused",
            "a step this build cannot do is not a pass"
        );
        assert_eq!(sink.events().last().unwrap().payload["outcome"], "refused");
    }

    #[test]
    fn an_uncalibrated_fixture_fails_the_calibration_gate() {
        // The behaviour worth copying from the vendor calibration modules: the
        // fixture answers perfectly well, there are simply no factors, and the
        // station refuses with the fixture's own words on record.
        let yaml = cal_recipe();
        let plan = plan_from(&yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Uncalibrated),
            expected_sn: None,
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(
            !result.all_passed(),
            "an uncalibrated fixture must not pass"
        );
        assert_eq!(result.outcomes[1].1.tag(), "fail");
        assert!(
            result
                .first_failure()
                .unwrap()
                .contains("no calibration factors"),
            "{:?}",
            result.first_failure()
        );
        assert_eq!(sink.events().last().unwrap().payload["outcome"], "fail");
    }

    #[test]
    fn a_calibrated_fixture_passes_the_gate_with_its_evidence_on_record() {
        let yaml = cal_recipe();
        let plan = plan_from(&yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: None,
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.all_passed(), "{:?}", result.first_failure());
        let m = sink
            .events()
            .iter()
            .find(|e| e.kind_tag() == "measurement")
            .unwrap();
        assert_eq!(m.payload["key"], "calibration.status");
        assert_eq!(m.payload["value"], "20260820");
        // The verdict quotes the evidence rather than a bare boolean.
        let verdict = sink
            .events()
            .iter()
            .find(|e| e.kind_tag() == "verdict")
            .unwrap();
        assert_eq!(
            verdict.payload["detail"],
            "calibration factors dated 20260820"
        );
    }

    /// A recipe that reads calibration evidence and requires it.
    fn cal_recipe() -> String {
        TWO_STEPS
            .replace(
                "        capture: fixture_sn\n        operation: fixture.identity.read",
                "        capture: cal_evidence\n        operation: calibration.status.read",
            )
            .replace(
                "        validate: fixture_sn",
                "        validate: cal_evidence",
            )
            .replace(
                "        rule_ref: station_profile.expected_fixture",
                "        rule_ref: calibration.required",
            )
    }

    #[test]
    fn a_reply_without_a_factor_set_is_not_evidence() {
        assert!(calibration_date("ok\r\n").is_none());
        assert!(calibration_date("ok\r\nCAL:\r\n_done").is_none());
        assert_eq!(
            calibration_date("ok\r\nCAL:20260820\r\n_done"),
            Some("20260820")
        );
    }

    #[test]
    fn a_rule_with_no_evidence_refuses_rather_than_passing() {
        let yaml = TWO_STEPS.replace(
            "        rule_ref: station_profile.expected_fixture",
            "        rule_ref: calibration.required",
        );
        let plan = plan_from(&yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: None,
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(!result.all_passed());
        assert_eq!(result.outcomes[1].1.tag(), "fail");
        assert!(
            result
                .first_failure()
                .unwrap()
                .contains("no calibration factors"),
            "{:?}",
            result.first_failure()
        );
    }

    #[test]
    fn step_names_are_positional_so_a_journal_index_matches_the_recipe() {
        let plan = plan_from(TWO_STEPS);
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.get(0).unwrap().name, "fixture_sn");
        assert_eq!(plan.get(1).unwrap().name, "fixture_sn");
        assert!(plan.get(2).is_none());
    }
}
