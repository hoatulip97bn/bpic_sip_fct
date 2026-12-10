//! Typed fixture/chip identity — parsed, never inferred from raw bytes here.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureIdentity {
    pub vendor: String,
    pub model: String,
    pub serial: String,
    pub firmware: Option<String>,
    /// Raw response bytes, UTF-8-lossy, for evidence (plan §3 evidence rules).
    pub raw_response: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChipIdentity {
    pub part: String,
    pub lot: Option<String>,
    pub wafer: Option<String>,
    pub unit_id: Option<String>,
}
