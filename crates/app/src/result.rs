//! The result of a run, in the terms a station and a MES actually use.
//!
//! A journal answers "what happened"; this answers "did the part pass, and if
//! not where did it stop". Both vendor stations keep a summary of exactly this
//! shape — CYG's `writeSummaryLog()` prints `Test Result Summary` with
//! pass/fail/collection/incomplete counts, Trantest carries `ERRORCODE`/`SBINCODE`
//! and a `RetestFlag` per step — because the person who decides what to do next
//! does not read event streams.
//!
//! Derived from the same events as everything else here, so a summary cannot
//! claim a pass the journal does not contain.

use bpic_domain::event::RunEvent;

/// What a run amounted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunVerdict {
    /// Every step passed and the run closed.
    Pass,
    /// A step measured out of specification.
    Fail,
    /// A step could not be performed: nothing was measured, so no number may be
    /// reported as if one had been.
    Refused,
    /// The run never reached a verdict — it died, was stopped, or the journal is
    /// truncated. Reported as its own case rather than folded into fail, because
    /// "we do not know" and "it failed" send a part to different places.
    Incomplete,
}

impl Default for RunVerdict {
    /// A verdict nobody computed is not a pass.
    fn default() -> Self {
        RunVerdict::Incomplete
    }
}

impl RunVerdict {
    pub fn tag(&self) -> &'static str {
        match self {
            RunVerdict::Pass => "pass",
            RunVerdict::Fail => "fail",
            RunVerdict::Refused => "refused",
            RunVerdict::Incomplete => "incomplete",
        }
    }
}

/// A run summary, derived from a replayed journal.
///
/// The default verdict is [`RunVerdict::Incomplete`]: an uncomputed summary must
/// not read as a pass.
#[derive(Debug, Clone)]
pub struct RunSummary {
    pub run_ids: Vec<String>,
    pub events: usize,
    pub steps_total: u32,
    pub steps_passed: u32,
    pub steps_failed: u32,
    pub steps_refused: u32,
    pub steps_not_run: u32,
    pub steps_skipped: u32,
    /// First step that did not pass, as `<index>:<name>`.
    pub first_failure: Option<String>,
    pub failure_reason: Option<String>,
    pub final_state: Option<String>,
    pub verdict: RunVerdict,
    /// True when the journal holds a `run_started`, i.e. the run really began.
    pub started: bool,
    /// True when the journal holds a `run_finished`, i.e. it closed cleanly.
    pub finished: bool,
}

impl Default for RunSummary {
    fn default() -> Self {
        Self {
            run_ids: Vec::new(),
            events: 0,
            steps_total: 0,
            steps_passed: 0,
            steps_failed: 0,
            steps_refused: 0,
            steps_not_run: 0,
            steps_skipped: 0,
            first_failure: None,
            failure_reason: None,
            final_state: None,
            verdict: RunVerdict::Incomplete,
            started: false,
            finished: false,
        }
    }
}

impl RunSummary {
    pub fn is_pass(&self) -> bool {
        self.verdict == RunVerdict::Pass
    }

    /// Human-readable lines, in the order someone reads them.
    pub fn render(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "run           : {}",
                if self.run_ids.is_empty() {
                    "(none recorded)".to_string()
                } else {
                    self.run_ids.join(", ")
                }
            ),
            format!("result        : {}", self.verdict.tag()),
            format!(
                "steps         : {} passed, {} failed, {} refused, {} not run, {} skipped",
                self.steps_passed,
                self.steps_failed,
                self.steps_refused,
                self.steps_not_run,
                self.steps_skipped
            ),
        ];
        if let (Some(step), Some(reason)) = (&self.first_failure, &self.failure_reason) {
            lines.push(format!("first failure : step {step}: {reason}"));
        }
        if let Some(state) = &self.final_state {
            lines.push(format!("final state   : {state}"));
        }
        lines.push(format!(
            "journal       : {} events{}",
            self.events,
            if self.started && !self.finished {
                " (run started but never finished)"
            } else {
                ""
            }
        ));
        lines
    }
}

