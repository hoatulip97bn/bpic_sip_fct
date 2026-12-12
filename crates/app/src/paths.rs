//! Where a station install keeps its files: one data directory.
//!
//! Run journals, UART logs, manifests, console run journals, user test plans
//! and the MCU config all resolve under a single directory, so an install is
//! one folder instead of files scattered over whatever directory the binary
//! happened to be launched from. A station PC reboots into unknown working
//! directories; its logs must not wander with them.
//!
//! Resolution order — the operator's explicit word first, then the
//! environment, then the platform:
//!
//! 1. `--data-dir DIR` on the command line,
//! 2. `$BPIC_DATA_DIR`,
//! 3. the platform default: `%LOCALAPPDATA%\bpic` on Windows,
//!    `$XDG_DATA_HOME/bpic` or `~/.local/share/bpic` elsewhere,
//! 4. `./bpic-data` as an honest last resort (no home, no LOCALAPPDATA) —
//!    the console says where it wrote, so nothing is ever silently lost.
//!
//! An explicit `--journal` path is *not* rerouted through here and its parent
//! directory is never created (S1: the operator, not the engine, mounts the
//! journal volume). Only the app's own default locations are created.

use std::path::{Path, PathBuf};

/// The environment variable that names the data directory.
pub const ENV_DATA_DIR: &str = "BPIC_DATA_DIR";

/// The data directory in force, by the resolution order above.
pub fn data_dir(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(v) = std::env::var(ENV_DATA_DIR) {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    platform_default().unwrap_or_else(|| PathBuf::from("bpic-data"))
}

/// The per-platform app-data folder, when the platform has one.
fn platform_default() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("bpic"))
    }
    #[cfg(not(windows))]
    {
        if let Some(d) = std::env::var_os("XDG_DATA_HOME") {
            return Some(Path::new(&d).join("bpic"));
        }
        std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share/bpic"))
    }
}

/// Journals, UART logs and manifests live here.
pub fn logs_dir(dd: &Path) -> PathBuf {
    dd.join("logs")
}

/// User test plans live here (the console searches it for its default
/// recipe; `--recipe` still takes any explicit path).
pub fn recipes_dir(dd: &Path) -> PathBuf {
    dd.join("recipes")
}

/// Create the logs directory if needed. The data directory is the app's own
/// territory, so unlike an operator-mounted journal volume (S1) its default
/// subfolders may be created — but a failure to create them is a real error,
/// never swallowed.
pub fn ensure_logs_dir(dd: &Path) -> std::io::Result<PathBuf> {
    let dir = logs_dir(dd);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Default journal for `bpic run`: `<data>/logs/bpic-journal.jsonl`.
pub fn default_journal(dd: &Path) -> PathBuf {
    logs_dir(dd).join("bpic-journal.jsonl")
}

/// Console run journal: `<data>/logs/bpic-tui-<run_id>.jsonl`.
pub fn tui_journal(dd: &Path, run_id: &str) -> PathBuf {
    logs_dir(dd).join(format!("bpic-tui-{run_id}.jsonl"))
}

/// Persisted console session state: `<data>/session.toml` (see
/// [`crate::persist`] for what it holds — and what it deliberately does not).
pub fn session_file(dd: &Path) -> PathBuf {
    dd.join("session.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_override_wins() {
        // Checked before the environment, whatever the environment holds.
        assert_eq!(
            data_dir(Some(Path::new("/srv/bpic-override"))),
            PathBuf::from("/srv/bpic-override")
        );
    }

    #[test]
    fn the_env_var_is_the_next_authority() {
        // One test owns BPIC_DATA_DIR: it sets, asserts, and removes before
        // returning, so no other test can observe a half-set environment.
        // (Concurrent App::new calls may read it — nothing asserts on the
        // value, so the read is harmless.)
        std::env::set_var(ENV_DATA_DIR, "/srv/bpic-env");
        assert_eq!(data_dir(None), PathBuf::from("/srv/bpic-env"));
        std::env::remove_var(ENV_DATA_DIR);
        assert_ne!(data_dir(None), PathBuf::from("/srv/bpic-env"));
        // A blank env var is not an authority: it falls through to the
        // platform default rather than naming an empty directory.
        std::env::set_var(ENV_DATA_DIR, "   ");
        assert_ne!(data_dir(None), PathBuf::from("   "));
        std::env::remove_var(ENV_DATA_DIR);
    }

    #[test]
    fn derived_paths_keep_the_layout() {
        let dd = Path::new("/srv/bpic");
        assert_eq!(logs_dir(dd), PathBuf::from("/srv/bpic/logs"));
        assert_eq!(recipes_dir(dd), PathBuf::from("/srv/bpic/recipes"));
        assert_eq!(
            default_journal(dd),
            PathBuf::from("/srv/bpic/logs/bpic-journal.jsonl")
        );
        assert_eq!(
            tui_journal(dd, "R-9"),
            PathBuf::from("/srv/bpic/logs/bpic-tui-R-9.jsonl")
        );
    }

    #[test]
    fn the_platform_default_is_a_bpic_folder() {
        // Only meaningful where the platform has an app-data directory;
        // where it does not, data_dir() falls back to ./bpic-data and the
        // console says so. Either way the name must not collide with a
        // system folder.
        if let Some(d) = platform_default() {
            assert!(d.ends_with("bpic"), "{d:?} must be a bpic folder");
        }
    }
}
