//! Shared logic for the `bpic` CLI and integration tests (plan §4/§6).
//! R1 offline surface; the one narrow exception is [`uart_test`] — the
//! Windows engineering probe (read-only allow-list, no recipe, no journal).

pub mod durable;
/// MCU device config + liveness probe (the console's MCU pane; the single
/// definition of ONLINE for a WIB/TIB link).
pub mod mcu;
pub mod mcp;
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

/// Capability keys the R1 engine recognizes (flow lint allow-list).
///
/// The executor refuses anything not listed here, so this list is also the
/// statement of what the build can actually do — not what a recipe may wish for.
pub const R1_CAPABILITIES: &[&str] = &[
    "fixture.identity.read",
    "chip.identity.read",
    "calibration.status.read",
];

/// Validation rules the R1 executor can apply (flow lint is capability-only;
/// `tools::lint` checks both lists so an unknown rule cannot reach a journal).
pub const R1_RULES: &[&str] = &["station_profile.expected_fixture", "calibration.required"];

/// Measure functions the R1 backends implement (flow lint allow-list for
/// `op: measure` items), spelled as the CYG plans spell them and compared
/// case-insensitively, as the vendor does. The rest of the vendor's FUNCTION
/// vocabulary (MCU.SendCmd, bpicSip.*, SFC.*, …) is refused by lint until a
/// backend scripts it — this list is the statement of what the build can do,
/// never what a recipe may wish for.
pub const R1_FUNCTIONS: &[&str] = &["MCU.selfcheck", "MCU.GetInfo", "fixture.delay"];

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