/// Derive a summary from replayed (de-duplicated) events.
pub fn summarise(events: &[RunEvent]) -> RunSummary {
    let mut s = RunSummary {
        events: events.len(),
        ..Default::default()
    };
    let mut verdict: Option<&str> = None;
    for e in events {
        if !s.run_ids.contains(&e.run_id) {
            s.run_ids.push(e.run_id.clone());
        }
        match e.kind_tag() {
            "run_started" => s.started = true,
            "run_finished" => {
                s.finished = true;
                s.final_state = e
                    .payload
                    .get("final_state")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
            }
            "step_begin" => s.steps_total += 1,
            "step_skipped" => s.steps_skipped += 1,
            "step_end" => {
                let outcome = e
                    .payload
                    .get("outcome")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match outcome {
                    "pass" => s.steps_passed += 1,
                    "fail" => s.steps_failed += 1,
                    "refused" => s.steps_refused += 1,
                    "not_run" => s.steps_not_run += 1,
                    _ => {}
                }
                if outcome != "pass" && s.first_failure.is_none() {
                    s.first_failure = step_label(e);
                    s.failure_reason = e
                        .payload
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                }
            }
            "verdict" => {
                if let Some(v) = e.payload.get("verdict").and_then(|v| v.as_str()) {
                    verdict = Some(v);
                }
            }
            _ => {}
        }
    }

    s.verdict = match (s.steps_refused, s.steps_failed, verdict) {
        (_, _, Some("fail")) => RunVerdict::Fail,
        (0, 0, Some("pass")) if s.finished => RunVerdict::Pass,
        (n, 0, _) if n > 0 => RunVerdict::Refused,
        (0, n, _) if n > 0 => RunVerdict::Fail,
        // A measure-only run carries no verdict event — its verdict is its
        // steps. Finished with everything that ran passed is a pass, exactly
        // how the vendor derives the sequence result from the items that ran
        // (sequencer.py). An operator stop (not_run) is never a pass.
        (0, 0, None) if s.finished && s.steps_passed > 0 && s.steps_not_run == 0 => {
            RunVerdict::Pass
        }
        _ => RunVerdict::Incomplete,
    };
    s
}

