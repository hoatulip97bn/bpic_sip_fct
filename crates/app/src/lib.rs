//! Shared logic for the `bpic` CLI and integration tests (plan §4/§6).
//! R1 offline surface only; no live I/O paths exist yet.

pub mod durable;
pub mod mcp;
pub mod session;
pub mod tools;

/// Capability keys the R1 engine recognizes (flow lint allow-list).
pub const R1_CAPABILITIES: &[&str] = &["fixture.identity.read", "chip.identity.read"];

/// Map CLI scenario names to sim scenarios.
pub fn scenario_from(name: &str) -> Result<bpic_sim::Scenario, String> {
    use bpic_sim::Scenario;
    match name {
        "ok" => Ok(Scenario::Ok),
        "missing-suffix" => Ok(Scenario::MissingSuffix),
        "wrong-fixture" => Ok(Scenario::WrongFixture),
        "partial-frame" => Ok(Scenario::PartialFrame),
        other => Err(format!("unknown scenario {other}")),
    }
}
