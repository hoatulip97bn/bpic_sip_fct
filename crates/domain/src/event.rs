//! Versioned run-event envelope (plan §1 plugin contract).
//! Envelope fields are fixed by schema; payloads are per-kind typed JSON.

use serde::{Deserialize, Serialize};

use crate::clock::{self, ClockObserver, Timestamps};
use crate::{digest, SCHEMA_VERSION};

/// Wall-clock movement, in seconds, that counts as a jump (Rev 5 G6).
/// Larger than ordinary NTP slewing, small enough to catch a manual clock
/// change that could corrupt sort ordering; the station profile overrides it
/// in production.
pub const DEFAULT_JUMP_THRESHOLD_S: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    RunStarted,
    StationState,
    CommandTx,
    CommandRx,
    Measurement,
    Verdict,
    RunFinished,
    ErrorRaised,
    SafeDown,
    /// G9: trace bytes evicted to respect the per-run cap or station quota.
    /// The disposition is journaled, never dropped silently.
    TraceEvicted,
    /// G2: a storage check refused new work (below threshold or unknown).
    StorageRefused,
    /// A step is about to run. Vendor flows both have this boundary (Trantest
    /// `stepLabel`, CYG `TESTNAME`); without it a journal records frames but no
    /// steps, so per-step logging, results, debugging and skipping have nothing
    /// to attach to.
    StepBegin,
    /// The step finished; payload carries the outcome (`pass`/`fail`/`refused`).
    StepEnd,
    /// The step was deliberately not run, with the reason. A skipped step is a
    /// recorded fact, never a silent omission (vendor `bSkip`/`SKIP` column).
    StepSkipped,
}

/// Which step an event belongs to.
///
/// Every event of a run names its step, so a journal can be grouped by step
/// without inferring grouping from ordering. `index` is the 0-based position in
/// the compiled recipe; `name` is the step's authoring name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRef {
    pub name: String,
    pub index: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    pub schema_version: u32,
    /// Negotiated plugin SDK version (Rev 5 G1); None until a worker session
    /// is open. Pinned in the runtime manifest for production runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_version: Option<String>,
    pub event_id: String,
    pub run_id: String,
    pub attempt_id: String,
    pub site: u16,
    pub kind: EventKind,
    /// Monotonic milliseconds (host boot reference); authoritative for ordering.
    pub ts_mono_ms: u64,
    /// Wall clock RFC3339-ish seconds; labeled, never authoritative for ordering.
    pub ts_wall: String,
    /// True when a wall-clock jump was detected between events.
    #[serde(default)]
    pub clock_jump: bool,
    pub payload: serde_json::Value,
}

/// Key the step identity is stamped under in a payload.
pub const STEP_KEY: &str = "step";
/// Key the step position is stamped under in a payload.
pub const STEP_INDEX_KEY: &str = "step_index";

impl RunEvent {
    /// Idempotency key (plan review G7): run + attempt + site + kind + payload digest.
    ///
    /// # Errors
    ///
    /// When the payload cannot be serialized; the caller must refuse rather
    /// than fall back to a digest that is not payload-specific.
    pub fn idempotency_key(&self) -> Result<String, serde_json::Error> {
        Ok(format!(
            "{}/{}/{}/{}/{}",
            self.run_id,
            self.attempt_id,
            self.site,
            self.kind_tag(),
            digest(&self.payload)?
        ))
    }

    /// Wire name of this event's kind. See [`EventKind::kind_tag`].
    pub fn kind_tag(&self) -> &'static str {
        self.kind.kind_tag()
    }
}

