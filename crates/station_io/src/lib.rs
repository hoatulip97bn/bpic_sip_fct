//! Durable run journal + replay (plan §2/§5). Append-only JSON Lines, one event
//! per line. Production appends flush **and fsync** before the dependent effect
//! returns (Rev 5 G2); the buffered variant exists only for offline sim, replay
//! and tests and must never be treated as durable.
//!
//! Rust owns the journal; Python plugins consume via cursor (never write).

pub mod manifest;
pub mod storage;

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use bpic_domain::event::RunEvent;
use bpic_domain::Result;

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("journal io: {0}")]
    Io(#[from] std::io::Error),
    #[error("journal line {line_no}: invalid event JSON: {msg}")]
    Corrupt { line_no: usize, msg: String },
    #[error("unsupported schema_version {found} at line {line_no} (expected {expected})")]
    SchemaMismatch {
        line_no: usize,
        found: u32,
        expected: u32,
    },
    /// An event whose payload cannot be digested, so no idempotency key exists
    /// for it. Refusing is the only safe answer: deduping without a key would
    /// either drop real events or keep retries.
    #[error(
        "cannot derive an idempotency key for event '{}' of run '{}': {}",
        .event_id, .run_id, .reason
    )]
    Undigestable {
        event_id: String,
        run_id: String,
        reason: String,
    },
    /// G2: the directory a journal was asked to live in is absent. Creating it
    /// would paper over a lost mount with an empty local directory.
    #[error(
        "journal directory '{0}' does not exist; refusing to create it (a lost mount is reported, never recreated)"
    )]
    AbsentDirectory(String),
}

/// The directory a path lives in.
///
/// A path with no directory component (`j.jsonl`) lives in the *current*
/// directory, which `Path::parent` reports as an empty string; that is not a
/// missing mount and must not be treated as one.
pub(crate) fn containing_dir(path: &Path) -> Option<&Path> {
    match path.parent() {
        Some(dir) if dir.as_os_str().is_empty() => Some(Path::new(".")),
        other => other,
    }
}

/// Append-only event journal.
///
/// `durable` decides whether an append is synced to stable storage before it
/// returns. Production code takes [`Journal::open_durable`]; only sim, replay
/// and tests may use [`Journal::open_buffered`], because a buffered append that
/// is lost on power failure invalidates journal-before-effect.
#[derive(Debug)]
pub struct Journal {
    path: PathBuf,
    durable: bool,
}

impl Journal {
    /// Durable journal (G2): every append flushes and fsyncs before returning.
    pub fn open_durable(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open(path, true)
    }

    /// Buffered journal. Offline use only — an append is *not* durable here.
    pub fn open_buffered(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open(path, false)
    }

