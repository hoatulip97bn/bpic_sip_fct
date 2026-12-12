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

/// A CYG plan item, resolved for execution: the function to call, its
/// parameters, its limits, what to capture, and the codes the journal and the
/// result summary carry. Mirrors one row of a CYG test-plan CSV (evidence:
/// `sequence.py::TestItem`); `tid` is the step's name.
#[derive(Debug, Clone)]
pub struct MeasureSpec {
    pub function: String,
    pub param1: Option<String>,
    pub param2: Option<String>,
    pub capture: Option<String>,
    pub limits: Option<bpic_flow::Limits>,
    pub timeout_ms: u64,
    pub sbin: Option<String>,
    pub errorcode: Option<String>,
    pub visible: bool,
    pub group: Option<String>,
    pub description: String,
    pub run_if: Option<(String, String)>,
}

/// A measure item with its parameters resolved — the executor substitutes
/// `[[var]]` from the run's variables before the backend dispatches, exactly
/// where the vendor fills a row's kwargs from its variables before the engine
/// call (`sequencer.py::run_test`). Backends never see placeholder syntax.
#[derive(Debug, Clone)]
pub struct MeasureCall {
    pub function: String,
    pub param1: Option<String>,
    pub param2: Option<String>,
    pub timeout_ms: u64,
}

/// One executable step, resolved from the recipe.
#[derive(Debug, Clone)]
pub struct PlanStep {
    pub index: u32,
    pub name: String,
    pub capability: Option<String>,
    pub rule_ref: Option<String>,
    /// Present for `op: measure` steps — the CYG-faithful item semantics.
    pub measure: Option<MeasureSpec>,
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
                        _ => None,
                    },
                    rule_ref: match s {
                        IrStep::Validate { rule_ref, .. } => Some(rule_ref.clone()),
                        _ => None,
                    },
                    measure: match s {
                        IrStep::Measure {
                            function,
                            param1,
                            param2,
                            capture,
                            limits,
                            timeout_ms,
                            sbin,
                            errorcode,
                            visible,
                            group,
                            description,
                            run_if,
                            ..
                        } => Some(MeasureSpec {
                            function: function.clone(),
                            param1: param1.clone(),
                            param2: param2.clone(),
                            capture: capture.clone(),
                            limits: limits.clone(),
                            timeout_ms: *timeout_ms,
                            sbin: sbin.clone(),
                            errorcode: errorcode.clone(),
                            visible: *visible,
                            group: group.clone(),
                            description: description.clone(),
                            run_if: run_if.clone(),
                        }),
                        _ => None,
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
    /// The value the most recent `measurement` carried, staged for the step
    /// that asked for it. Limit judgement and the fail summary quote what was
    /// actually measured — never a value left over from an earlier step.
    last_value: Option<String>,
}

