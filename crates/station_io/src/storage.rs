//! Storage and trace-spool policies (Rev 5 G2/G9).
//!
//! G2: the station profile carries a minimum free-disk threshold; below it
//! new runs are refused and the station Holds. The free-space probe is a
//! trait because the OS API differs per target (X1 wiring); production
//! implementations use statvfs / GetDiskFreeSpaceEx per platform.
//!
//! G9: trace spooling is bounded by a per-run cap and a station quota;
//! eviction is oldest-first, journal-recorded, and never touches
//! unacknowledged outbox entries.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use crate::manifest;

/// OS free-space probe. `None` means the platform wiring is missing or the OS
/// refused the query: preflight must then fail closed for production (plan §1:
/// fail preflight, no silent fallback).
pub trait FreeSpaceProbe {
    /// Free bytes writable by this process on the filesystem holding `path`.
    fn free_bytes(&self, path: &Path) -> Option<u64>;
    /// Short name for `bpic doctor` evidence: which API answered.
    fn source(&self) -> &'static str;
}

/// Platform probe (X1 wiring).
///
/// * unix — `statvfs(2)`, using `f_bavail * f_frsize`: bytes the station account
///   can actually write, not `f_bfree`, which counts root-reserved blocks.
/// * windows — `GetDiskFreeSpaceExW`, using the *caller-available* figure for
///   the same reason: a station account with a quota must be refused, not told
///   the volume looks roomy.
///
/// Either platform that cannot be answered reports `None`, so production
/// preflight fails closed instead of assuming there is room.
#[derive(Debug, Default)]
pub struct OsProbe;

#[cfg(unix)]
impl FreeSpaceProbe for OsProbe {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `libc::statvfs` is plain old data that `statvfs(3)` fully
        // initializes before returning 0; `assume_init` is reached only on that
        // path. `c_path` outlives the call and holds no interior NUL byte.
        let mut buf = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), buf.as_mut_ptr()) };
        if rc != 0 {
            return None;
        }
        let st = unsafe { buf.assume_init() };
        // `fsblkcnt_t` width varies by target, so the conversion stays even
        // where clippy can see it is a no-op here.
        #[allow(clippy::useless_conversion)]
        let block_size = u64::try_from(st.f_frsize).ok()?;
        #[allow(clippy::useless_conversion)]
        let avail_blocks = u64::try_from(st.f_bavail).ok()?;
        Some(block_size.saturating_mul(avail_blocks))
    }

    fn source(&self) -> &'static str {
        "statvfs"
    }
}

/// Windows free-space probe (X1 wiring).
///
/// Declared directly rather than pulled from `windows-sys`: this is one call,
/// the workspace builds offline, and the signature is small enough to keep the
/// unsafe surface auditable in one place instead of adding a dependency whose
/// only job here is this declaration.
#[cfg(windows)]
mod win32 {
    #![allow(dead_code)]

    use std::path::Path;

    use super::FreeSpaceProbe;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_available_to_caller: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    impl FreeSpaceProbe for super::OsProbe {
        fn free_bytes(&self, path: &Path) -> Option<u64> {
            use std::os::windows::ffi::OsStrExt;

            // Wide, NUL-terminated, and *lossless*: a path the OS cannot name is
            // a path whose free space we did not measure, so it is `None`.
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.contains(&0) {
                return None;
            }
            wide.push(0);

            // The other two out-params are ignored but must be valid storage:
            // the API writes all four unconditionally.
            let mut available = 0u64;
            let mut total = 0u64;
            let mut volume_free = 0u64;

            // SAFETY: `wide` is a NUL-terminated buffer of `u16` (the Windows
            // `WCHAR` width) with no interior NUL, and it outlives the call.
            // The three pointers are to distinct, live, 8-byte-aligned `u64`
            // locals, which is what `ULARGE_INTEGER` requires; nothing else is
            // reachable through them and no Rust invariant depends on their
            // previous contents.
            let ok = unsafe {
                GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut volume_free)
            };
            // BOOL: zero means failure, and a failure is "unknown", never 0 free.
            if ok == 0 {
                return None;
            }
            Some(available)
        }

