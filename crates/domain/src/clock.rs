//! Dual-clock policy (Rev 5 G6): monotonic timestamps are authoritative for
//! ordering and deadlines; wall clock is a labeled observation time. Wall
//! jumps are detected and flagged, never silently absorbed.

/// A reading of both clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamps {
    /// Monotonic ms since process start.
    pub mono_ms: u64,
    /// Wall clock, epoch seconds.
    pub wall_s: u64,
}

/// Observes the sequence of timestamps and flags jumps.
///
/// Rule: a backward wall move greater than `jump_threshold_s` while monotonic
/// time advanced, or a forward jump beyond the threshold, marks the reading.
/// The flag inhibits silent sort authorization at the station level; the
/// journal records it per event (`clock_jump`).
#[derive(Debug)]
pub struct ClockObserver {
    last: Option<Timestamps>,
    jump_threshold_s: u64,
}

impl ClockObserver {
    pub fn new(jump_threshold_s: u64) -> Self {
        Self {
            last: None,
            jump_threshold_s,
        }
    }

    /// Record a reading; returns true when this reading is flagged as a jump.
    pub fn observe(&mut self, ts: Timestamps) -> bool {
        let mut jump = false;
        if let Some(last) = self.last {
            if ts.mono_ms >= last.mono_ms {
                let delta = ts.wall_s as i64 - last.wall_s as i64;
                if delta.unsigned_abs() > self.jump_threshold_s {
                    jump = true;
                }
            }
            // Mono going backwards is impossible within a process; a producer
            // that emits it is broken — treat as a jump for visibility.
            else {
                jump = true;
            }
        }
        self.last = Some(ts);
        jump
    }
}

/// Live clock source (platform wiring for R1; tests inject fake readings).
pub fn now() -> Timestamps {
    use std::sync::OnceLock;
    use std::time::{SystemTime, UNIX_EPOCH};
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    Timestamps {
        mono_ms: start.elapsed().as_millis() as u64,
        wall_s: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_clock_no_jump() {
        let mut o = ClockObserver::new(2);
        assert!(!o.observe(Timestamps {
            mono_ms: 0,
            wall_s: 100
        }));
        assert!(!o.observe(Timestamps {
            mono_ms: 10,
            wall_s: 101
        }));
        assert!(!o.observe(Timestamps {
            mono_ms: 20,
            wall_s: 100
        })); // 1s back, under threshold
    }

    #[test]
    fn backward_and_forward_jumps_flagged() {
        let mut o = ClockObserver::new(2);
        o.observe(Timestamps {
            mono_ms: 0,
            wall_s: 1000,
        });
        assert!(o.observe(Timestamps {
            mono_ms: 10,
            wall_s: 900
        })); // -100s
        assert!(o.observe(Timestamps {
            mono_ms: 20,
            wall_s: 5000
        })); // +4100s
    }

    #[test]
    fn monotonic_backwards_flagged() {
        let mut o = ClockObserver::new(2);
        o.observe(Timestamps {
            mono_ms: 100,
            wall_s: 1000,
        });
        assert!(o.observe(Timestamps {
            mono_ms: 50,
            wall_s: 1001
        }));
    }

    #[test]
    fn live_clock_advances() {
        let a = now();
        let b = now();
        assert!(b.mono_ms >= a.mono_ms);
        assert!(b.wall_s >= a.wall_s);
    }
}
