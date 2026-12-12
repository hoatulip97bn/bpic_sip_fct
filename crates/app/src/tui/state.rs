//! Console state: what the operator is looking at, and what the stations did.
//!
//! The state is derived only from [`bpic_domain::event::RunEvent`] — the same
//! facts the journal holds. Nothing here invents a measurement, a verdict or a
//! state the executor did not record (plan §4: the UI presents, it never
//! decides).

use std::sync::mpsc::{Receiver, Sender};

use bpic_domain::event::{EventKind, RunEvent};
use bpic_flow::IrRecipe;
use bpic_sim::Scenario;

use super::theme::Theme;
use crate::{result, uart_log, users::Role, StationMode};

/// The panes the console can show. `1`..=`6` select them directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Dashboard,
    Events,
    Uart,
    Result,
    Recipe,
    Mcu,
}

impl View {
    pub const ALL: [View; 6] = [
        View::Dashboard,
        View::Events,
        View::Uart,
        View::Result,
        View::Recipe,
        View::Mcu,
    ];

    pub fn title(&self) -> &'static str {
        match self {
            View::Dashboard => "DASHBOARD",
            View::Events => "EVENTS",
            View::Uart => "UART LOG",
            View::Result => "RESULT",
            View::Recipe => "RECIPE / LINT",
            View::Mcu => "MCU LINKS",
        }
    }
}

/// One MCU link as the console shows it. The `state` text is the probe
/// verdict in words (ONLINE / OFFLINE / LINK ERROR, from `mcu::poll`), plus
/// NOT PROBED where no serial stack exists on this OS. The word, not the
/// colour, is the signal.
#[derive(Debug, Clone)]
pub struct McuRow {
    pub label: String,
    pub port: String,
    pub state: String,
    pub detail: String,
    /// ms since last ONLINE (None = never seen online this session)
    pub age_ms: Option<u128>,
}

/// What a site's run is doing right now. `Idle` is the pre-run and post-reset
/// state; it is never rendered as healthy — a site that has not run has not
/// passed anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Running,
    Done,
    Fault,
    /// The operator stopped the run (`A`). Distinct from `Fault`: nothing
    /// broke — a person ended it, and the station safed down on purpose.
    Aborted,
}

impl Phase {
    pub fn label(&self) -> &'static str {
        match self {
            Phase::Idle => "IDLE",
            Phase::Running => "RUNNING",
            Phase::Done => "DONE",
            Phase::Fault => "FAULT",
            Phase::Aborted => "ABORTED",
        }
    }
}

/// Whether a finished part is released to the sort handler. This is *not* the
/// DUT verdict: a `Pass` verdict alone never authorises sort (plan G3) — only a
/// signed station policy or a validated handler `SORT_ACK` does. SIM never
/// authorises, so `Inhibited` is the only value it produces; the field exists so
/// the console can never collapse "DUT PASS" and "released to sort" into one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
// SIM only ever produces `Inhibited` (it authorises no sort). `Pending`/`Ack`
// are the live station's vocabulary, kept here so the console can never be
// surprised by a state it has no word for.
#[allow(dead_code)]
pub enum SortState {
    #[default]
    Inhibited,
    Pending,
    Ack,
}

impl SortState {
    pub fn label(&self) -> &'static str {
        match self {
            SortState::Inhibited => "INHIBITED",
            SortState::Pending => "PENDING",
            SortState::Ack => "ACK",
        }
    }
}

