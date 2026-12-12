//! The station-settings overlay (`F4`): a draft of `mcu_devices.toml` an
//! engineer edits in place.
//!
//! Why a draft and not live edits: every keystroke must not touch the file
//! the poller hot-reloads. The draft reaches disk once, on `s`, and only
//! after the whole config validates — a refused save changes nothing (house
//! rule: a refusal is a message, never a state change; a refused run
//! creates no files).
//!
//! The role gate: *seeing* link endpoints is not the secret — the MCU pane
//! already shows them to everyone. *Editing* is: [`open`] refuses anyone
//! who is not a signed-in engineer, with the reason, exactly like the `F3`
//! trace gate.
//!
//! "How many TIBs" is `[device] tib_count` — a *declared* station fact.
//! The console never probes per-TIB state (no verified WIB fan-out frame
//! exists yet), so this screen records what the integrator declared and the
//! health overlay shows it as declared, never as measured.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::state::App;
use crate::mcu::config::{self, DeviceConfig, McuEntry};
use crate::users::Role;

/// One editable value in the draft. The overlay's cursor is an index into
/// [`fields`] — the device fields first, then each link's six fields in
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    DevName,
    PollMs,
    ProbeMs,
    TibCount,
    LinkLabel(usize),
    LinkTransport(usize),
    LinkPort(usize),
    LinkAddress(usize),
    LinkBaud(usize),
    LinkProbe(usize),
}

/// The editable fields, in cursor order.
pub fn fields(link_count: usize) -> Vec<Field> {
    let mut v = vec![
        Field::DevName,
        Field::PollMs,
        Field::ProbeMs,
        Field::TibCount,
    ];
    for i in 0..link_count {
        v.extend([
            Field::LinkLabel(i),
            Field::LinkTransport(i),
            Field::LinkPort(i),
            Field::LinkAddress(i),
            Field::LinkBaud(i),
            Field::LinkProbe(i),
        ]);
    }
    v
}

