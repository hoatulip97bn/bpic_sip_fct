//! Verdict/bin vocabulary. Limits and bin tables come from the signed station
//! profile at runtime — nothing is hardcoded here (plan §1/§5).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    /// Skipped: not a pass; never rendered as a fresh reading (plan §4).
    Skipped,
    /// Invalid measurement: evidence present, value not trustworthy.
    Invalid,
    Abort,
    Hold,
}

/// "DUT PASS" is distinct from "released to sort" (plan §4). Rust owns sort
/// permission; exporters never grant it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortPermission {
    Denied,
    GrantedByPolicy,
    GrantedByHandlerAck,
}