/// One site's slot in the console: its events, the state they add up to, and
/// the summary derived from them once the run closed.
pub struct SiteState {
    pub site: u16,
    pub phase: Phase,
    /// Last `station_state` verbatim (`Identify`, `Hold`, ...) — the state text
    /// is presented as recorded, never translated into a friendlier word.
    pub state_text: String,
    /// The step the site is inside, from `step_begin`/`step_end` boundaries.
    pub current_step: Option<String>,
    /// The last recorded reason for a hold/fault, if any.
    pub reason: Option<String>,
    pub events: Vec<RunEvent>,
    /// Per-site summary, computed when the run finished (or on journal load).
    pub summary: Option<result::RunSummary>,
    /// Masked DUT identity. SIM records no per-site DUT SN (the fixture serial
    /// is shared, not a DUT), so this stays `None` and renders `—`; the field
    /// is the slot the live view model fills. Never invented.
    pub dut_id: Option<String>,
    /// Monotonic ms of the first/last event — the honest elapsed basis. The
    /// wall clock is never used for a duration (it can jump, plan G6).
    pub first_ts_mono: Option<u64>,
    pub last_ts_mono: Option<u64>,
    /// The last recorded measurement, verbatim; `None` is "nothing measured",
    /// never a zero.
    pub last_value: Option<String>,
    pub last_unit: Option<String>,
    /// Limits and bins: the columns the live view model supplies. SIM records no
    /// numeric limits/bins, so these stay `None` and render `—` — the structure
    /// exists, the data does not, and the console says so instead of guessing.
    pub ll: Option<String>,
    pub ul: Option<String>,
    pub hbin: Option<String>,
    pub sbin: Option<String>,
    /// First step that did not pass, tracked live (`<index>:<name>`); the
    /// summary refines it at close.
    pub first_failure: Option<String>,
    /// True when a fault landed *after* the last measurement, so that reading no
    /// longer describes a valid DUT state (plan Rev5: never show a stale value
    /// as a fresh one).
    pub value_stale: bool,
    /// Sort authorisation — separate from the verdict (plan G3).
    pub sort_state: SortState,
    /// True when the operator stopped this run (`A`). Set from the `Abort`
    /// station state; keeps an abort from ever reading as a fault.
    pub aborted: bool,
}

impl SiteState {
    fn new(site: u16) -> Self {
        Self {
            site,
            phase: Phase::Idle,
            state_text: String::from("—"),
            current_step: None,
            reason: None,
            events: Vec::new(),
            summary: None,
            dut_id: None,
            first_ts_mono: None,
            last_ts_mono: None,
            last_value: None,
            last_unit: None,
            ll: None,
            ul: None,
            hbin: None,
            sbin: None,
            first_failure: None,
            value_stale: false,
            sort_state: SortState::default(),
            aborted: false,
        }
    }

    /// Fold one event into the site's presented state. The rules mirror
    /// `bpic-ui`'s view model: state text verbatim, reason kept, step tracked
    /// by boundaries — and a fault is never rendered as anything else.
    pub fn absorb(&mut self, e: &RunEvent) {
        // The monotonic span is the honest elapsed basis: first and last event
        // this site recorded. Never the wall clock (it can jump, plan G6).
        if self.first_ts_mono.is_none() {
            self.first_ts_mono = Some(e.ts_mono_ms);
        }
        self.last_ts_mono = Some(e.ts_mono_ms);

        match e.kind {
            EventKind::StationState => {
                let state_name = e.payload.get("state").and_then(|v| v.as_str());
                if let Some(s) = state_name {
                    self.state_text = s.to_string();
                }
                if let Some(r) = e.payload.get("reason").and_then(|v| v.as_str()) {
                    self.reason = Some(r.to_string());
                    if state_name == Some("Abort") {
                        // An operator abort is intentional — not a fault. The
                        // phase lands ABORTED at RunFinished, and the safedown
                        // that follows is expected, so it must not flip this to
                        // FAULT.
                        self.aborted = true;
                    } else {
                        self.phase = Phase::Fault;
                    }
                    // A hold landing after a measurement leaves that reading
                    // stale: the DUT is no longer in the state it described.
                    if self.last_value.is_some() {
                        self.value_stale = true;
                    }
                }
            }
            EventKind::StepBegin => {
                if let Some(s) = e.payload.get("step").and_then(|v| v.as_str()) {
                    self.current_step = Some(s.to_string());
                }
            }
            EventKind::Measurement => {
                // The last recorded reading, verbatim. A null value is "nothing
                // measured", never a zero.
                self.last_value = render_json_value(e.payload.get("value"));
                self.last_unit = e
                    .payload
                    .get("unit")
                    .and_then(|v| v.as_str())
                    .map(|u| u.to_string());
                self.value_stale = false;
            }
            EventKind::StepEnd | EventKind::StepSkipped => {
                let step = self.current_step.take();
                match e.payload.get("outcome").and_then(|v| v.as_str()) {
                    // pass keeps the phase; a skip (no outcome) is a recorded
                    // decision, never a failure.
                    Some("pass") | None => {}
                    Some(tag) => {
                        if self.first_failure.is_none() {
                            self.first_failure = Some(first_failure_label(
                                e.payload.get("step_index").and_then(|v| v.as_u64()),
                                e.payload
                                    .get("step")
                                    .and_then(|v| v.as_str())
                                    .or(step.as_deref()),
                            ));
                        }
                        self.reason = e
                            .payload
                            .get("reason")
                            .and_then(|v| v.as_str())
                            .map(|r| format!("{tag}: {r}"));
                        self.phase = Phase::Fault;
                        if self.last_value.is_some() {
                            self.value_stale = true;
                        }
                    }
                }
            }
            EventKind::Verdict => {
                // A per-step verdict; a fail names the first failure live (the
                // summary refines it at close).
                if e.payload.get("verdict").and_then(|v| v.as_str()) == Some("fail")
                    && self.first_failure.is_none()
                {
                    if let Some(key) = e.payload.get("key").and_then(|v| v.as_str()) {
                        self.first_failure = Some(key.to_string());
                    }
                }
            }
            EventKind::SafeDown => {
                // An abort safes down on purpose; a fault safes down because
                // something broke. Only the latter is a fault.
                if !self.aborted {
                    self.phase = Phase::Fault;
                }
                self.reason
                    .get_or_insert_with(|| String::from("station safed down"));
                if self.last_value.is_some() {
                    self.value_stale = true;
                }
            }
            EventKind::ErrorRaised => {
                self.phase = Phase::Fault;
                if let Some(err) = e.payload.get("error").and_then(|v| v.as_str()) {
                    self.reason = Some(err.to_string());
                }
                if self.last_value.is_some() {
                    self.value_stale = true;
                }
            }
            EventKind::RunFinished => {
                self.phase = if self.aborted {
                    Phase::Aborted
                } else if self.phase != Phase::Fault {
                    Phase::Done
                } else {
                    Phase::Fault
                };
                self.current_step = None;
            }
            _ => {}
        }
        self.events.push(e.clone());
    }