impl EventKind {
    /// The wire name of this kind — the string that appears in a journal.
    pub fn kind_tag(self) -> &'static str {
        match self {
            EventKind::RunStarted => "run_started",
            EventKind::StationState => "station_state",
            EventKind::CommandTx => "command_tx",
            EventKind::CommandRx => "command_rx",
            EventKind::Measurement => "measurement",
            EventKind::Verdict => "verdict",
            EventKind::RunFinished => "run_finished",
            EventKind::ErrorRaised => "error_raised",
            EventKind::SafeDown => "safe_down",
            EventKind::TraceEvicted => "trace_evicted",
            EventKind::StorageRefused => "storage_refused",
            EventKind::StepBegin => "step_begin",
            EventKind::StepEnd => "step_end",
            EventKind::StepSkipped => "step_skipped",
        }
    }

    /// Every kind this engine can emit, in schema order.
    ///
    /// The published schema and this list are two copies of one fact, so the
    /// tests compare them rather than trusting either.
    pub const ALL: &[EventKind] = &[
        EventKind::RunStarted,
        EventKind::StationState,
        EventKind::CommandTx,
        EventKind::CommandRx,
        EventKind::Measurement,
        EventKind::Verdict,
        EventKind::RunFinished,
        EventKind::ErrorRaised,
        EventKind::SafeDown,
        EventKind::TraceEvicted,
        EventKind::StorageRefused,
        EventKind::StepBegin,
        EventKind::StepEnd,
        EventKind::StepSkipped,
    ];

    pub fn all_tags() -> Vec<&'static str> {
        Self::ALL.iter().map(|k| k.kind_tag()).collect()
    }
}

impl StepRef {
    /// Stamp a step identity onto a payload.
    ///
    /// Never overwrites a value the caller already set: an explicit `step` in a
    /// payload is evidence of what the author meant, and this is only here so an
    /// omission cannot masquerade as a deliberate name.
    pub fn stamp(&self, payload: &mut serde_json::Value) {
        let Some(obj) = payload.as_object_mut() else {
            return;
        };
        obj.entry(STEP_KEY.to_string())
            .or_insert_with(|| serde_json::Value::String(self.name.clone()));
        obj.entry(STEP_INDEX_KEY.to_string())
            .or_insert_with(|| serde_json::json!(self.index));
    }
}

/// Builder that stamps schema_version and defaults.
///
/// Every event carries both clocks (G6): the monotonic reading is authoritative
/// for ordering and deadlines, the wall clock is a labeled observation time, and
/// a detected wall jump is flagged on the event instead of being absorbed.
pub struct EventBuilder {
    pub run_id: String,
    pub attempt_id: String,
    pub sdk_version: Option<String>,
    step: Option<StepRef>,
    seq: u64,
    clock: ClockObserver,
}

impl EventBuilder {
    pub fn new(run_id: impl Into<String>, attempt_id: impl Into<String>) -> Self {
        Self::with_clock(
            run_id,
            attempt_id,
            ClockObserver::new(DEFAULT_JUMP_THRESHOLD_S),
        )
    }

