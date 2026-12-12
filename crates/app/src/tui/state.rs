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

use crate::{result, uart_log};

/// The panes the console can show. `1`..=`5` select them directly.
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
/// verdict in words — `bpic-gui`'s vocabulary (ONLINE / OFFLINE / LINK
/// ERROR), plus NOT PROBED where no serial stack exists on this OS. The
/// word, not the colour, is the signal.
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
}

impl Phase {
    pub fn label(&self) -> &'static str {
        match self {
            Phase::Idle => "IDLE",
            Phase::Running => "RUNNING",
            Phase::Done => "DONE",
            Phase::Fault => "FAULT",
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
        }
    }

    /// Fold one event into the site's presented state. The rules mirror
    /// `bpic-ui`'s view model: state text verbatim, reason kept, step tracked
    /// by boundaries — and a fault is never rendered as anything else.
    pub fn absorb(&mut self, e: &RunEvent) {
        match e.kind {
            EventKind::StationState => {
                if let Some(s) = e.payload.get("state").and_then(|v| v.as_str()) {
                    self.state_text = s.to_string();
                }
                if let Some(r) = e.payload.get("reason").and_then(|v| v.as_str()) {
                    self.reason = Some(r.to_string());
                    self.phase = Phase::Fault;
                }
            }
            EventKind::StepBegin => {
                if let Some(s) = e.payload.get("step").and_then(|v| v.as_str()) {
                    self.current_step = Some(s.to_string());
                }
            }
            EventKind::StepEnd | EventKind::StepSkipped => {
                self.current_step = None;
                if e.payload.get("outcome").and_then(|v| v.as_str()) == Some("pass") {
                    // pass keeps whatever phase we have
                } else if let Some(tag) = e.payload.get("outcome").and_then(|v| v.as_str()) {
                    self.reason = e
                        .payload
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(|r| format!("{tag}: {r}"));
                    self.phase = Phase::Fault;
                }
            }
            EventKind::SafeDown => {
                self.phase = Phase::Fault;
                self.reason
                    .get_or_insert_with(|| String::from("station safed down"));
            }
            EventKind::ErrorRaised => {
                self.phase = Phase::Fault;
                if let Some(err) = e.payload.get("error").and_then(|v| v.as_str()) {
                    self.reason = Some(err.to_string());
                }
            }
            EventKind::RunFinished => {
                if self.phase != Phase::Fault {
                    self.phase = Phase::Done;
                }
                self.current_step = None;
            }
            _ => {}
        }
        self.events.push(e.clone());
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

/// Everything the console holds.
pub struct App {
    pub view: View,
    pub selected: usize,
    pub sites: Vec<SiteState>,
    pub scenario: Scenario,
    pub scenario_name: String,
    pub profile: String,
    pub run_id: String,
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
    /// True once the finished run's journal has been persisted — writing it
    /// twice would duplicate every line.
    pub journal_written: bool,
    /// Vim's `g` waits for its second half: `gg` jumps to the top of the
    /// list. A lone `g` does nothing until the next key resolves it.
    pub pending_g: bool,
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
    pub lint_warnings: Vec<String>,
    /// The worker channel kept alive for the console's whole life: dropping
    /// every sender would make the receiver report disconnect, which the loop
    /// reads as "no more events", not "run over".
    pub tx: Sender<Msg>,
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
            view: View::default(),
            selected: 0,
            sites: (1..=sites).map(SiteState::new).collect(),
            scenario: Scenario::Ok,
            scenario_name: "ok".into(),
            profile: profile.to_string(),
            run_id: run_id.to_string(),
            rx: Some(rx),
            finished_sites: 0,
            total_sites: sites as usize,
            help: false,
            scroll: 0,
            follow: true,
            status: String::from("press r to run the recipe on all sites (sim)"),
            journal_path: None,
            journal_written: false,
            pending_g: false,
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
            lint_warnings: Vec::new(),
            tx,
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
}