impl EventSink {
    pub fn new(run_id: impl Into<String>, attempt_id: impl Into<String>) -> Self {
        Self {
            ev: EventBuilder::new(run_id, attempt_id),
            events: Vec::new(),
            pending_value: None,
            stream: None,
            site: None,
            last_value: None,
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
            last_value: None,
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
        // A measurement stages its value for the step's own judgement. A null
        // value (measured, but nothing to report) stages nothing. Staged before
        // the payload is moved into the event.
        if matches!(kind, EventKind::Measurement) {
            self.last_value = payload
                .get("value")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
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

    /// Perform one CYG-style measure item: dispatch the step's function with
    /// its resolved parameters, journal the exchange, and report how it went.
    /// The value the item measured is staged as a `measurement` event (the
    /// executor picks it up from there for capture and limit judgement).
    ///
    /// The default refuses: a backend that cannot perform the item says so in
    /// the journal, it never passes silently. The rule this module is built on —
    /// unknown is refused, never guessed.
    fn measure(
        &mut self,
        _step: &PlanStep,
        call: &MeasureCall,
        _sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        Ok(StepOutcome::Refused(format!(
            "function '{}' is not implemented by this backend",
            call.function
        )))
    }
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

/// One item that did not pass, in the shape the vendor's fail summary needs:
/// `errorcode,low,high,value` per failed item (`sequencer.py::run_test`).
#[derive(Debug, Clone)]
pub struct FailItem {
    pub step: String,
    pub sbin: Option<String>,
    pub errorcode: Option<String>,
    pub low: Option<String>,
    pub high: Option<String>,
    pub value: Option<String>,
}

/// The result of running a plan.
#[derive(Debug)]
pub struct FlowResult {
    /// Every step that ran or was skipped, in order, with its outcome.
    pub outcomes: Vec<(PlanStep, StepOutcome)>,
    /// The step the flow stopped at, if it did not run to completion.
    pub stopped_at: Option<(PlanStep, StepOutcome)>,
    /// Every item that did not pass, in order — the fail summary material, with
    /// the plan's own bin codes attached.
    pub fail_items: Vec<FailItem>,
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

    /// The vendor's failItemsSummary: `errorcode,low,high,value` per failed
    /// item, `;`-joined. Missing fields stay empty exactly where the vendor's
    /// would be empty — the summary quotes the plan, it never fills gaps.
    pub fn summary(&self) -> String {
        self.fail_items
            .iter()
            .map(|f| {
                format!(
                    "{},{},{},{}",
                    f.errorcode.as_deref().unwrap_or(""),
                    f.low.as_deref().unwrap_or(""),
                    f.high.as_deref().unwrap_or(""),
                    f.value.as_deref().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join(";")
    }
}

/// Substitute the `[[var]]` placeholders of a parameter from the run's
/// variables — the vendor fills a row's kwargs from its variables before the
/// call (`sequencer.py::run_test`). `None` when a placeholder names a variable
/// nothing initialized: the compiler refuses that at load time, so this is a
/// guard, not a path.
fn resolve_param(template: &str, vars: &Vars) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    loop {
        let start = match rest.find("[[") {
            Some(s) => s,
            None => {
                out.push_str(rest);
                return Some(out);
            }
        };
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = match after.find("]]") {
            Some(e) => e,
            None => {
                // Unterminated placeholder: not a variable reference. The
                // compiler's bracket scan agrees, so this passes through.
                out.push_str(&rest[start..]);
                return Some(out);
            }
        };
        out.push_str(vars.get(after[..end].trim())?);
        rest = &after[end + 2..];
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
    let mut fail_items = Vec::new();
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
                        fail_items: Vec::new(),
                    });
                }
            }
        }

        // The CYG KEY/VAL filter: the item runs only while its variable holds
        // the authored value (sequence.py::should_run). The vendor drops a
        // filtered-out item without a word; the journal keeps the fact — a
        // step that vanished from the journal is a step nobody can audit.
        if let Some((var, expected)) =
            step.measure.as_ref().and_then(|m| m.run_if.as_ref())
        {
            if vars.get(var) != Some(expected.as_str()) {
                sink.emit(
                    0,
                    EventKind::StepSkipped,
                    serde_json::json!({
                        "step": step.name,
                        "reason": format!("filter not met: {var} is {:?}, expected {expected:?}", vars.get(var)),
                        "index": step.index,
                    }),
                )?;
                // Nothing ran and nothing failed — the item was filtered, exactly
                // as in the vendor.
                outcomes.push((step.clone(), StepOutcome::Pass));
                sink.leave_step();
                continue;
            }
        }

        // Each step judges the value *it* measured: a stale value from an
        // earlier step must never leak into this one's summary or verdict.
        sink.last_value = None;

        // Resolve `[[var]]` parameters once, here, where the variables live —
        // the vendor fills a row's kwargs from its variables before the engine
        // call. The compiler refuses placeholders no earlier step initializes;
        // if one still shows up at run time, the step is refused, not sent to
        // the device half-resolved.
        let mut measure_call = None;
        if let Some(m) = &step.measure {
            let p1 = match m.param1.as_deref() {
                Some(t) => match resolve_param(t, &vars) {
                    Some(v) => Some(v),
                    None => {
                        let reason = format!(
                            "parameter '{t}' references a variable that was never initialized"
                        );
                        sink.emit(
                            0,
                            EventKind::StepEnd,
                            serde_json::json!({"outcome": "refused", "reason": reason, "function": m.function}),
                        )?;
                        sink.leave_step();
                        outcomes.push((step.clone(), StepOutcome::Refused(reason)));
                        continue;
                    }
                },
                None => None,
            };
            measure_call = Some(MeasureCall {
                function: m.function.clone(),
                param1: p1,
                param2: m.param2.clone(),
                timeout_ms: m.timeout_ms,
            });
        }

        // step_begin carries the plan's own metadata for a measure item, so the
        // journal names what is about to run the way a CYG ITEM_START does.
        let begin = match (&step.measure, &measure_call) {
            (Some(m), Some(call)) => serde_json::json!({
                "recipe": plan.recipe_id,
                "index": step.index,
                "function": call.function,
                "timeout_ms": call.timeout_ms,
                "visible": m.visible,
                "group": m.group,
            }),
            _ => serde_json::json!({"recipe": plan.recipe_id, "index": step.index}),
        };
        sink.emit(0, EventKind::StepBegin, begin)?;

        let mut outcome = match (&step.capability, &step.rule_ref, &measure_call) {
            (Some(_), None, None) => backend.capture(step, &mut vars, sink)?,
            (None, Some(_), None) => backend.validate(step, &vars, sink)?,
            (None, None, Some(call)) => backend.measure(step, call, sink)?,
            // A step that is none of the three is an authoring bug, not
            // something to run around.
            _ => StepOutcome::Refused("step has no capability and no rule".into()),
        };

        // The vendor captures the returned value when the device-level answer
        // passed, *before* the limit judgement — a failed limit still leaves the
        // measured value in the variables (sequence.py::run_test). Faithful.
        if outcome.passed() {
            if let (Some(name), Some(value)) = (
                step.measure.as_ref().and_then(|m| m.capture.as_deref()),
                sink.last_value.clone(),
            ) {
                vars.set(name.to_string(), value);
            }
        }

        // Limit judgement — only on a device-level pass, exactly where the
        // vendor applies judge_pass (sequence.py::TestItem.match/between). The
        // value judged is what the step itself measured, or the judgement fails
        // with a reason instead of pretending to have something to compare.
        if outcome.passed() {
            if let Some(limits) = step.measure.as_ref().and_then(|m| m.limits.as_ref()) {
                let judged = match sink.last_value.as_deref() {
                    None => Err("no value returned to judge against limits".to_string()),
                    Some(val) => match limits.judge {
                        bpic_flow::Judge::Match => {
                            let target = val.trim();
                            if limits.low.split("||").any(|a| a.trim() == target) {
                                Ok(())
                            } else {
                                Err(format!(
                                    "value '{val}' not in allowed set '{}'",
                                    limits.low
                                ))
                            }
                        }
                        bpic_flow::Judge::Between => {
                            match (
                                val.trim().parse::<f64>(),
                                limits.low.trim().parse::<f64>(),
                                limits.high.trim().parse::<f64>(),
                            ) {
                                (Ok(v), Ok(lo), Ok(hi)) if lo <= v && v <= hi => Ok(()),
                                (Ok(_), _, _) => Err(format!(
                                    "value '{val}' outside limits [{}, {}]",
                                    limits.low, limits.high
                                )),
                                _ => Err(format!(
                                    "value '{val}' is not a number; limits [{}, {}] require one",
                                    limits.low, limits.high
                                )),
                            }
                        }
                    },
                };
                if let Err(reason) = judged {
                    outcome = StepOutcome::Fail(reason);
                }
            }
        }

        let mut end = serde_json::json!({"outcome": outcome.tag()});
        if let Some(reason) = outcome.reason() {
            end["reason"] = serde_json::Value::String(reason.to_string());
        }
        if let Some(m) = &step.measure {
            end["function"] = serde_json::Value::String(m.function.clone());
            end["timeout_ms"] = serde_json::json!(m.timeout_ms);
            end["visible"] = serde_json::json!(m.visible);
            end["group"] = serde_json::json!(m.group);
            end["sbin"] = serde_json::json!(m.sbin);
            end["errorcode"] = serde_json::json!(m.errorcode);
            // The measured value, as the vendor's ITEM_FINISH reports it.
            end["value"] = serde_json::json!(sink.last_value);
            if let Some(l) = &m.limits {
                end["limits"] = serde_json::json!({
                    "low": l.low,
                    "high": l.high,
                    "judge": format!("{:?}", l.judge),
                });
            }
        }
        sink.emit(0, EventKind::StepEnd, end)?;
        sink.leave_step();

        // Fail-summary material: the vendor's failItemsSummary line per failed
        // item. Only measured failures belong in it — a refusal (the station
        // could not perform the item) or an operator stop is a different fact,
        // and the summary must not report it as if the DUT had failed.
        if matches!(outcome, StepOutcome::Fail(_)) {
            let m = step.measure.as_ref();
            fail_items.push(FailItem {
                step: step.name.clone(),
                sbin: m.and_then(|m| m.sbin.clone()),
                errorcode: m.and_then(|m| m.errorcode.clone()),
                low: m.and_then(|m| m.limits.as_ref()).map(|l| l.low.clone()),
                high: m.and_then(|m| m.limits.as_ref()).map(|l| l.high.clone()),
                value: sink.last_value.clone(),
            });
        }

        let stopped = !outcome.passed();
        outcomes.push((step.clone(), outcome.clone()));
        if stopped {
            return Ok(FlowResult {
                outcomes,
                stopped_at: Some((step.clone(), outcome)),
                fail_items,
            });
        }
    }
    Ok(FlowResult {
        outcomes,
        stopped_at: None,
        fail_items,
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

/// Apply a validation rule to the variables captured so far.
///
/// A free function rather than a backend method: a rule is a judgement about
/// evidence, and the same evidence must mean the same thing on whichever
/// transport captured it. The sim and the live backends both run their
/// validate steps through here, so a rule cannot drift between transports.
///
/// Rules this build knows how to apply. An unknown rule refuses the run.
pub fn validate_step(
    step: &PlanStep,
    vars: &Vars,
    expected_sn: Option<&str>,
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
            match (vars.get(&step.name), expected_sn) {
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
        validate_step(step, vars, self.expected_sn, sink)
    }

    fn measure(
        &mut self,
        _step: &PlanStep,
        call: &MeasureCall,
        sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        // Journal the call as the operator would see it: what was asked, what
        // came back, and only then what it measured — the order the identity
        // exchange already uses.
        sink.emit(
            0,
            EventKind::CommandTx,
            serde_json::json!({
                "cmd": call.function,
                "param1": call.param1,
                "timeout_ms": call.timeout_ms,
            }),
        )?;
        // Function names are matched case-insensitively: the vendor lowercases
        // the FUNCTION column before dispatch (sequence.py::TestItem), so a
        // plan that runs on CYG runs here whatever its casing.
        let scripted: Result<(String, String)> =
            match call.function.to_ascii_lowercase().as_str() {
                "mcu.selfcheck" => self.session.self_check().map(|r| (r.value, r.raw)),
                "mcu.getinfo" => match call.param1.as_deref() {
                    Some(field) => self.session.mcu_info(field).map(|r| (r.value, r.raw)),
                    None => {
                        Err("sim: MCU.GetInfo needs the info field as param1".into())
                    }
                },
                // A delay measures nothing: the journal records the wait, not a
                // value. (The vendor's own timeout auto-derive for `delay`
                // lives in the recipe compiler.)
                "fixture.delay" => return Ok(StepOutcome::Pass),
                // Not scripted by this build: refuse in the journal, never
                // answer with a guess.
                other => {
                    return Ok(StepOutcome::Refused(format!(
                        "function '{other}' is not scripted by this build"
                    )))
                }
            };
        match scripted {
            Ok((value, raw)) => {
                sink.emit(
                    0,
                    EventKind::CommandRx,
                    serde_json::json!({"raw": raw}),
                )?;
                sink.emit(
                    0,
                    EventKind::Measurement,
                    serde_json::json!({"key": call.function, "value": value}),
                )?;
                Ok(StepOutcome::Pass)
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

    // ---- CYG-faithful measure items in the executor ----

    /// A backend that answers measure items from a script: each entry is the
    /// value the device returns for one call, in order. `None` means the
    /// device did not answer (a refusal, never a pass).
    struct ScriptedMeasure {
        replies: Vec<Option<String>>,
        /// What was actually dispatched: (function, resolved param1).
        calls: Vec<(String, Option<String>)>,
    }

    impl StepBackend for ScriptedMeasure {
        // The test plans below only dispatch measure items; a capture or rule
        // reaching this backend is a test bug, answered with a refusal.
        fn capture(
            &mut self,
            _step: &PlanStep,
            _vars: &mut Vars,
            _sink: &mut EventSink,
        ) -> Result<StepOutcome> {
            Ok(StepOutcome::Refused("scripted backend: no captures".into()))
        }

        fn validate(
            &mut self,
            _step: &PlanStep,
            _vars: &Vars,
            _sink: &mut EventSink,
        ) -> Result<StepOutcome> {
            Ok(StepOutcome::Refused("scripted backend: no rules".into()))
        }

        fn measure(
            &mut self,
            _step: &PlanStep,
            call: &MeasureCall,
            sink: &mut EventSink,
        ) -> Result<StepOutcome> {
            self.calls
                .push((call.function.clone(), call.param1.clone()));
            sink.emit(
                0,
                EventKind::CommandTx,
                serde_json::json!({"cmd": call.function, "param1": call.param1}),
            )?;
            let value = if self.replies.is_empty() {
                None
            } else {
                self.replies.remove(0)
            };
            match value {
                Some(v) => {
                    sink.emit(
                        0,
                        EventKind::Measurement,
                        serde_json::json!({"key": call.function, "value": v}),
                    )?;
                    Ok(StepOutcome::Pass)
                }
                None => Ok(StepOutcome::Refused("no reply from the device".into())),
            }
        }
    }

    const MEASURE_PLAN_YAML: &str = r#"
recipes:
  - id: bpic.mcu_probe
    steps:
      - op: measure
        tid: SELF_TEST
        group: Fixture_info
        function: MCU.selfcheck
        low: "1"
        high: "1"
        timeout_ms: 5000
        sbin: "101"
        errorcode: "E101"
      - op: measure
        tid: MCU_SN
        function: MCU.GetInfo
        param1: MCUCB_SN
        capture: mcu_sn
      - op: measure
        tid: USE_SN
        function: MCU.GetInfo
        param1: "[[mcu_sn]]"
        capture: used_sn
    evidence: [site]
"#;

    #[test]
    fn a_measure_item_runs_its_function_captures_and_judges() {
        let plan = plan_from(MEASURE_PLAN_YAML);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = ScriptedMeasure {
            replies: vec![Some("1".into()), Some("SN-42".into()), Some("SN-42".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.all_passed(), "{:?}", result.first_failure());
        // The third step's parameter was resolved from the second step's
        // capture — the vendor's variable flow, end to end.
        assert_eq!(
            backend.calls,
            vec![
                ("MCU.selfcheck".to_string(), None),
                ("MCU.GetInfo".to_string(), Some("MCUCB_SN".to_string())),
                ("MCU.GetInfo".to_string(), Some("SN-42".to_string())),
            ]
        );
        // step_begin carries the plan metadata; step_end carries the verdict
        // material: limits, codes, and the value actually measured.
        let begins: Vec<_> = sink
            .events()
            .iter()
            .filter(|e| e.kind_tag() == "step_begin")
            .collect();
        assert_eq!(begins[0].payload["function"], "MCU.selfcheck");
        assert_eq!(begins[0].payload["timeout_ms"], 5000);
        assert_eq!(begins[0].payload["group"], "Fixture_info");
        let ends: Vec<_> = sink
            .events()
            .iter()
            .filter(|e| e.kind_tag() == "step_end")
            .collect();
        assert_eq!(ends[0].payload["outcome"], "pass");
        assert_eq!(ends[0].payload["value"], "1");
        assert_eq!(ends[0].payload["limits"]["low"], "1");
        assert_eq!(ends[0].payload["sbin"], "101");
        assert_eq!(ends[0].payload["errorcode"], "E101");
        assert!(result.fail_items.is_empty());
        assert_eq!(result.summary(), "");
    }

    #[test]
    fn a_limit_mismatch_fails_the_item_and_fills_the_fail_summary() {
        let plan = plan_from(MEASURE_PLAN_YAML);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = ScriptedMeasure {
            // The self-check answers 0 — out of limits, and the run stops there.
            replies: vec![Some("0".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(!result.all_passed());
        assert_eq!(result.outcomes.len(), 1, "the run stops at the failure");
        assert!(matches!(result.outcomes[0].1, StepOutcome::Fail(_)));
        assert!(
            result.first_failure().unwrap().contains("not in allowed set"),
            "{:?}",
            result.first_failure()
        );
        // The fail summary quotes the plan: errorcode,low,high,value.
        assert_eq!(result.summary(), "E101,1,1,0");
        let f = &result.fail_items[0];
        assert_eq!(f.step, "SELF_TEST");
        assert_eq!(f.sbin.as_deref(), Some("101"));
        assert_eq!(f.value.as_deref(), Some("0"));
    }

    #[test]
    fn a_between_range_judges_numbers_and_rejects_non_numbers() {
        let yaml = r#"
recipes:
  - id: range
    steps:
      - op: measure
        tid: SLOT
        function: fixture.getSlotID
        low: "1"
        high: "16"
        capture: slot
    evidence: [site]
"#;
        let plan = plan_from(yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = ScriptedMeasure {
            replies: vec![Some("8".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.all_passed(), "{:?}", result.first_failure());

        let mut sink = EventSink::new("R2", "A1");
        let mut backend = ScriptedMeasure {
            replies: vec![Some("20".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result
            .first_failure()
            .unwrap()
            .contains("outside limits [1, 16]"));

        // A value that is not a number fails the range, as the vendor's
        // between() does — it never passes by being unparseable.
        let mut sink = EventSink::new("R3", "A1");
        let mut backend = ScriptedMeasure {
            replies: vec![Some("slot-3".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.first_failure().unwrap().contains("not a number"));
    }

    #[test]
    fn a_run_if_filter_skips_the_item_without_running_it() {
        let yaml = r#"
recipes:
  - id: filtered
    steps:
      - op: measure
        tid: SPECIAL
        function: MCU.demo
        run_if:
          var: mode
          value: full
      - op: measure
        tid: ALWAYS
        function: MCU.selfcheck
        low: "1"
        high: "1"
    evidence: [site]
"#;
        let plan = plan_from(yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = ScriptedMeasure {
            // Only ONE reply: the filtered item must never reach the backend.
            replies: vec![Some("1".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.all_passed(), "{:?}", result.first_failure());
        assert_eq!(backend.calls.len(), 1);
        assert_eq!(backend.calls[0].0, "MCU.selfcheck");
        // The filter decision is journaled — a vanished step is unauditable.
        let tags: Vec<&str> = sink.events().iter().map(|e| e.kind_tag()).collect();
        assert_eq!(
            tags,
            vec!["step_skipped", "step_begin", "command_tx", "measurement", "step_end"]
        );
        assert!(
            sink.events()[0].payload["reason"]
                .as_str()
                .unwrap()
                .contains("filter not met"),
            "{:#?}",
            sink.events()[0]
        );
    }

    #[test]
    fn a_placeholder_nothing_initialized_is_refused_not_sent_half_resolved() {
        // `scanned_sn` compiles (the vendor seeds it), but a run that never
        // scanned a traveler has no value for it: the step is refused in the
        // journal, never dispatched with a hole in its parameter.
        let yaml = r#"
recipes:
  - id: traveler
    steps:
      - op: measure
        tid: LOT
        function: MCU.GetInfo
        param1: "[[scanned_sn]]"
    evidence: [site]
"#;
        let plan = plan_from(yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = ScriptedMeasure {
            replies: vec![Some("x".into())],
            calls: Vec::new(),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(!result.all_passed());
        assert!(backend.calls.is_empty(), "nothing reached the device");
        assert_eq!(
            result.outcomes[0].1.tag(),
            "refused",
            "a refusal is distinct from a failure"
        );
        assert!(sink.events()[0].payload["reason"]
            .as_str()
            .unwrap()
            .contains("never initialized"));
    }

    #[test]
    fn an_unscripted_function_is_refused_rather_than_answered_with_a_guess() {
        // MCU.SendCmd is in the vendor's vocabulary but not scripted by this
        // build: the journal must say so, and the run must not pass.
        let yaml = MEASURE_PLAN_YAML.replace("function: MCU.selfcheck", "function: MCU.SendCmd");
        let plan = plan_from(&yaml);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: None,
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(!result.all_passed());
        assert_eq!(result.outcomes[0].1.tag(), "refused");
        assert!(
            result.outcomes[0].1.reason().unwrap().contains("not scripted"),
            "{:?}",
            result.outcomes[0].1.reason()
        );
        // And it is a refusal, not a DUT failure: the summary stays empty.
        assert!(result.fail_items.is_empty());
        assert_eq!(result.summary(), "");
    }

    /// The shipped template, compiled and run exactly as the station runs it.
    /// The test is the template: if the file drifts from what the SIM backend
    /// can do, this fails before an operator ever sees it.
    const TEMPLATE: &str = include_str!("../../../examples/recipes/mcu_info_selftest.yaml");

    #[test]
    fn the_shipped_template_runs_end_to_end_on_the_sim_backend() {
        let plan = plan_from(TEMPLATE);
        let mut sink = EventSink::new("R1", "A1");
        let mut backend = SimBackend {
            session: bpic_sim::SimCygSession::new(Scenario::Ok),
            expected_sn: Some("SIM-FIX-0001"),
        };
        let result = execute(&plan, &mut backend, &mut sink, None).unwrap();
        assert!(result.all_passed(), "{:?}", result.first_failure());
        // SELF_TEST judged 1..1, the two info reads captured their values.
        let ends: Vec<_> = sink
            .events()
            .iter()
            .filter(|e| e.kind_tag() == "step_end")
            .collect();
        assert_eq!(ends.len(), 3);
        assert_eq!(ends[0].payload["value"], "1");
        assert_eq!(ends[1].payload["value"], "SIM-MCU-0001");
        assert_eq!(ends[2].payload["value"], "SIM_MCU_20260923");
        // The lint allow-list and the backend agree on the template's functions.
        let diags = bpic_flow::lint(
            &bpic_flow::compile_yaml(TEMPLATE).unwrap().into_iter().next().unwrap(),
            crate::R1_CAPABILITIES,
            crate::R1_RULES,
            crate::R1_FUNCTIONS,
        );
        assert!(diags.is_empty(), "{diags:?}");
    }
}