    /// Use an explicit observer, e.g. one configured from the station profile.
    pub fn with_clock(
        run_id: impl Into<String>,
        attempt_id: impl Into<String>,
        clock: ClockObserver,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            attempt_id: attempt_id.into(),
            sdk_version: None,
            step: None,
            seq: 0,
            clock,
        }
    }

    /// Declare which step subsequent events belong to.
    ///
    /// The step is stamped into every payload from this point on, so a step's
    /// events can be collected as a group instead of being reconstructed from
    /// ordering — which is what makes a per-step log, a per-step result, and a
    /// per-step debug pause all the same piece of data.
    pub fn with_step(&mut self, step: StepRef) -> &mut Self {
        self.step = Some(step);
        self
    }

    /// Leave the step context (for events about the run, not a step).
    pub fn clear_step(&mut self) -> &mut Self {
        self.step = None;
        self
    }

    /// Record the negotiated SDK version (G1) on subsequent events.
    pub fn with_sdk_version(&mut self, v: impl Into<String>) -> &mut Self {
        self.sdk_version = Some(v.into());
        self
    }

    pub fn event(&mut self, site: u16, kind: EventKind, payload: serde_json::Value) -> RunEvent {
        self.event_at(clock::now(), site, kind, payload)
    }

    /// Stamp an event from an explicit reading. Tests inject fake readings;
    /// production uses `event`, which reads the live clock.
    pub fn event_at(
        &mut self,
        ts: Timestamps,
        site: u16,
        kind: EventKind,
        payload: serde_json::Value,
    ) -> RunEvent {
        let jump = self.clock.observe(ts);
        self.seq += 1;
        let mut payload = payload;
        if let Some(step) = &self.step {
            step.stamp(&mut payload);
        }
        RunEvent {
            schema_version: SCHEMA_VERSION,
            sdk_version: self.sdk_version.clone(),
            event_id: format!("{}-{:06}", self.run_id, self.seq),
            run_id: self.run_id.clone(),
            attempt_id: self.attempt_id.clone(),
            site,
            kind,
            ts_mono_ms: ts.mono_ms,
            ts_wall: ts.wall_s.to_string(),
            clock_jump: jump,
            payload,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_serializes_with_schema_version() {
        let mut b = EventBuilder::new("R1", "A1");
        let e = b.event(
            3,
            EventKind::Measurement,
            serde_json::json!({"key": "fixture.sn"}),
        );
        assert_eq!(e.schema_version, SCHEMA_VERSION);
        let s = serde_json::to_string(&e).unwrap();
        assert!(s.contains("\"schema_version\":1"));
        assert!(s.contains("\"site\":3"));
    }

    #[test]
    fn events_carry_both_clocks() {
        let mut b = EventBuilder::new("R1", "A1");
        let e = b.event(0, EventKind::RunStarted, serde_json::json!({}));
        assert!(e.ts_mono_ms <= clock::now().mono_ms);
        assert!(!e.ts_wall.is_empty());
        assert!(!e.clock_jump);
    }

    #[test]
    fn wall_jump_is_flagged_on_the_event() {
        // G6: a jump is recorded per event, never absorbed, because it inhibits
        // silent sort authorization downstream.
        let mut b = EventBuilder::with_clock("R1", "A1", ClockObserver::new(2));
        let first = b.event_at(
            Timestamps {
                mono_ms: 0,
                wall_s: 1_000,
            },
            0,
            EventKind::RunStarted,
            serde_json::json!({}),
        );
        assert!(!first.clock_jump);
        let jumped = b.event_at(
            Timestamps {
                mono_ms: 10,
                wall_s: 900,
            },
            0,
            EventKind::Measurement,
            serde_json::json!({}),
        );
        assert!(jumped.clock_jump);
        // Ordering still uses the monotonic clock, which stayed forward.
        assert!(jumped.ts_mono_ms > first.ts_mono_ms);
    }

    #[test]
    fn step_identity_is_stamped_on_every_event_of_the_step() {
        let mut b = EventBuilder::new("R1", "A1");
        let step = StepRef {
            name: "fixture_sn".to_string(),
            index: 0,
        };
        b.with_step(step.clone());
        let e = b.event(0, EventKind::CommandTx, serde_json::json!({"cmd": "X"}));
        assert_eq!(e.payload["step"], "fixture_sn");
        assert_eq!(e.payload["step_index"], 0);

        // Events outside a step carry no step identity, rather than a stale one.
        b.clear_step();
        let outside = b.event(0, EventKind::RunFinished, serde_json::json!({}));
        assert!(outside.payload.get(STEP_KEY).is_none());
    }

    #[test]
    fn a_payload_speaking_for_itself_keeps_its_own_step_name() {
        let mut payload = serde_json::json!({"step": "vendor_label"});
        StepRef {
            name: "internal_name".to_string(),
            index: 7,
        }
        .stamp(&mut payload);
        // The index is filled in, the author's name is not overwritten.
        assert_eq!(payload["step"], "vendor_label");
        assert_eq!(payload["step_index"], 7);
    }

    #[test]
    fn idempotency_key_stable_and_payload_sensitive() {
        let mut b = EventBuilder::new("R1", "A1");
        let e1 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 1}));
        let e2 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 1}));
        let e3 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 2}));
        assert_eq!(e1.idempotency_key().unwrap(), e2.idempotency_key().unwrap());
        assert_ne!(e1.idempotency_key().unwrap(), e3.idempotency_key().unwrap());
    }
}