    /// The monotonic span this site's events cover — the honest elapsed time.
    /// `None` before the first event.
    pub fn elapsed_ms(&self) -> Option<u64> {
        match (self.first_ts_mono, self.last_ts_mono) {
            (Some(a), Some(b)) if b >= a => Some(b - a),
            _ => None,
        }
    }

    /// The last reading as the table shows it: value, unit, and a `stale`
    /// marker when a fault landed after it. `—` when nothing was measured.
    pub fn last_value_display(&self) -> String {
        match &self.last_value {
            None => String::from("—"),
            Some(v) => {
                let mut s = v.clone();
                if let Some(u) = &self.last_unit {
                    s.push(' ');
                    s.push_str(u);
                }
                if self.value_stale {
                    s.push_str(" (stale)");
                }
                s
            }
        }
    }

    /// Recompute the summary from the events this site recorded.
    pub fn refresh_summary(&mut self) {
        if !self.events.is_empty() {
            self.summary = Some(result::summarise(&self.events));
        }
    }

    /// Per-step UART lines for this site (the same renderer `bpic uart-log`
    /// uses, so the pane and the file can never disagree).
    pub fn uart_lines(&self) -> Vec<String> {
        uart_log::render(&self.events)
            .lines()
            .map(|l| l.to_string())
            .collect()
    }
}

/// Messages the run workers and the MCU poller send to the console loop.
pub enum Msg {
    /// One event, streamed as it was recorded.
    Ev(RunEvent),
    /// A site's session returned; carries the final state name.
    SiteDone { site: u16, final_state: String },
    /// A site's session failed to start or blew up; the reason is shown, not
    /// swallowed.
    SiteErr { site: u16, err: String },
    /// A completed MCU liveness sweep (the poller's latest verdicts).
    /// On non-Windows builds nothing constructs it yet (the pane is filled
    /// from the config directly), hence the allow.
    #[cfg_attr(not(windows), allow(dead_code))]
    Mcu(Vec<McuRow>),
}

/// Screen regions the last frame drew, so a mouse click can be mapped back
/// to what it landed on. Recomputed every frame; never trusted across frames
/// (a stale rect would select the wrong site — the click would lie).
#[derive(Default)]
pub struct HitRegions {
    /// y of the pane-tab strip
    pub tabs_y: u16,
    /// (x_start, x_end, view) per tab
    pub tabs: Vec<(u16, u16, View)>,
    /// (row_y, site_index) per dashboard table row
    pub site_rows: Vec<(u16, usize)>,
}

