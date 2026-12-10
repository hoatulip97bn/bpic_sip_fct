//! Python plugin host contract (plan §1, Rev 5 G1): SDK↔engine version
//! negotiation and envelope schema gating. Process management (spawn,
//! stdin/stdout JSON Lines, crash isolation) lands with X2; this crate
//! fixes the handshake rules first so plugins and engine agree.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SdkVersion {
    pub major: u16,
    pub minor: u16,
}

impl SdkVersion {
    pub fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

impl std::fmt::Display for SdkVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Inclusive supported range the engine advertises at worker start.
#[derive(Debug, Clone, Copy)]
pub struct SupportedRange {
    pub min: SdkVersion,
    pub max: SdkVersion,
}

#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    #[error("worker sdk {worker} outside engine supported range {min}..={max}")]
    OutOfRange {
        worker: SdkVersion,
        min: SdkVersion,
        max: SdkVersion,
    },
    #[error("major version mismatch: engine {engine}, worker {worker} (breaking change requires a new profile bundle)")]
    MajorMismatch { engine: u16, worker: u16 },
}

/// G1 handshake: a worker outside the engine's range is rejected before any
/// production event is accepted. Major must match exactly; minor is ranged.
pub fn negotiate(range: &SupportedRange, worker: &SdkVersion) -> Result<SdkVersion, SdkError> {
    if worker.major != range.min.major || worker.major != range.max.major {
        return Err(SdkError::MajorMismatch {
            engine: range.min.major,
            worker: worker.major,
        });
    }
    if *worker < range.min || *worker > range.max {
        return Err(SdkError::OutOfRange {
            worker: *worker,
            min: range.min,
            max: range.max,
        });
    }
    Ok(*worker)
}

/// Hello message exchanged at worker start (stdout protocol only).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerHello {
    pub sdk_version: SdkVersionDto,
    pub plugin: String,
    /// sha256 of the plugin source bundle, for the journal evidence record.
    pub bundle_digest: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SdkVersionDto {
    pub major: u16,
    pub minor: u16,
}

impl From<SdkVersionDto> for SdkVersion {
    fn from(d: SdkVersionDto) -> Self {
        Self {
            major: d.major,
            minor: d.minor,
        }
    }
}

/// Envelope schema gating: engine accepts only schema versions within its
/// supported window; anything else is rejected, never coerced.
pub fn check_envelope_schema(
    found: u32,
    supported_min: u32,
    supported_max: u32,
) -> Result<(), String> {
    if found < supported_min || found > supported_max {
        Err(format!(
            "envelope schema_version {found} outside supported {supported_min}..={supported_max}"
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range() -> SupportedRange {
        SupportedRange {
            min: SdkVersion::new(1, 0),
            max: SdkVersion::new(1, 4),
        }
    }

    #[test]
    fn in_range_accepted() {
        assert!(negotiate(&range(), &SdkVersion::new(1, 0)).is_ok());
        assert!(negotiate(&range(), &SdkVersion::new(1, 4)).is_ok());
        assert!(negotiate(&range(), &SdkVersion::new(1, 2)).is_ok());
    }

    #[test]
    fn out_of_range_rejected() {
        assert!(matches!(
            negotiate(&range(), &SdkVersion::new(1, 5)),
            Err(SdkError::OutOfRange { .. })
        ));
        assert!(matches!(
            negotiate(&range(), &SdkVersion::new(2, 0)),
            Err(SdkError::MajorMismatch { .. })
        ));
    }

    #[test]
    fn schema_gate() {
        assert!(check_envelope_schema(1, 1, 2).is_ok());
        assert!(check_envelope_schema(3, 1, 2).is_err());
        assert!(check_envelope_schema(0, 1, 2).is_err());
    }
}
