//! Typed domain: event envelope, identities, verdicts.
//! Boundary rule (plan §2): no device commands, no live I/O here.

pub mod clock;
pub mod event;
pub mod identity;
pub mod verdict;

pub const SCHEMA_VERSION: u32 = 1;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

/// sha256 of canonical JSON — used for payload digests and idempotency keys.
///
/// # Errors
///
/// Propagates a serialization failure. This is deliberately *not* swallowed:
/// a digest of "nothing" would collide with every other undigestable payload,
/// and `station_io::dedupe` would then drop distinct events as duplicates.
pub fn digest(payload: &serde_json::Value) -> std::result::Result<String, serde_json::Error> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(payload)?);
    Ok(hex::encode(h.finalize()))
}