        fn source(&self) -> &'static str {
            "GetDiskFreeSpaceExW"
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl FreeSpaceProbe for OsProbe {
    fn free_bytes(&self, _path: &Path) -> Option<u64> {
        None // Unknown platform: failing closed is the plan's rule.
    }

    fn source(&self) -> &'static str {
        "unavailable (no free-space probe for this platform)"
    }
}

/// Test/offline probe.
#[derive(Debug, Clone)]
pub struct StaticProbe(pub std::collections::HashMap<PathBuf, u64>);

impl FreeSpaceProbe for StaticProbe {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        self.0.get(path).copied()
    }

    fn source(&self) -> &'static str {
        "static (test)"
    }
}

#[derive(Debug, Clone)]
pub struct StoragePolicy {
    pub min_free_bytes: u64,
}

impl Default for StoragePolicy {
    /// Placeholder for the signed station profile value (R0 input): refusing
    /// new runs is safe, inventing a factory number is not.
    fn default() -> Self {
        Self {
            min_free_bytes: 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("free disk unknown at {path:?}: preflight fails closed (no silent fallback)")]
    Unknown { path: PathBuf },
    #[error(
        "journal/trace path {path:?} is absent and its parent is not a directory: mount lost?"
    )]
    Unusable { path: PathBuf },
    #[error(
        "insufficient durable storage at {path:?}: {free} bytes free, policy requires {required}"
    )]
    BelowThreshold {
        path: PathBuf,
        free: u64,
        required: u64,
    },
}

/// G2 check: preflight and every run start call this before any effect.
///
/// A missing directory is reported as [`StorageError::Unusable`] instead of
/// being handed to the probe: silently creating it would hide a lost mount,
/// which plan §7 requires to be a durable, reconciled outcome.
pub fn check_storage(
    probe: &dyn FreeSpaceProbe,
    path: &Path,
    policy: &StoragePolicy,
) -> Result<(), StorageError> {
    check_storage_evidence(probe, path, policy).map(|_| ())
}

/// Same check, plus the evidence the run pins in its manifest (G1/G2).
///
/// Recording *which* probe answered and *what* it reported is the point: a
/// later audit must be able to tell "1 GiB free" from "nobody measured".
pub fn check_storage_evidence(
    probe: &dyn FreeSpaceProbe,
    path: &Path,
    policy: &StoragePolicy,
) -> Result<manifest::StorageEvidence, StorageError> {
    let measured = if path.is_dir() {
        path.to_path_buf()
    } else {
        match crate::containing_dir(path) {
            // A missing parent would hide a lost mount: refuse, never mkdir.
            Some(parent) if parent.is_dir() => parent.to_path_buf(),
            _ => {
                return Err(StorageError::Unusable {
                    path: path.to_path_buf(),
                })
            }
        }
    };
    let free = probe.free_bytes(&measured);
    match free {
        None => Err(StorageError::Unknown {
            path: measured.clone(),
        }),
        Some(free) if free < policy.min_free_bytes => Err(StorageError::BelowThreshold {
            path: measured.clone(),
            free,
            required: policy.min_free_bytes,
        }),
        Some(_) => Ok(manifest::StorageEvidence {
            path: measured,
            probe: probe.source().to_string(),
            free_bytes: free,
            policy_min_bytes: policy.min_free_bytes,
        }),
    }
}

/// G9: bounded trace spool. Runs register; writes count against the per-run
/// cap and the station quota. Runs marked unacked-protected are never evicted.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("run '{0}' over per-run cap of {1} bytes")]
    RunCapExceeded(String, u64),
    #[error("run '{0}' was never registered with the spool: accounting must not be invented")]
    Unregistered(String),
    #[error("station trace quota exhausted; all remaining runs are outbox-protected")]
    QuotaExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Eviction {
    None,
    /// Oldest unprotected run evicted. The disposition the caller must journal
    /// names the victim *and* how much of its trace was lost.
    EvictedOldest {
        run_id: String,
        bytes: u64,
    },
}

#[derive(Debug)]
struct RunTrace {
    run_id: String,
    bytes: u64,
    protected: bool,
}

#[derive(Debug)]
pub struct TraceSpool {
    per_run_cap: u64,
    station_quota: u64,
    total: u64,
    runs: VecDeque<RunTrace>,
}

impl TraceSpool {
    pub fn new(per_run_cap: u64, station_quota: u64) -> Self {
        Self {
            per_run_cap,
            station_quota,
            total: 0,
            runs: VecDeque::new(),
        }
    }