/// Layout breakpoints (skill: responsive design — a pane below its minimum
/// folds away instead of shrinking; below the floor, say so).
pub const MIN_WIDTH: u16 = 60;
pub const MIN_HEIGHT: u16 = 12;
/// Dashboard detail pane needs ~42 columns beside the table; below this the
/// pane folds and `Enter` opens it as an overlay.
pub const DETAIL_FOLD_WIDTH: u16 = 100;
/// MCU table: EVIDENCE folds below this, LAST ONLINE below it too.
pub const MCU_EVIDENCE_FOLD_WIDTH: u16 = 90;
pub const MCU_AGE_FOLD_WIDTH: u16 = 72;

/// A verified sign-in for this process (`L`). Deliberately *not* persisted
/// across restarts: a privileged session that survives a reboot is an
/// unattended engineer seat, and "the console comes back ready to test"
/// means the operator console — signing in again is two keystrokes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub name: String,
    pub role: Role,
}

/// Everything the console holds.
pub struct App {
    /// The semantic palette every frame is drawn with (skill: semantic
    /// style tokens — no colour literal lives outside `tui::theme`).
    /// Resolved once at startup from `NO_COLOR`; a frame never re-reads the
    /// environment, so two frames of one session can never disagree.
    pub theme: Theme,
    pub view: View,
    pub selected: usize,
    pub sites: Vec<SiteState>,
    pub scenario: Scenario,
    pub scenario_name: String,
    /// The station mode in force. R1 serves SIM only; the `M` picker shows
    /// the rest with an honest refusal reason (see [`crate::StationMode`]).
    pub mode: StationMode,
    /// The mode picker overlay (`M`) and the highlighted mode.
    pub mode_open: bool,
    pub mode_selected: usize,
    /// The verified sign-in, if any (`L`). Engineer-gated views check this.
    pub session: Option<Session>,
    /// The sign-in overlay (`L`): the typed name, the typed password (in
    /// memory only — the store hashes it, the overlay masks it), which
    /// field has focus, and the last failure reason.
    pub login_open: bool,
    pub login_name: String,
    pub login_pw: String,
    pub login_pw_focus: bool,
    pub login_error: Option<String>,
    pub profile: String,
    pub run_id: String,
    /// Lot / route / operator identity for the header. SIM records none of
    /// these (no lot is scanned, no operator authenticates), so they stay
    /// `None` and render `—`; the live station profile fills them. The header
    /// structure exists so a real lot can never be mistaken for absent data.
    pub lot: Option<String>,
    pub route: Option<String>,
    pub operator: Option<String>,
    pub rx: Option<Receiver<Msg>>,
    /// Sites whose worker has reported (done or err) — run completes at N.
    pub finished_sites: usize,
    pub total_sites: usize,
    pub help: bool,
    /// Scroll offset of the Events/Uart/Result lists.
    pub scroll: u16,
    /// Follow mode: keep the list pinned to the newest line.
    pub follow: bool,
    pub status: String,
    pub journal_path: Option<std::path::PathBuf>,
    /// Where this install keeps its files (run journals under `logs/`, user
    /// recipes under `recipes/`, the MCU config at the top). Resolved once at
    /// startup by `crate::paths::data_dir`; the console never re-derives it.
    pub data_dir: std::path::PathBuf,
    /// True once the finished run's journal has been persisted — writing it
    /// twice would duplicate every line.
    pub journal_written: bool,
    /// Vim's `g` waits for its second half: `gg` jumps to the top of the
    /// list. A lone `g` does nothing until the next key resolves it.
    pub pending_g: bool,
    /// True once the frame has unsurfaced work (a drained message, a key,
    /// a resize): the loop draws only then, never on an unconditional tick.
    pub dirty: bool,
    /// Site-detail overlay, shown when the dashboard's detail pane is folded
    /// away (narrow terminals). `Enter` toggles it; `Esc` closes it.
    pub detail_open: bool,
    /// Station-health overlay (`F2`, Rev5 §4): mode, safety/handler/MES,
    /// storage, MCU summary — the system's health in one place.
    pub health_open: bool,
    /// Engineering-trace overlay (`F3`, Rev5 §4): the raw event journal, audit
    /// view — every recorded fact with its envelope, for diagnosis.
    pub trace_open: bool,
    /// Station-settings overlay (`F4`): the draft of `mcu_devices.toml` an
    /// engineer edits in place. `None` when closed — closing discards the
    /// draft, `s` is the only way anything reaches disk. See `tui::settings`.
    pub settings: Option<super::settings::Settings>,
    /// Declared TIB count behind the WIB (0 = not declared) — `[device]
    /// tib_count` in `mcu_devices.toml`, synced at startup, on hot-reload and
    /// on a settings save. A *stated* station fact: the health overlay shows
    /// it as declared, and the console never probes per-TIB state (no verified
    /// WIB fan-out frame exists).
    pub tib_count: u32,
    /// First `q`/Ctrl+C while a run is in flight arms the quit; the second
    /// press quits (the run's journal would not be written — losing it must
    /// be a conscious act).
    pub quit_armed: bool,
    /// Display-only site filter (`/`). Empty = no filter. It never changes
    /// data or machine state — only which rows the dashboard shows.
    pub filter: String,
    /// True while the operator is typing a filter (`/`); Enter commits it,
    /// Esc abandons it.
    pub filtering: bool,
    /// Visual mode (vim): `v` selects a range of lines in a list pane,
    /// `j`/`k` extend it, `y` yanks it to the clipboard, `Esc` returns to
    /// normal mode.
    pub visual: bool,
    /// Start of the visual selection (absolute line index).
    pub anchor: usize,
    /// End of the visual selection; `j`/`k` move it while visual is on.
    pub cursor: usize,
    /// Latest MCU liveness sweep (empty until the first poll or config load).
    pub mcu_rows: Vec<McuRow>,
    /// Where the device config lives, and why the pane may be inert.
    pub mcu_note: String,
    pub mcu_cfg_path: std::path::PathBuf,
    /// mtime of the config file at last reload — saving an edit hot-reloads,
    /// the same contract the standalone monitor keeps.
    pub mcu_cfg_mtime: Option<std::time::SystemTime>,
    /// The config shared with the Windows poller thread (hot-reload swaps
    /// its contents in place). None where no poller runs.
    pub mcu_shared: Option<std::sync::Arc<std::sync::Mutex<crate::mcu::config::DeviceConfig>>>,
    /// What the last frame drew where — mouse hit-testing.
    pub hit: HitRegions,
    pub recipe: Option<IrRecipe>,
    /// How `resolve_recipe` described the loaded recipe (a path, or the
    /// embedded marker). Persisted as `last_recipe` in `session.toml` so the
    /// console comes back with the operator's plan, not the bundled default.
    pub recipe_path: Option<String>,
    pub lint_warnings: Vec<String>,
    /// The worker channel kept alive for the console's whole life: dropping
    /// every sender would make the receiver report disconnect, which the loop
    /// reads as "no more events", not "run over".
    pub tx: Sender<Msg>,
    /// Cancellation handle for the run in flight. `A` sets it; every site
    /// worker's step gate observes it at the next step boundary. A fresh token
    /// is made per run, so a stale cancel can never reach a later run.
    pub abort_token: crate::step::AbortToken,
}