/// `"<index>:<name>"` for the step an event belongs to.
fn step_label(e: &RunEvent) -> Option<String> {
    let name = e.payload.get("step").and_then(|v| v.as_str())?;
    match e.payload.get("step_index").and_then(|v| v.as_u64()) {
        Some(i) => Some(format!("{i}:{name}")),
        None => Some(name.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpic_domain::event::{EventBuilder, EventKind, StepRef};

    fn journal() -> Vec<RunEvent> {
        let mut ev = EventBuilder::new("R-SUM", "A1");
        let mut v = vec![ev.event(0, EventKind::RunStarted, serde_json::json!({"mode": "sim"}))];
        ev.with_step(StepRef {
            name: "fixture_sn".into(),
            index: 0,
        });
        v.push(ev.event(0, EventKind::StepBegin, serde_json::json!({})));
        v.push(ev.event(
            0,
            EventKind::StepEnd,
            serde_json::json!({"outcome": "pass"}),
        ));
        ev.with_step(StepRef {
            name: "fixture_sn".into(),
            index: 1,
        });
        v.push(ev.event(0, EventKind::StepBegin, serde_json::json!({})));
        v.push(ev.event(
            0,
            EventKind::Verdict,
            serde_json::json!({"key": "fixture_sn", "verdict": "fail"}),
        ));
        v.push(ev.event(
            0,
            EventKind::StepEnd,
            serde_json::json!({"outcome": "fail", "reason": "SIM-WRONG-9999 != SIM-FIX-0001"}),
        ));
        ev.clear_step();
        v.push(ev.event(
            0,
            EventKind::RunFinished,
            serde_json::json!({"final_state": "Hold"}),
        ));
        v
    }

    #[test]
    fn a_failed_run_says_which_step_it_failed_at() {
        let s = summarise(&journal());
        assert_eq!(s.verdict, RunVerdict::Fail);
        assert_eq!(s.steps_passed, 1);
        assert_eq!(s.steps_failed, 1);
        assert_eq!(s.first_failure.as_deref(), Some("1:fixture_sn"));
        let reason = s.failure_reason.clone().unwrap_or_default();
        assert!(
            reason.contains("SIM-WRONG-9999"),
            "the reason must be carried"
        );
        assert!(!s.is_pass());
    }

    #[test]
    fn an_empty_journal_is_incomplete_never_pass() {
        // The dangerous wrong answer here is `pass`: an empty journal means the
        // run never got anywhere, and that is not a good part.
        let s = summarise(&[]);
        assert_eq!(s.verdict, RunVerdict::Incomplete);
        assert!(!s.is_pass());
        assert!(s.render().join("\n").contains("incomplete"));
    }

    #[test]
    fn a_run_that_started_and_died_is_not_reported_as_finished() {
        let mut ev = EventBuilder::new("R-DIE", "A1");
        let events = vec![ev.event(0, EventKind::RunStarted, serde_json::json!({}))];
        let s = summarise(&events);
        assert_eq!(s.verdict, RunVerdict::Incomplete);
        assert!(s.started && !s.finished);
        assert!(s.render().join("\n").contains("never finished"));
    }

    #[test]
    fn a_refusal_is_never_counted_as_a_failure() {
        // "We could not measure it" and "it measured bad" send a part to
        // different places, so they are not the same verdict.
        let mut ev = EventBuilder::new("R-REF", "A1");
        ev.with_step(StepRef {
            name: "trim".into(),
            index: 0,
        });
        let events = vec![
            ev.event(0, EventKind::RunStarted, serde_json::json!({})),
            ev.event(
                0,
                EventKind::StepEnd,
                serde_json::json!({"outcome": "refused", "reason": "no capability"}),
            ),
        ];
        let s = summarise(&events);
        assert_eq!(s.verdict, RunVerdict::Refused);
        assert_eq!(s.steps_refused, 1);
        assert_eq!(s.steps_failed, 0);
    }

    #[test]
    fn a_measure_only_run_passes_on_its_steps_alone() {
        // A plan without validate steps carries no verdict event. The vendor
        // derives the sequence result from the items that ran, so a finished
        // run with everything passed is a pass — never "incomplete".
        let mut ev = EventBuilder::new("R-MEAS", "A1");
        let mut v = vec![ev.event(0, EventKind::RunStarted, serde_json::json!({}))];
        for i in 0..3 {
            ev.with_step(StepRef {
                name: format!("item{i}"),
                index: i,
            });
            v.push(ev.event(0, EventKind::StepBegin, serde_json::json!({})));
            v.push(ev.event(
                0,
                EventKind::StepEnd,
                serde_json::json!({"outcome": "pass"}),
            ));
        }
        ev.clear_step();
        v.push(ev.event(
            0,
            EventKind::RunFinished,
            serde_json::json!({"final_state": "Done"}),
        ));
        let s = summarise(&v);
        assert_eq!(s.verdict, RunVerdict::Pass);
        assert!(s.is_pass());
    }

    #[test]
    fn an_operator_stop_is_never_a_measure_only_pass() {
        // Everything that ran passed, but the run did not complete: the gate
        // stopped a step before it ran. That is not a pass.
        let mut ev = EventBuilder::new("R-STOP", "A1");
        let events = vec![
            ev.event(0, EventKind::RunStarted, serde_json::json!({})),
            ev.event(0, EventKind::StepBegin, serde_json::json!({})),
            ev.event(
                0,
                EventKind::StepEnd,
                serde_json::json!({"outcome": "pass"}),
            ),
            ev.event(
                0,
                EventKind::StepEnd,
                serde_json::json!({"outcome": "not_run", "reason": "operator stopped"}),
            ),
            ev.event(
                0,
                EventKind::RunFinished,
                serde_json::json!({"final_state": "Hold"}),
            ),
        ];
        let s = summarise(&events);
        assert_eq!(s.verdict, RunVerdict::Incomplete);
    }
}