impl Field {
    /// The column label, as drawn.
    pub fn label(&self) -> &'static str {
        match self {
            Field::DevName => "name",
            Field::PollMs => "poll_interval_ms",
            Field::ProbeMs => "probe_timeout_ms",
            Field::TibCount => "tib_count",
            Field::LinkLabel(_) => "label",
            Field::LinkTransport(_) => "transport",
            Field::LinkPort(_) => "port",
            Field::LinkAddress(_) => "address",
            Field::LinkBaud(_) => "baud",
            Field::LinkProbe(_) => "probe_cmd",
        }
    }

    /// Which link this field belongs to, if any.
    pub fn link_index(&self) -> Option<usize> {
        match self {
            Field::LinkLabel(i)
            | Field::LinkTransport(i)
            | Field::LinkPort(i)
            | Field::LinkAddress(i)
            | Field::LinkBaud(i)
            | Field::LinkProbe(i) => Some(*i),
            _ => None,
        }
    }

    /// The section header this field sits under — what the overlay draws
    /// above the section, and what a scroll window re-states at its top so
    /// no visible row is ever orphaned from its link.
    pub fn section(&self, cfg: &DeviceConfig) -> String {
        match self.link_index() {
            None => String::from("[device]"),
            Some(i) => format!("[link {}: {}]", i + 1, cfg.mcu[i].display_label()),
        }
    }

    /// One-line explanation of the field, drawn under the list for the row
    /// the cursor is on — the overlay teaches the schema without widening
    /// every row.
    pub fn hint(&self) -> &'static str {
        match self {
            Field::DevName => "shown in the console header",
            Field::PollMs => "full sweep cadence in ms (clamped 200..=60_000)",
            Field::ProbeMs => "per-link wait for the '_done' marker, in ms",
            Field::TibCount => {
                "declared TIBs behind the WIB — 0 = not declared; never probed"
            }
            Field::LinkLabel(_) => "display name; empty falls back to the endpoint",
            Field::LinkTransport(_) => {
                "how the link is reached: serial (COM port) or tcp (ip:port)"
            }
            Field::LinkPort(_) => "serial port on this PC; a bare COM3 is auto-prefixed",
            Field::LinkAddress(_) => "tcp endpoint ip:port — required when transport = tcp",
            Field::LinkBaud(_) => "baud rate — 230400 is the verified fixture rate",
            Field::LinkProbe(_) => "read-only probe command; the reply must contain '_done'",
        }
    }

    /// Current value as text — what an edit buffer starts from.
    pub fn get(&self, cfg: &DeviceConfig) -> String {
        match self {
            Field::DevName => cfg.device.name.clone(),
            Field::PollMs => cfg.device.poll_interval_ms.to_string(),
            Field::ProbeMs => cfg.device.probe_timeout_ms.to_string(),
            Field::TibCount => cfg.device.tib_count.to_string(),
            Field::LinkLabel(i) => cfg.mcu[*i].label.clone(),
            Field::LinkTransport(i) => cfg.mcu[*i].transport.clone(),
            Field::LinkPort(i) => cfg.mcu[*i].port.clone(),
            Field::LinkAddress(i) => cfg.mcu[*i].address.clone(),
            Field::LinkBaud(i) => cfg.mcu[*i].baud.to_string(),
            Field::LinkProbe(i) => cfg.mcu[*i].probe_cmd.clone(),
        }
    }

    /// Apply a typed value. Only *representability* is checked here — a
    /// number parses, a transport is in the vocabulary — so a typo is a
    /// refusal message with the buffer kept for correction, and the draft
    /// does not change. Full endpoint validation runs at save time: a draft
    /// is allowed to be mid-edit (a port typed after switching to tcp), but
    /// a value that cannot exist in the config never enters it.
    pub fn set(&self, cfg: &mut DeviceConfig, value: &str) -> Result<(), String> {
        let v = value.trim();
        match self {
            Field::DevName => cfg.device.name = value.to_string(),
            Field::PollMs => cfg.device.poll_interval_ms = parse_num("poll_interval_ms", v)?,
            Field::ProbeMs => cfg.device.probe_timeout_ms = parse_num("probe_timeout_ms", v)?,
            Field::TibCount => cfg.device.tib_count = parse_num32("tib_count", v)?,
            Field::LinkLabel(i) => cfg.mcu[*i].label = value.to_string(),
            Field::LinkTransport(i) => match v {
                "serial" | "tcp" => cfg.mcu[*i].transport = v.to_string(),
                other => {
                    return Err(format!(
                        "transport: '{other}' is not supported (serial | tcp)"
                    ))
                }
            },
            Field::LinkPort(i) => cfg.mcu[*i].port = v.to_string(),
            Field::LinkAddress(i) => cfg.mcu[*i].address = v.to_string(),
            Field::LinkBaud(i) => cfg.mcu[*i].baud = parse_num32("baud", v)?,
            Field::LinkProbe(i) => cfg.mcu[*i].probe_cmd = v.to_string(),
        }
        Ok(())
    }
}

fn parse_num(name: &str, v: &str) -> Result<u64, String> {
    v.parse::<u64>()
        .map_err(|_| format!("{name}: '{v}' is not a number"))
}

/// Parsed as u32, not u64-then-cast: a value beyond the field's real range
/// is a refusal, never a silent truncation.
fn parse_num32(name: &str, v: &str) -> Result<u32, String> {
    v.parse::<u32>()
        .map_err(|_| format!("{name}: '{v}' is not a number (0..=4294967295)"))
}

/// The open draft — `Some` in `App::settings` only while the overlay is up.
/// Closing discards it; `s` is the only way anything reaches disk.
pub struct Settings {
    pub draft: DeviceConfig,
    /// Cursor: index into [`fields`].
    pub sel: usize,
    /// True while a field's text buffer is being edited.
    pub editing: bool,
    pub buf: String,
    /// The last refusal (a bad number, an unknown transport, a save the
    /// validator rejected) — drawn inside the overlay, cleared by the next
    /// successful edit or save.
    pub err: Option<String>,
    /// True once the draft differs from what is on disk.
    pub dirty: bool,
    /// First Esc on a dirty draft only *arms* the discard; the second
    /// discards. Two presses, the same contract as the quit-while-a-run-is-
    /// in-flight: losing work is a conscious act, announced before it happens.
    pub discard_armed: bool,
}