/// Scenario names in the order the console cycles them with `s`.
pub const SCENARIOS: &[&str] = &[
    "ok",
    "missing-suffix",
    "wrong-fixture",
    "partial-frame",
    "uncalibrated",
];

impl App {
    pub fn new(profile: &str, sites: u16, run_id: &str) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            theme: Theme::from_env(),
            view: View::default(),
            selected: 0,
            sites: (1..=sites).map(SiteState::new).collect(),
            scenario: Scenario::Ok,
            scenario_name: "ok".into(),
            mode: StationMode::default(),
            mode_open: false,
            mode_selected: 0,
            session: None,
            login_open: false,
            login_name: String::new(),
            login_pw: String::new(),
            login_pw_focus: false,
            login_error: None,
            profile: profile.to_string(),
            run_id: run_id.to_string(),
            lot: None,
            route: None,
            operator: None,
            rx: Some(rx),
            finished_sites: 0,
            total_sites: sites as usize,
            help: false,
            scroll: 0,
            follow: true,
            status: String::from("press r to run the recipe on all sites (sim)"),
            journal_path: None,
            // A sensible default so a hand-built App (tests, embedders) still
            // has a valid data dir; the console overwrites it from the CLI.
            data_dir: crate::paths::data_dir(None),
            journal_written: false,
            pending_g: false,
            dirty: true,
            detail_open: false,
            health_open: false,
            trace_open: false,
            settings: None,
            tib_count: 0,
            quit_armed: false,
            filter: String::new(),
            filtering: false,
            visual: false,
            anchor: 0,
            cursor: 0,
            mcu_rows: Vec::new(),
            mcu_note: String::new(),
            mcu_cfg_path: std::path::PathBuf::from("mcu_devices.toml"),
            mcu_cfg_mtime: None,
            mcu_shared: None,
            hit: HitRegions::default(),
            recipe: None,
            recipe_path: None,
            lint_warnings: Vec::new(),
            tx,
            abort_token: crate::step::AbortToken::default(),
        }
    }

    pub fn running(&self) -> bool {
        self.finished_sites < self.total_sites
            && self.sites.iter().any(|s| s.phase == Phase::Running)
    }

    pub fn site(&self) -> &SiteState {
        &self.sites[self.selected.min(self.sites.len() - 1)]
    }

    pub fn cycle_scenario(&mut self) {
        let i = SCENARIOS
            .iter()
            .position(|n| *n == self.scenario_name)
            .unwrap_or(0);
        let next = SCENARIOS[(i + 1) % SCENARIOS.len()];
        if let Ok(sc) = crate::scenario_from(next) {
            self.scenario = sc;
            self.scenario_name = next.to_string();
            self.status = format!("scenario: {next} (applies to the next run)");
        }
    }

    /// Reset every site to Idle — the console's "clear the board". A reset
    /// never erases a journal; it only clears the presentation.
    pub fn reset(&mut self) {
        for s in &mut self.sites {
            *s = SiteState::new(s.site);
        }
        self.finished_sites = 0;
        self.scroll = 0;
        self.detail_open = false;
        self.quit_armed = false;
        self.status = String::from("board reset (journal untouched)");
    }

    /// Yield stats over the sites that have a summary: the yield a station
    /// operator actually reads — passed / total-run, first failure named.
    pub fn yield_stats(&self) -> (usize, usize) {
        let mut pass = 0;
        let mut ran = 0;
        for s in &self.sites {
            if let Some(sum) = &s.summary {
                ran += 1;
                if sum.is_pass() {
                    pass += 1;
                }
            }
        }
        (pass, ran)
    }

    /// All events of all sites, in recorded order — for the "all sites" event
    /// list. Grouping by site stays available with `[`/`]`.
    pub fn all_events(&self) -> Vec<&RunEvent> {
        let mut v: Vec<&RunEvent> = self.sites.iter().flat_map(|s| s.events.iter()).collect();
        v.sort_by_key(|e| e.ts_mono_ms);
        v
    }

    /// Indices of the sites the dashboard shows under the current filter.
    /// Matching is over the facts the row already carries (site number, state
    /// text, DUT id, step, reason) — never over anything invented. Empty
    /// filter = every site.
    pub fn visible_sites(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.sites.len()).collect();
        }
        let f = self.filter.to_lowercase();
        (0..self.sites.len())
            .filter(|&i| {
                let s = &self.sites[i];
                s.site.to_string().contains(&f)
                    || s.state_text.to_lowercase().contains(&f)
                    || s.dut_id.as_deref().unwrap_or("").to_lowercase().contains(&f)
                    || s.current_step.as_deref().unwrap_or("").to_lowercase().contains(&f)
                    || s.reason.as_deref().unwrap_or("").to_lowercase().contains(&f)
            })
            .collect()
    }

    /// Move the dashboard selection to the next/previous *visible* site, so
    /// `j`/`k` never land on a row the filter hid. `delta` is +1/-1.
    pub fn move_selection(&mut self, delta: i64) {
        let vis = self.visible_sites();
        if vis.is_empty() {
            return;
        }
        let pos = vis
            .iter()
            .position(|&i| i == self.selected)
            .unwrap_or(0);
        let next = (pos as i64 + delta).clamp(0, vis.len() as i64 - 1) as usize;
        self.selected = vis[next];
    }
}

/// A measurement value rendered for the table: strings verbatim, numbers
/// formatted, null/absent as `None` ("nothing measured", never a zero).
fn render_json_value(v: Option<&serde_json::Value>) -> Option<String> {
    match v {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// The first-failure label, matching the summary's `<index>:<name>` shape so
/// the live table and the closed summary never disagree about what failed.
fn first_failure_label(index: Option<u64>, name: Option<&str>) -> String {
    match (index, name) {
        (Some(i), Some(n)) => format!("{i}:{n}"),
        (Some(i), None) => format!("{i}"),
        (None, Some(n)) => n.to_string(),
        (None, None) => String::from("?"),
    }
}
