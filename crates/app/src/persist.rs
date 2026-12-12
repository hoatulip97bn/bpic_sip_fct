//! Console state that survives a restart — the "ready to test" guarantee.
//!
//! A station PC reboots into an unknown working directory with no memory of
//! the last session; the console must come back with the operator's context
//! intact: the station mode, the last pane, and the last recipe. What is
//! *not* persisted matters as much as what is:
//!
//! - never a sign-in — a privileged session that survives a reboot is an
//!   unattended engineer seat (see `tui::state::Session`);
//! - never a site filter — a stale filter silently hiding rows after a
//!   reboot is a trap, not a convenience;
//! - never run history — the journals under `logs/` are the record; the
//!   console replays one with `--replay`, it does not guess at it.
//!
//! A missing *or broken* state file is never fatal: the console starts on
//! defaults and the caller says so in the status line. This file is a
//! convenience, and a convenience must not be able to stop the station.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct ConsoleState {
    /// Station mode tag (see [`StationMode::tag`](crate::StationMode::tag)).
    pub mode: String,
    /// Index into `View::ALL` — the last pane the operator was on.
    pub pane: u8,
    /// The last recipe as `resolve_recipe` described it (a path, or the
    /// embedded-recipe marker). A path that no longer exists simply falls
    /// back to the default recipe on the next start.
    pub last_recipe: Option<String>,
}

impl Default for ConsoleState {
    fn default() -> Self {
        Self {
            // The persisted form is `StationMode::tag()` — lowercase, exact;
            // the badge (`SIM`) is display-only.
            mode: String::from("sim"),
            pane: 0,
            last_recipe: None,
        }
    }
}

impl ConsoleState {
    /// Load, or `Ok(default)` when the file is missing. A *broken* file is an
    /// error the caller turns into defaults + a status note.
    pub fn load(data_dir: &Path) -> Result<ConsoleState, String> {
        let p = paths::session_file(data_dir);
        if !p.exists() {
            return Ok(ConsoleState::default());
        }
        let text = std::fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
        toml::from_str(&text).map_err(|e| format!("parse {}: {e}", p.display()))
    }

    /// Save atomically (tmp + rename): a crash mid-write must not leave a
    /// half-written session file for the next start to report as broken.
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let p = paths::session_file(data_dir);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = p.with_extension("toml.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &p).map_err(|e| format!("rename to {}: {e}", p.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bpic-persist-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_session_file_is_the_default_state() {
        let dir = temp_dir("missing");
        let s = ConsoleState::load(&dir).unwrap();
        assert_eq!(s.mode, "sim");
        assert_eq!(s.pane, 0);
        assert_eq!(s.last_recipe, None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn state_round_trips_through_toml() {
        let dir = temp_dir("roundtrip");
        let s = ConsoleState {
            mode: String::from("sim"),
            pane: 4,
            last_recipe: Some(String::from("/station/plans/lot42.yaml")),
        };
        s.save(&dir).unwrap();
        let loaded = ConsoleState::load(&dir).unwrap();
        assert_eq!(loaded.mode, "sim");
        assert_eq!(loaded.pane, 4);
        assert_eq!(
            loaded.last_recipe.as_deref(),
            Some("/station/plans/lot42.yaml")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_partial_file_falls_back_to_defaults_not_an_error() {
        let dir = temp_dir("partial");
        // an older/newer console may have written fewer fields; #[serde(default)]
        // fills the rest instead of failing the whole session
        std::fs::write(dir.join("session.toml"), "pane = 2\n").unwrap();
        let s = ConsoleState::load(&dir).unwrap();
        assert_eq!(s.pane, 2);
        assert_eq!(s.mode, "sim");
        assert_eq!(s.last_recipe, None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_broken_file_is_an_error_the_caller_downgrades() {
        let dir = temp_dir("broken");
        std::fs::write(dir.join("session.toml"), "pane = ").unwrap();
        assert!(ConsoleState::load(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