/// `F4`: open the settings overlay. Engineer only — everyone else gets the
/// refusal message, exactly like the `F3` trace gate. A config the parser
/// cannot read is also a refusal: there is no draft to show, and inventing
/// one would overwrite the real file with a guess on the next `s`.
pub fn open(app: &mut App) {
    if app.session.as_ref().map(|s| s.role) != Some(Role::Engineer) {
        app.status = String::from("station settings need an engineer sign-in (L)");
        return;
    }
    match config::load_draft(&app.mcu_cfg_path) {
        Err(e) => app.status = format!("settings refused: {e}"),
        Ok(draft) => {
            // One modal at a time: opening settings closes whatever was up.
            app.help = false;
            app.detail_open = false;
            app.health_open = false;
            app.trace_open = false;
            app.mode_open = false;
            app.settings = Some(Settings {
                draft,
                sel: 0,
                editing: false,
                buf: String::new(),
                err: None,
                dirty: false,
                discard_armed: false,
            });
            app.status = String::from("settings open — Enter edits, s saves, Esc closes");
        }
    }
}

/// Key routing while the overlay is open. Returns false only when the
/// overlay is already closed; otherwise every key is consumed — navigation
/// must not run behind a modal.
pub fn on_key(app: &mut App, key: KeyEvent) -> bool {
    if app.settings.is_none() {
        return false;
    }
    let editing = matches!(&app.settings, Some(s) if s.editing);
    if editing {
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(s) = app.settings.as_mut() {
                    s.buf.push(c);
                    s.err = None;
                }
            }
            KeyCode::Backspace => {
                if let Some(s) = app.settings.as_mut() {
                    s.buf.pop();
                    s.err = None;
                }
            }
            KeyCode::Enter => commit(app),
            KeyCode::Esc => {
                // Esc cancels the *edit*, not the overlay: the buffer goes
                // away, the draft keeps its last committed value.
                if let Some(s) = app.settings.as_mut() {
                    s.editing = false;
                    s.buf.clear();
                    s.err = None;
                }
            }
            _ => {}
        }
        return true;
    }
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => move_sel(app, 1),
        KeyCode::Char('k') | KeyCode::Up => move_sel(app, -1),
        KeyCode::Enter => start_edit(app),
        KeyCode::Char('a') => add_link(app),
        KeyCode::Char('x') => remove_link(app),
        KeyCode::Char('s') => save(app),
        KeyCode::Esc | KeyCode::F(4) => close(app),
        _ => {}
    }
    true
}

fn move_sel(app: &mut App, delta: i64) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let n = fields(s.draft.mcu.len()).len() as i64;
    if n == 0 {
        return;
    }
    s.sel = (s.sel as i64 + delta).clamp(0, n - 1) as usize;
}

fn start_edit(app: &mut App) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let Some(&field) = fields(s.draft.mcu.len()).get(s.sel) else {
        return;
    };
    s.buf = field.get(&s.draft);
    s.editing = true;
    s.err = None;
}

/// Commit the edit buffer into the draft. A value that cannot exist in the
/// config (a non-number, an unknown transport) is refused: the message is
/// drawn, the buffer stays for correction, and the draft does not change.
fn commit(app: &mut App) {
    let (buf, sel) = {
        let Some(s) = app.settings.as_ref() else {
            return;
        };
        (s.buf.clone(), s.sel)
    };
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let Some(&field) = fields(s.draft.mcu.len()).get(sel) else {
        s.editing = false;
        return;
    };
    match field.set(&mut s.draft, &buf) {
        Err(e) => s.err = Some(e),
        Ok(()) => {
            s.editing = false;
            s.buf.clear();
            s.err = None;
            s.dirty = true;
            s.discard_armed = false;
        }
    }
}

/// `a`: append an empty link to the draft; the cursor moves to its first
/// field, because the operator's next keystrokes belong there. An empty
/// serial entry is *not* saveable (validation refuses a missing port), and
/// that is the point: the console never guesses a port, and a refused save
/// writes nothing.
fn add_link(app: &mut App) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    s.draft.mcu.push(McuEntry::default());
    s.sel = fields(s.draft.mcu.len()).len().saturating_sub(6);
    s.dirty = true;
    s.discard_armed = false;
    app.status = String::from("link added — fill its fields; s validates before writing");
}