    pub fn register(&mut self, run_id: &str) {
        self.runs.push_back(RunTrace {
            run_id: run_id.into(),
            bytes: 0,
            protected: false,
        });
    }

    /// Mark a run's outbox entries unacknowledged: protected from eviction
    /// until `ack(run_id)`.
    pub fn protect(&mut self, run_id: &str) {
        if let Some(r) = self.runs.iter_mut().find(|r| r.run_id == run_id) {
            r.protected = true;
        }
    }

    pub fn ack(&mut self, run_id: &str) {
        if let Some(r) = self.runs.iter_mut().find(|r| r.run_id == run_id) {
            r.protected = false;
        }
    }

    /// Append `n` trace bytes for `run_id`; enforces caps and evicts.
    pub fn append(&mut self, run_id: &str, n: u64) -> Result<Eviction, SpoolError> {
        let idx = self
            .runs
            .iter()
            .position(|r| r.run_id == run_id)
            .ok_or_else(|| SpoolError::Unregistered(run_id.into()))?;
        if self.runs[idx].bytes + n > self.per_run_cap {
            return Err(SpoolError::RunCapExceeded(run_id.into(), self.per_run_cap));
        }
        // Station quota: evict oldest unprotected run(s) until it fits.
        // Never evict the run being written, and only evict runs that hold
        // bytes (evicting an empty run recovers nothing).
        let mut eviction = Eviction::None;
        while self.total + n > self.station_quota {
            match self
                .runs
                .iter()
                .position(|r| r.run_id != run_id && !r.protected && r.bytes > 0)
            {
                Some(pos) => {
                    let removed = self.runs.remove(pos).unwrap();
                    self.total -= removed.bytes;
                    eviction = Eviction::EvictedOldest {
                        run_id: removed.run_id,
                        bytes: removed.bytes,
                    };
                }
                None => return Err(SpoolError::QuotaExhausted),
            }
        }
        self.runs
            .iter_mut()
            .find(|r| r.run_id == run_id)
            .ok_or(SpoolError::QuotaExhausted)?
            .bytes += n;
        self.total += n;
        Ok(eviction)
    }