    /// Opens an existing directory only. The engine never creates the
    /// directory a journal lives in: if the mount is gone, the run is refused
    /// (G2), not silently redirected onto the station's local disk.
    fn open(path: impl Into<PathBuf>, durable: bool) -> Result<Self> {
        let path = path.into();
        if let Some(dir) = containing_dir(&path) {
            if !dir.is_dir() {
                return Err(Box::new(JournalError::AbsentDirectory(
                    dir.display().to_string(),
                )));
            }
        }
        Ok(Self { path, durable })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True when appends are synced before returning (G2).
    pub fn is_durable(&self) -> bool {
        self.durable
    }

    /// Append one event; durable before returning (journal-before-effect).
    ///
    /// The file is reopened per append rather than kept as a long-lived handle:
    /// a station journal is written a few times per event, and per-append open
    /// means a partially written line can never sit in a lost userspace buffer.
    pub fn append(&self, event: &RunEvent) -> Result<()> {
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n'); // schema-defined line ending; never OS-converted
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        f.write_all(&line)?;
        f.flush()?;
        if self.durable {
            f.sync_all()?;
        }
        Ok(())
    }

    /// Replay all events, validating schema. Stops at first corrupt line.
    pub fn replay(&self) -> Result<Vec<RunEvent>> {
        let f = File::open(&self.path)?;
        let reader = BufReader::new(f);
        let mut out = Vec::new();
        for (i, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let ev: RunEvent = serde_json::from_str(&line).map_err(|e| JournalError::Corrupt {
                line_no: i + 1,
                msg: e.to_string(),
            })?;
            if ev.schema_version != bpic_domain::SCHEMA_VERSION {
                return Err(Box::new(JournalError::SchemaMismatch {
                    line_no: i + 1,
                    found: ev.schema_version,
                    expected: bpic_domain::SCHEMA_VERSION,
                }));
            }
            out.push(ev);
        }
        Ok(out)
    }
}

/// Deduplicated replay: drops events whose idempotency key was already seen.
///
/// # Errors
///
/// [`JournalError::Undigestable`] when an event's payload cannot be digested.
/// Refusing the whole replay is deliberate: without a key there is no sound way
/// to tell a retry from a real repeat, and guessing silently loses evidence.
pub fn dedupe(events: Vec<RunEvent>) -> std::result::Result<Vec<RunEvent>, JournalError> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(events.len());
    for e in events {
        let key = e
            .idempotency_key()
            .map_err(|err| JournalError::Undigestable {
                event_id: e.event_id.clone(),
                run_id: e.run_id.clone(),
                reason: err.to_string(),
            })?;
        if seen.insert(key) {
            out.push(e);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpic_domain::event::{EventBuilder, EventKind};

    fn tmp(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("bpic-journal-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn append_and_replay_roundtrip() {
        let path = tmp("roundtrip");
        let j = Journal::open_durable(&path).unwrap();
        let mut b = EventBuilder::new("R1", "A1");
        j.append(&b.event(1, EventKind::RunStarted, serde_json::json!({})))
            .unwrap();
        j.append(&b.event(1, EventKind::Measurement, serde_json::json!({"v": 42})))
            .unwrap();
        j.append(&b.event(
            1,
            EventKind::RunFinished,
            serde_json::json!({"verdict": "pass"}),
        ))
        .unwrap();

        let evs = j.replay().unwrap();
        assert_eq!(evs.len(), 3);
        assert_eq!(evs[1].payload["v"], 42);
        assert_eq!(evs[2].kind_tag(), "run_finished");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn durable_is_the_default_and_explicit_for_buffered() {
        let path = tmp("durability");
        assert!(Journal::open_durable(&path).unwrap().is_durable());
        assert!(!Journal::open_buffered(&path).unwrap().is_durable());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn one_event_per_line_with_lf_only() {
        let path = tmp("line-ending");
        let j = Journal::open_buffered(&path).unwrap();
        let mut b = EventBuilder::new("R1", "A1");
        j.append(&b.event(
            1,
            EventKind::RunStarted,
            serde_json::json!({"note": "a\r\nb"}),
        ))
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // The record separator is a single LF; CR inside the payload stays in JSON.
        assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn corrupt_line_reported_with_number() {
        let path = tmp("corrupt");
        let mut b = EventBuilder::new("R1", "A1");
        let good = serde_json::to_string(&b.event(1, EventKind::RunStarted, serde_json::json!({})))
            .unwrap();
        std::fs::write(&path, format!("{good}\nnot json\n")).unwrap();
        let j = Journal::open_buffered(&path).unwrap();
        let err = j.replay().unwrap_err().to_string();
        assert!(err.contains("line 2"), "{err}");
        std::fs::remove_file(&path).ok();
    }

    /// G2/S1: a missing journal directory is an error, and nothing is created.
    #[test]
    fn missing_journal_directory_is_reported_not_created() {
        let root = std::env::temp_dir().join(format!("bpic-absent-{}", std::process::id()));
        let missing = root.join("lost-mount").join("j.jsonl");
        let _ = std::fs::remove_dir_all(&root);
        let err = Journal::open_durable(&missing).unwrap_err().to_string();
        assert!(err.contains("does not exist"), "{err}");
        assert!(err.contains("refusing to create"), "{err}");
        assert!(
            !root.exists(),
            "the engine must not recreate a lost mount: {root:?}"
        );
    }

    /// A bare relative path lives in the current directory, not in a missing one.
    #[test]
    fn relative_journal_path_lives_in_the_current_directory() {
        assert_eq!(containing_dir(Path::new("j.jsonl")), Some(Path::new(".")));
        assert_eq!(
            containing_dir(Path::new("/tmp/j.jsonl")),
            Some(Path::new("/tmp"))
        );
        // The CLI's default journal path must therefore be openable.
        let j = Journal::open_buffered("bpic-relative-probe.jsonl").unwrap();
        std::fs::remove_file(j.path()).ok();
    }

    #[test]
    fn dedupe_by_idempotency_key() {
        let mut b = EventBuilder::new("R1", "A1");
        let e1 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 1}));
        let dup = e1.clone();
        let e2 = b.event(1, EventKind::Measurement, serde_json::json!({"v": 2}));
        assert_eq!(dedupe(vec![e1, dup, e2]).unwrap().len(), 2);
    }
}