/// `x`: remove the link the cursor sits on — from the *draft* only. The
/// file changes on `s`, and closing without saving discards, so this is
/// reversible by construction.
fn remove_link(app: &mut App) {
    let Some(s) = app.settings.as_mut() else {
        return;
    };
    let link = fields(s.draft.mcu.len())
        .get(s.sel)
        .and_then(|f| f.link_index());
    let Some(i) = link else {
        app.status = String::from("x removes a link — move onto one of its fields first");
        return;
    };
    s.draft.mcu.remove(i);
    // The cursor stays on the same row position; with the removed link gone
    // that position belongs to the next link (or clamps into the device
    // fields when the last link was removed).
    let n = fields(s.draft.mcu.len()).len();
    s.sel = s.sel.min(n.saturating_sub(1));
    s.dirty = true;
    s.discard_armed = false;
    app.status = format!("link {} removed from the draft — s writes it, Esc discards", i + 1);
}

/// `s`: validate the whole draft, then write it — and apply it to the live
/// console without waiting for the mtime poll, so the panes never show links
/// the console itself just accepted. A refused save writes nothing and says
/// why inside the overlay.
pub fn save(app: &mut App) {
    let Some(s) = app.settings.as_ref() else {
        return;
    };
    if !s.dirty {
        app.status = String::from("no changes to save");
        return;
    }
    let draft = s.draft.clone();
    if let Err(e) = config::save(&app.mcu_cfg_path, &draft) {
        if let Some(s) = app.settings.as_mut() {
            s.err = Some(e);
        }
        return;
    }
    // Apply now: swap the poller's config (Windows) or the listed rows
    // (everywhere else), and stamp the file's mtime so the hot-reload check
    // does not apply the same content a second time.
    if let Some(shared) = &app.mcu_shared {
        if let Ok(mut guard) = shared.lock() {
            *guard = draft.clone();
        }
    } else {
        app.mcu_rows = super::config_rows(&draft);
    }
    app.tib_count = draft.device.tib_count;
    app.mcu_note = format!("config saved from settings: {} link(s)", draft.mcu.len());
    app.mcu_cfg_mtime = std::fs::metadata(&app.mcu_cfg_path)
        .and_then(|m| m.modified())
        .ok();
    if let Some(s) = app.settings.as_mut() {
        s.dirty = false;
        s.err = None;
        s.discard_armed = false;
    }
    app.status = format!("settings saved — {} link(s) active", draft.mcu.len());
}