    pub fn usage(&self) -> (u64, u64) {
        (self.total, self.station_quota)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real directory, so the probe path exercises the mount check too.
    fn station_dir(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("bpic-storage-{}-{}", name, std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn probe_at(dir: &Path, free: u64) -> StaticProbe {
        let mut m = std::collections::HashMap::new();
        m.insert(dir.to_path_buf(), free);
        StaticProbe(m)
    }

    #[test]
    fn g2_threshold_blocks_and_passes() {
        let dir = station_dir("threshold");
        let policy = StoragePolicy {
            min_free_bytes: 1000,
        };
        assert!(check_storage(&probe_at(&dir, 5000), &dir, &policy).is_ok());
        assert!(matches!(
            check_storage(&probe_at(&dir, 999), &dir, &policy),
            Err(StorageError::BelowThreshold { .. })
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn g2_missing_mount_is_reported_not_created() {
        // Plan §7 share-outage case: an absent path is a durable, visible
        // failure, never a silently created directory.
        let missing = std::env::temp_dir().join("bpic-storage-absent-mount/journal.jsonl");
        let err = check_storage(
            &probe_at(&missing, u64::MAX),
            &missing,
            &StoragePolicy::default(),
        )
        .unwrap_err();
        assert!(matches!(err, StorageError::Unusable { .. }), "{err}");
        assert!(
            !missing.parent().unwrap().exists(),
            "preflight must not create the mount"
        );
    }

    #[test]
    fn g2_probe_falls_back_to_parent_directory() {
        // A journal file that does not exist yet is measured on its directory.
        let dir = station_dir("parent-probe");
        let file = dir.join("run.jsonl");
        assert!(check_storage(
            &probe_at(&dir, 5000),
            &file,
            &StoragePolicy {
                min_free_bytes: 1000
            }
        )
        .is_ok());
        assert!(matches!(
            check_storage(
                &probe_at(&dir, 1),
                &file,
                &StoragePolicy {
                    min_free_bytes: 1000
                }
            ),
            Err(StorageError::BelowThreshold { .. })
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn g2_unknown_probe_fails_closed() {
        let dir = station_dir("unknown");
        let empty = StaticProbe(Default::default());
        assert!(matches!(
            check_storage(&empty, &dir, &StoragePolicy { min_free_bytes: 0 }),
            Err(StorageError::Unknown { .. })
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn os_probe_answers_or_fails_closed() {
        // Where a probe is wired it reports real free space; where none is,
        // it reports None so production preflight fails closed (X1).
        let dir = std::env::temp_dir();
        let free = OsProbe.free_bytes(&dir);
        match (cfg!(unix), cfg!(windows)) {
            (true, _) => {
                assert!(
                    free.is_some_and(|f| f > 0),
                    "statvfs reported {free:?} bytes"
                );
                assert_eq!(OsProbe.source(), "statvfs");
            }
            (_, true) => {
                assert!(
                    free.is_some_and(|f| f > 0),
                    "GetDiskFreeSpaceExW reported {free:?} bytes"
                );
                assert_eq!(OsProbe.source(), "GetDiskFreeSpaceExW");
            }
            _ => assert!(
                free.is_none(),
                "unwired platforms must not guess free space"
            ),
        }
    }

    /// A path that cannot exist is how a lost mount arrives. The probe must say
    /// "unknown" rather than report the free space of some other volume.
    #[test]
    fn os_probe_does_not_answer_for_a_path_that_is_not_there() {
        let absent = std::path::Path::new("/definitely/not/a/mount/point");
        assert!(
            OsProbe.free_bytes(absent).is_none(),
            "a missing mount must not be measured as its parent"
        );
    }

    #[test]
    fn g9_per_run_cap() {
        let mut s = TraceSpool::new(100, 1000);
        s.register("R1");
        assert_eq!(s.append("R1", 100).unwrap(), Eviction::None);
        assert!(matches!(
            s.append("R1", 1),
            Err(SpoolError::RunCapExceeded(_, _))
        ));
    }

    #[test]
    fn g9_unregistered_run_is_rejected_not_silently_dropped() {
        // Writing a run nobody registered is a bug in the caller: it must
        // surface, not create accounting out of thin air.
        let mut s = TraceSpool::new(100, 1000);
        assert!(matches!(
            s.append("ghost", 1),
            Err(SpoolError::Unregistered(_))
        ));
    }

    #[test]
    fn g9_quota_evicts_oldest_unprotected() {
        let mut s = TraceSpool::new(100, 150);
        s.register("R1");
        s.register("R2");
        s.append("R1", 100).unwrap();
        s.append("R2", 50).unwrap();
        // Quota full; new run forces eviction of oldest (R1).
        s.register("R3");
        let ev = s.append("R3", 40).unwrap();
        assert_eq!(
            ev,
            Eviction::EvictedOldest {
                run_id: "R1".into(),
                bytes: 100
            }
        );
        let (total, quota) = s.usage();
        assert!(total <= quota);
    }

    #[test]
    fn g9_protected_runs_never_evicted() {
        let mut s = TraceSpool::new(100, 150);
        s.register("R1");
        s.register("R2");
        s.append("R1", 100).unwrap();
        s.append("R2", 50).unwrap();
        // Both runs hold unacked outbox entries: protected.
        s.protect("R1");
        s.protect("R2");
        s.register("R3");
        // Nothing evictable: quota refuses rather than losing outbox entries.
        assert!(matches!(
            s.append("R3", 40),
            Err(SpoolError::QuotaExhausted)
        ));
        // Acking R1 makes it evictable (oldest unprotected first).
        s.ack("R1");
        assert_eq!(
            s.append("R3", 40).unwrap(),
            Eviction::EvictedOldest {
                run_id: "R1".into(),
                bytes: 100
            }
        );
    }

    #[test]
    fn g9_eviction_disposition_names_the_victim() {
        // G9 requires a journaled disposition; the spool must report which run
        // lost bytes so the journal entry is factual.
        let mut s = TraceSpool::new(50, 55);
        s.register("R1");
        s.register("R2");
        s.append("R1", 50).unwrap();
        s.register("R3");
        // The disposition carries both the victim and the loss, so the journal
        // entry is a fact rather than a hint.
        assert_eq!(
            s.append("R3", 10).unwrap(),
            Eviction::EvictedOldest {
                run_id: "R1".into(),
                bytes: 50
            }
        );
        assert_eq!(s.usage().0, 10);
    }
}
