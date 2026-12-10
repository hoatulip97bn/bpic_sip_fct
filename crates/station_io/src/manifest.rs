//! Runtime manifest (plan §1, Rev 5 G1/G7 evidence): pins the engine, the
//! negotiated SDK version, the envelope schema and the digests of every bundle
//! that took part in a run, so an edited profile or recipe is detectable
//! afterwards and a rejected update can be rolled back as a unit.
//!
//! Topology and calibration are deliberately *absent* here: they come from the
//! signed station inventory (R0 input) and are never inferred or hardcoded
//! (cross-check D3: 8 vs 16 sockets is unresolved).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use bpic_domain::Result;

/// sha256 of a file's bytes, hex-encoded (bundle digests, plan §1).
pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(sha256_bytes(&bytes))
}

/// sha256 of in-memory bytes, hex-encoded.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

/// A pinned bundle: what was used, and its digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleRef {
    pub name: String,
    pub sha256: String,
}

/// Storage evidence recorded with the run (G2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageEvidence {
    pub path: PathBuf,
    /// Which probe answered, or why none could.
    pub probe: String,
    pub free_bytes: Option<u64>,
    pub policy_min_bytes: u64,
}

/// Everything a run pinned. Written once next to the journal before the first
/// production event; a mismatch against this file blocks activation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeManifest {
    pub schema_version: u32,
    pub engine_version: String,
    /// Negotiated plugin SDK version (G1) — the value the engine accepted.
    pub sdk_version: String,
    /// `sim` today; `eng`/`prod` are unwired in this slice.
    pub mode: String,
    /// Adapter selected by the signed profile, never probed live.
    pub adapter: String,
    pub recipe: BundleRef,
    /// Handler bundle, if one was loaded (G4 checksum set enforced at load).
    pub handler_profile: Option<BundleRef>,
    /// Layout-safe UI bundle, if one was loaded (G5).
    pub ui_profile: Option<BundleRef>,
    pub journal: PathBuf,
    /// Socket/fixture topology: always `unverified` until R0 station inventory.
    pub topology: String,
    pub storage: StorageEvidence,
}

impl RuntimeManifest {
    /// Manifest path for a journal: `<journal>.manifest.json`.
    pub fn path_for(journal: &Path) -> PathBuf {
        let mut p = journal.as_os_str().to_os_string();
        p.push(".manifest.json");
        PathBuf::from(p)
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        // The manifest sits beside the journal, so it is refused under exactly
        // the same condition (G2): an absent directory is reported, never made.
        if let Some(dir) = crate::containing_dir(path) {
            if !dir.is_dir() {
                return Err(Box::new(crate::JournalError::AbsentDirectory(
                    dir.display().to_string(),
                )));
            }
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text)?;
        Ok(())
    }

    /// Load and schema-check a manifest written by this version.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let m: Self = serde_json::from_str(&text)?;
        if m.schema_version != bpic_domain::SCHEMA_VERSION {
            return Err(format!(
                "manifest schema_version {} not supported (expected {})",
                m.schema_version,
                bpic_domain::SCHEMA_VERSION
            )
            .into());
        }
        Ok(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RuntimeManifest {
        RuntimeManifest {
            schema_version: bpic_domain::SCHEMA_VERSION,
            engine_version: "0.1.0".into(),
            sdk_version: "1.0".into(),
            mode: "sim".into(),
            adapter: "cyg".into(),
            recipe: BundleRef {
                name: "fixture_identity".into(),
                sha256: sha256_bytes(b"id"),
            },
            handler_profile: None,
            ui_profile: None,
            journal: PathBuf::from("/tmp/j.jsonl"),
            topology: "unverified".into(),
            storage: StorageEvidence {
                path: PathBuf::from("/tmp"),
                probe: "statvfs".into(),
                free_bytes: Some(10),
                policy_min_bytes: 1,
            },
        }
    }

    #[test]
    fn manifest_roundtrips_and_is_pinned() {
        let dir = std::env::temp_dir().join(format!("bpic-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = RuntimeManifest::path_for(&dir.join("j.jsonl"));
        let m = sample();
        m.write(&path).unwrap();
        let back = RuntimeManifest::read(&path).unwrap();
        assert_eq!(m, back);
        assert_eq!(back.sdk_version, "1.0");
        assert_eq!(back.topology, "unverified");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn digest_is_content_addressed() {
        assert_eq!(sha256_bytes(b"abc"), sha256_bytes(b"abc"));
        assert_ne!(sha256_bytes(b"abc"), sha256_bytes(b"abd"));
        assert_eq!(sha256_bytes(b"").len(), 64);
    }
}
