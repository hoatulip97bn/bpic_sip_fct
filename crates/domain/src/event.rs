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

    pub fn kind_tag(&self) -> &'static str {
        match self.kind {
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
        }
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
            seq: 0,
            clock,
        }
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
    fn idempotency_key_stable_and_payload_sensitive() {
        let mut b = EventBuilder::new("R1", "A1");
        let e1 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 1}));
        let e2 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 1}));
        let e3 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 2}));
        assert_eq!(e1.idempotency_key().unwrap(), e2.idempotency_key().unwrap());
        assert_ne!(e1.idempotency_key().unwrap(), e3.idempotency_key().unwrap());
    }
}