/// Esc / F4: close the overlay. A dirty draft needs a second press — the
/// first one says what the second would do (the same contract as the
/// two-press quit while a run is in flight).
fn close(app: &mut App) {
    let dirty = matches!(&app.settings, Some(s) if s.dirty);
    let armed = matches!(&app.settings, Some(s) if s.discard_armed);
    if dirty && !armed {
        if let Some(s) = app.settings.as_mut() {
            s.discard_armed = true;
        }
        app.status = String::from("unsaved settings — press Esc again to discard, or s to save");
        return;
    }
    app.settings = None;
    app.status = if dirty {
        String::from("settings closed — changes discarded")
    } else {
        String::from("settings closed")
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::state::Session;
    use crate::mcu::config::SAMPLE_CONFIG;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn app_with_config(text: &str, tag: &str) -> App {
        let dir =
            std::env::temp_dir().join(format!("bpic-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mcu_devices.toml");
        std::fs::write(&path, text).unwrap();
        let mut app = App::new("cyg", 1, "R-SET");
        app.data_dir = dir;
        app.mcu_cfg_path = path;
        app
    }

    fn sign_in(app: &mut App, role: Role) {
        app.session = Some(Session {
            name: "u1".into(),
            role,
        });
    }

    #[test]
    fn open_refuses_everyone_who_is_not_an_engineer() {
        // Nobody signed in.
        let mut app = app_with_config(SAMPLE_CONFIG, "gate-none");
        open(&mut app);
        assert!(app.settings.is_none());
        assert!(
            app.status.contains("engineer sign-in"),
            "got: {}",
            app.status
        );
        // Signed in, but not an engineer: the refusal names the way in.
        sign_in(&mut app, Role::Operator);
        open(&mut app);
        assert!(app.settings.is_none());
        assert!(app.status.contains("engineer sign-in"));
        // An engineer opens on the file's real contents.
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        let s = app.settings.as_ref().expect("engineer opens");
        assert_eq!(s.draft.mcu[0].port, "COM3");
        assert!(!s.dirty);
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn open_refuses_a_config_the_parser_cannot_read() {
        // No draft exists for a file the parser cannot read at all; the
        // refusal must not fall back to inventing one (the next `s` would
        // overwrite the real file with a guess).
        let mut app = app_with_config("this is not = = toml", "gate-broken");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        assert!(app.settings.is_none());
        assert!(app.status.contains("settings refused"), "got: {}", app.status);
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn a_typo_is_a_refusal_with_the_buffer_kept() {
        let mut app = app_with_config(SAMPLE_CONFIG, "typo");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        // Cursor to poll_interval_ms (field 1), edit it to garbage — the
        // buffer starts at the current value, so clear it first.
        on_key(&mut app, key(KeyCode::Char('j')));
        on_key(&mut app, key(KeyCode::Enter));
        assert!(matches!(&app.settings, Some(s) if s.editing));
        for _ in 0..4 {
            on_key(&mut app, key(KeyCode::Backspace));
        }
        for c in "abc".chars() {
            on_key(&mut app, key(KeyCode::Char(c)));
        }
        on_key(&mut app, key(KeyCode::Enter));
        let s = app.settings.as_ref().unwrap();
        assert!(s.err.as_deref().unwrap().contains("is not a number"));
        assert!(s.editing, "the buffer stays for correction");
        assert_eq!(s.buf, "abc");
        assert_eq!(s.draft.device.poll_interval_ms, 1_000, "draft unchanged");
        assert!(!s.dirty);
        // Esc cancels the edit; the draft keeps its committed value.
        on_key(&mut app, key(KeyCode::Esc));
        assert!(!app.settings.as_ref().unwrap().editing);
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn the_transport_vocabulary_is_checked_at_commit() {
        let mut app = app_with_config(SAMPLE_CONFIG, "vocab");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        // Cursor to the link's transport field (4 device fields + label).
        // The buffer starts at "serial"; typing appends, and the combined
        // string is not in the vocabulary — refused, draft untouched.
        for _ in 0..5 {
            on_key(&mut app, key(KeyCode::Char('j')));
        }
        on_key(&mut app, key(KeyCode::Enter));
        for c in "zeromq".chars() {
            on_key(&mut app, key(KeyCode::Char(c)));
        }
        on_key(&mut app, key(KeyCode::Enter));
        let s = app.settings.as_ref().unwrap();
        assert!(
            s.err.as_deref().unwrap().contains("serial | tcp"),
            "got: {:?}",
            s.err
        );
        assert_eq!(s.draft.mcu[0].transport, "serial");
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn a_refused_save_writes_nothing_and_says_why() {
        let mut app = app_with_config(SAMPLE_CONFIG, "refused");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        // Empty the link's port: representable while editing (a draft may be
        // mid-edit), but validation refuses it at save — and the file on
        // disk must not change.
        let before = std::fs::read_to_string(&app.mcu_cfg_path).unwrap();
        for _ in 0..6 {
            on_key(&mut app, key(KeyCode::Char('j')));
        }
        on_key(&mut app, key(KeyCode::Enter));
        on_key(&mut app, key(KeyCode::Backspace));
        for _ in 0..4 {
            on_key(&mut app, key(KeyCode::Backspace));
        }
        on_key(&mut app, key(KeyCode::Enter));
        save(&mut app);
        let s = app.settings.as_ref().unwrap();
        assert!(s.err.as_deref().unwrap().contains("needs a port"));
        assert!(s.dirty, "the draft is kept — the operator can fix it");
        assert_eq!(
            std::fs::read_to_string(&app.mcu_cfg_path).unwrap(),
            before,
            "a refused save writes nothing"
        );
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn save_writes_the_draft_applies_it_and_round_trips() {
        let mut app = app_with_config(SAMPLE_CONFIG, "save");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        // tib_count is field 3: edit 0 -> 4.
        for _ in 0..3 {
            on_key(&mut app, key(KeyCode::Char('j')));
        }
        on_key(&mut app, key(KeyCode::Enter));
        on_key(&mut app, key(KeyCode::Backspace));
        on_key(&mut app, key(KeyCode::Char('4')));
        on_key(&mut app, key(KeyCode::Enter));
        assert!(app.settings.as_ref().unwrap().dirty);
        save(&mut app);

        // The file carries the declaration and the topology header...
        let text = std::fs::read_to_string(&app.mcu_cfg_path).unwrap();
        assert!(text.contains("tib_count = 4"), "got: {text}");
        assert!(text.contains("one WIB -> many TIBs"));
        // ...the reload agrees...
        let reloaded = config::load(&app.mcu_cfg_path).unwrap();
        assert_eq!(reloaded.device.tib_count, 4);
        // ...and the live console already shows it (no waiting for mtime).
        assert_eq!(app.tib_count, 4);
        assert_eq!(app.mcu_rows.len(), 1);
        assert!(app.status.contains("settings saved"), "got: {}", app.status);
        assert!(!app.settings.as_ref().unwrap().dirty);
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn add_and_remove_links_live_in_the_draft_until_saved() {
        let mut app = app_with_config(SAMPLE_CONFIG, "links");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        let before = std::fs::read_to_string(&app.mcu_cfg_path).unwrap();

        on_key(&mut app, key(KeyCode::Char('a')));
        assert_eq!(app.settings.as_ref().unwrap().draft.mcu.len(), 2);
        // The cursor landed on the new link's first field.
        assert_eq!(
            fields(app.settings.as_ref().unwrap().draft.mcu.len())
                .get(app.settings.as_ref().unwrap().sel)
                .copied(),
            Some(Field::LinkLabel(1))
        );
        assert_eq!(
            std::fs::read_to_string(&app.mcu_cfg_path).unwrap(),
            before,
            "the draft has not touched disk"
        );

        on_key(&mut app, key(KeyCode::Char('x')));
        assert_eq!(app.settings.as_ref().unwrap().draft.mcu.len(), 1);
        assert!(app.settings.as_ref().unwrap().dirty);

        // Removing while the cursor is on a device field is a refusal with
        // a reason, not a silent no-op (six k's from the clamped position
        // land on tib_count, a [device] field).
        for _ in 0..6 {
            on_key(&mut app, key(KeyCode::Char('k')));
        }
        on_key(&mut app, key(KeyCode::Char('x')));
        assert_eq!(app.settings.as_ref().unwrap().draft.mcu.len(), 1);
        assert!(app.status.contains("move onto one of its fields"));
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn esc_on_a_dirty_draft_arms_then_discards() {
        let mut app = app_with_config(SAMPLE_CONFIG, "discard");
        sign_in(&mut app, Role::Engineer);
        open(&mut app);
        on_key(&mut app, key(KeyCode::Char('j')));
        on_key(&mut app, key(KeyCode::Enter));
        on_key(&mut app, key(KeyCode::Char('5')));
        on_key(&mut app, key(KeyCode::Enter));
        assert!(app.settings.as_ref().unwrap().dirty);

        on_key(&mut app, key(KeyCode::Esc));
        assert!(app.settings.is_some(), "first Esc only announces");
        assert!(app.settings.as_ref().unwrap().discard_armed);
        assert!(app.status.contains("again to discard"));

        on_key(&mut app, key(KeyCode::Esc));
        assert!(app.settings.is_none());
        assert!(app.status.contains("discarded"));
        // The file never saw the edit.
        let reloaded = config::load(&app.mcu_cfg_path).unwrap();
        assert_eq!(reloaded.device.poll_interval_ms, 1_000);
        std::fs::remove_dir_all(&app.data_dir).ok();
    }

    #[test]
    fn fields_are_ordered_device_first_then_one_block_of_six_per_link() {
        let fs = fields(2);
        assert_eq!(fs.len(), 16);
        assert_eq!(fs[0], Field::DevName);
        assert_eq!(fs[3], Field::TibCount);
        assert_eq!(fs[4], Field::LinkLabel(0));
        assert_eq!(fs[9], Field::LinkProbe(0));
        assert_eq!(fs[10], Field::LinkLabel(1));
        assert_eq!(fs[15], Field::LinkProbe(1));
        let cfg: DeviceConfig = toml::from_str(
            "[[mcu]]\nlabel = \"WIB\"\nport = \"COM3\"\n[[mcu]]\nlabel = \"L2\"\nport = \"COM4\"\n",
        )
        .unwrap();
        assert_eq!(Field::LinkPort(1).section(&cfg), "[link 2: L2]");
        assert_eq!(Field::TibCount.section(&cfg), "[device]");
    }
}