//! Shared logic for the `bpic` CLI and integration tests (plan §4/§6).
//! R1 offline surface; the narrow exceptions are [`uart_test`] — the Windows
//! engineering probe (read-only allow-list, no recipe, no journal) — and
//! [`live`], the hardware step backend that runs the same plan over a real
//! UART. See each module's docs for what it is allowed to touch.

pub mod durable;
/// The live (hardware) step backend: the recipe's measure vocabulary over a
/// real UART, journaled in the same shape as [`step`]'s sim backend. Not yet
/// reachable from `bpic run` — the mode wiring is the next change; the
/// module is tested offline against a scripted port.
pub mod live;
/// MCU device config + liveness probe (the console's MCU pane; the single
/// definition of ONLINE for a WIB/TIB link).
pub mod mcu;
pub mod mcp;
pub mod paths;
pub mod persist;
pub mod result;
pub mod session;
/// The step executor: recipe → steps → events.
pub mod step;
pub mod tools;
/// The interactive station console (`bpic tui`).
pub mod tui;
pub mod uart_log;
/// Live UART probe for the WIB fixture port (`uart-test` subcommand).
/// Engineering evidence gathering only — see the module docs for the gate.
pub mod uart_test;
/// Station user accounts (`<data-dir>/users.toml`) for the console's
/// engineer gate — see the module docs for the credential model.
pub mod users;

/// Capability keys the R1 engine recognizes (flow lint allow-list).
///
/// The executor refuses anything not listed here, so this list is also the
/// statement of what the build can actually do — not what a recipe may wish for.
pub const R1_CAPABILITIES: &[&str] = &[
    "fixture.identity.read",
    "chip.identity.read",
    "calibration.status.read",
];

/// Validation rules the R1 executor can apply. Flow lint checks this list too,
/// so an unknown rule cannot reach a journal.
pub const R1_RULES: &[&str] = &["station_profile.expected_fixture", "calibration.required"];

/// Measure functions the R1 backends implement (flow lint allow-list for
/// `op: measure` items), spelled as the CYG plans spell them and compared
/// case-insensitively, as the vendor does. The rest of the vendor's FUNCTION
/// vocabulary (MCU.SendCmd, bpicSip.*, SFC.*, …) is refused by lint until a
/// backend scripts it — this list is the statement of what the build can do,
/// never what a recipe may wish for.
pub const R1_FUNCTIONS: &[&str] = &["MCU.selfcheck", "MCU.GetInfo", "fixture.delay"];

/// Station operating modes. The console always shows the active one (header
/// badge) and the `M` picker lists every mode with what it would need — so
/// "how do I switch modes?" is answered by the UI itself, not by a manual.
///
/// The console serves SIM. ONLINE is wired for headless runs — `bpic run
/// --mode online` (Windows; the fixture link comes from `mcu_devices.toml`)
/// — but the console's own runs stay SIM until live runs are wired into the
/// console worker: the MCU poll sweep owns each port during a sweep, and
/// sharing one port between sweep and run needs a design, not a flag. The
/// picker refuses ONLINE with that reason — a refusal is a message, never a
/// silent downgrade. When console live runs land, that mode's
/// [`StationMode::availability`] changes here, and leaving SIM then becomes
/// an engineer action (sign-in required), because it is no longer a harmless
/// switch.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum StationMode {
    #[default]
    Sim,
    Online,
    Offline,
    Calibration,
}

/// Whether this build can serve a mode and, when it cannot, the honest
/// reason — a refusal message, never a dead end.
#[derive(Debug, PartialEq, Eq)]
pub enum ModeAvailability {
    /// The build serves this mode: it may be selected.
    Served,
    /// The build cannot serve this mode. The string is what the picker and
    /// the status line show.
    Refused(&'static str),
}

impl StationMode {
    pub const ALL: [StationMode; 4] = [
        StationMode::Sim,
        StationMode::Online,
        StationMode::Offline,
        StationMode::Calibration,
    ];

    /// The badge shown in the header and picker — text, never colour alone.
    pub fn badge(&self) -> &'static str {
        match self {
            StationMode::Sim => "SIM",
            StationMode::Online => "ONLINE",
            StationMode::Offline => "OFFLINE",
            StationMode::Calibration => "CALIBRATION",
        }
    }

    /// The short reason shown beside a refused mode in the picker.
    fn refusal_short(&self) -> &'static str {
        match self {
            StationMode::Online => {
                "console runs stay SIM; `bpic run --mode online` serves live runs"
            }
            StationMode::Offline => "no hardware link; runs stay sim-only (plan §4)",
            StationMode::Calibration => "calibration flow not scripted in this build",
            StationMode::Sim => "",
        }
    }

    /// The machine-readable tag persisted in session state.
    pub fn tag(&self) -> &'static str {
        match self {
            StationMode::Sim => "sim",
            StationMode::Online => "online",
            StationMode::Offline => "offline",
            StationMode::Calibration => "calibration",
        }
    }

    pub fn from_tag(tag: &str) -> Option<StationMode> {
        match tag {
            "sim" => Some(StationMode::Sim),
            "online" => Some(StationMode::Online),
            "offline" => Some(StationMode::Offline),
            "calibration" => Some(StationMode::Calibration),
            _ => None,
        }
    }

    pub fn availability(&self) -> ModeAvailability {
        match self {
            StationMode::Sim => ModeAvailability::Served,
            other => ModeAvailability::Refused(other.refusal_short()),
        }
    }
}

/// Map CLI scenario names to sim scenarios.
pub fn scenario_from(name: &str) -> Result<bpic_sim::Scenario, String> {
    use bpic_sim::Scenario;
    match name {
        "ok" => Ok(Scenario::Ok),
        "missing-suffix" => Ok(Scenario::MissingSuffix),
        "wrong-fixture" => Ok(Scenario::WrongFixture),
        "partial-frame" => Ok(Scenario::PartialFrame),
        "uncalibrated" => Ok(Scenario::Uncalibrated),
        other => Err(format!("unknown scenario {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_tags_round_trip() {
        for m in StationMode::ALL {
            assert_eq!(StationMode::from_tag(m.tag()), Some(m));
        }
        assert_eq!(StationMode::from_tag("SIM"), None); // tags are exact, case matters
        assert_eq!(StationMode::from_tag("prod"), None);
    }

    #[test]
    fn only_sim_is_served_and_every_refusal_explains_itself() {
        assert_eq!(StationMode::Sim.availability(), ModeAvailability::Served);
        for m in [StationMode::Online, StationMode::Offline, StationMode::Calibration] {
            match m.availability() {
                ModeAvailability::Refused(reason) => assert!(
                    reason.len() > 10,
                    "{} refusal must be a real explanation, got {reason:?}",
                    m.badge()
                ),
                ModeAvailability::Served => panic!("{} must not be served by R1", m.badge()),
            }
        }
    }

    #[test]
    fn badges_are_distinct_words() {
        let badges: Vec<_> = StationMode::ALL.iter().map(|m| m.badge()).collect();
        for (i, a) in badges.iter().enumerate() {
            for b in &badges[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}

