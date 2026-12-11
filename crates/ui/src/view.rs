//! Operator view model (plan §4) — read-only presentation data.
//!
//! Built from typed state, or derived from a replayed journal. It never
//! contains coordinates, widgets or ANSI: those are decided in `render`, and a
//! UI profile may only choose labels, optional columns, order and priority.

use bpic_domain::event::{EventKind, RunEvent};

/// Operating mode shown in the header. `Prod` is never set in this slice: the
/// production paths are deliberately unwired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Sim,
    Eng,
    Prod,
}

impl Mode {
    pub fn label(&self) -> &'static str {
        match self {
            Mode::Sim => "SIM",
            Mode::Eng => "ENG",
            Mode::Prod => "PROD",
        }
    }
}

/// Subsystem health. Rendered as text as well as colour, so a fault is
/// legible without colour (plan §4: text, not color only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Ok,
    Warn,
    Fault,
    /// Not measured. Unknown is never rendered as healthy.
    #[default]
    Unknown,
}

impl Health {
    pub fn label(&self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Warn => "WARN",
            Health::Fault => "FAULT",
            Health::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StationInfo {
    pub adapter: String,
    /// Digest of the signed station profile, not a name an operator can type.
    pub profile_hash: String,
    pub lot: String,
    pub route: String,
    pub ft_stage: String,
    pub operator_role: String,
}

#[derive(Debug, Clone)]
pub struct SiteRow {
    pub site: u16,
    pub dut_id: String,
    /// Verbatim station state text (`Running`, `HOLD`, `Quarantine`, ...).
    pub state: String,
    pub current_test: String,
    pub elapsed_s: u32,
    pub last_value: Option<String>,
    pub unit: String,
    pub ll: String,
    pub ul: String,
    pub hbin: Option<String>,
    pub sbin: Option<String>,
    pub first_failure: Option<String>,
    /// False ⇒ the value is not a fresh reading and must be labeled stale.
    pub value_fresh: bool,
    /// Skipped measurements are never rendered as a pass or a fresh reading.
    pub skipped: bool,
    /// "DUT PASS" and "released to sort" are different facts (plan §4).
    pub released_to_sort: bool,
}

impl SiteRow {
    /// Display string for a view-model field (plan §4: fields come from the
    /// versioned read-only view model, never from a plugin).
    pub fn field(&self, name: &str) -> String {
        let none = "—";
        match name {
            "site" => self.site.to_string(),
            "state" => self.state.clone(),
            "dut_id" => self.dut_id.clone(),
            "current_test" => {
                if self.current_test.is_empty() {
                    none.into()
                } else {
                    self.current_test.clone()
                }
            }
            "elapsed" => format!("{}s", self.elapsed_s),
            "last_value" => match &self.last_value {
                // Never present a stale reading as fresh (plan §4).
                Some(v) if self.value_fresh && !self.skipped => format!("{v}{}", self.unit),
                Some(v) if self.skipped => "skipped".to_string(),
                Some(v) => format!("{v}{} (stale)", self.unit),
                None => none.into(),
            },
            "unit" => {
                if self.unit.is_empty() {
                    none.into()
                } else {
                    self.unit.clone()
                }
            }
            "ll" => self.ll.clone(),
            "ul" => self.ul.clone(),
            "hbin" => self.hbin.clone().unwrap_or_else(|| none.into()),
            "sbin" => self.sbin.clone().unwrap_or_else(|| none.into()),
            "first_failure" => self.first_failure.clone().unwrap_or_else(|| none.into()),
            // Unknown field: refuse to invent a value.
            _ => "?".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct YieldStats {
    pub tested: u32,
    pub first_pass: u32,
    pub retest: u32,
    /// Final pass count; the denominator is `tested` and is always shown.
    pub final_pass: u32,
}

#[derive(Debug, Clone, Default)]
pub struct RunView {
    pub mode: Mode,
    pub station: StationInfo,
    pub safety: Health,
    pub handler: Health,
    pub mes: Health,
    pub sites: Vec<SiteRow>,
    /// Selected site index; stays stable across resizes (plan §4).
    pub selected: usize,
    /// First visible site row; the table scrolls, the selection does not move.
    pub scroll: usize,
    pub stats: YieldStats,
    pub pending_uploads: usize,
    /// Oldest alert first; rendered in the footer.
    pub alerts: Vec<String>,
}

impl RunView {
    pub fn selected_row(&self) -> Option<&SiteRow> {
        self.sites.get(self.selected)
    }
}

/// Derive a view from replayed journal events (offline investigation only).
///
/// Read-only and total: unknown or partial journals yield a view whose health
/// stays `Unknown` rather than implying a healthy station.
pub fn from_events(events: &[RunEvent]) -> RunView {
    let mut view = RunView::default();
    for e in events {
        match e.kind {
            EventKind::StationState => {
                if let Some(s) = e.payload.get("state").and_then(|v| v.as_str()) {
                    upsert_site(&mut view, e.site, |row| row.state = s.to_string());
                }
                if e.payload.get("reason").is_some() {
                    if let Some(r) = e.payload.get("reason").and_then(|v| v.as_str()) {
                        view.alerts.push(format!("site {}: {r}", e.site));
                    }
                    view.safety = Health::Fault;
                }
            }
            EventKind::Measurement => {
                upsert_site(&mut view, e.site, |row| {
                    row.current_test = e
                        .payload
                        .get("key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if let Some(v) = e.payload.get("value").and_then(|v| v.as_str()) {
                        row.last_value = Some(v.to_string());
                        row.value_fresh = true;
                    }
                });
            }
            EventKind::Verdict => {
                let verdict = e
                    .payload
                    .get("verdict")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                upsert_site(&mut view, e.site, |row| {
                    row.state = verdict.to_uppercase();
                    if verdict == "fail" {
                        row.first_failure = e
                            .payload
                            .get("key")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                    }
                });
                match verdict {
                    "pass" => view.stats.tested += 1,
                    "fail" => {
                        view.stats.tested += 1;
                        view.alerts.push(format!("site {} failed", e.site));
                    }
                    _ => {}
                }
            }
            EventKind::SafeDown => view.safety = Health::Warn,
            EventKind::ErrorRaised => {
                view.safety = Health::Fault;
                if let Some(msg) = e.payload.get("error").and_then(|v| v.as_str()) {
                    view.alerts.push(format!("site {}: {msg}", e.site));
                }
            }
            // Step boundaries carry the name a step is known by. The row shows
            // the name, so the operator can tell which step a value came from
            // without the colour doing any of the work.
            EventKind::StepBegin => {
                if let Some(name) = e.payload.get("step").and_then(|v| v.as_str()) {
                    upsert_site(&mut view, e.site, |row| {
                        row.current_test = name.to_string();
                        row.value_fresh = false;
                    });
                }
            }
            EventKind::StepSkipped => {
                let name = e
                    .payload
                    .get("step")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                upsert_site(&mut view, e.site, |row| {
                    row.skipped = true;
                    if !name.is_empty() {
                        row.current_test = name;
                    }
                });
            }
            EventKind::StepEnd => {
                // A step that did not pass leaves its reason on the row; a step
                // that passed changes nothing the operator already knows.
                let outcome = e.payload.get("outcome").and_then(|v| v.as_str());
                if matches!(outcome, Some("fail") | Some("refused") | Some("not_run")) {
                    if let Some(reason) = e.payload.get("reason").and_then(|v| v.as_str()) {
                        view.alerts.push(format!("site {}: {reason}", e.site));
                    }
                    view.safety = Health::Fault;
                }
            }
            EventKind::CommandRx
            | EventKind::CommandTx
            | EventKind::RunStarted
            | EventKind::RunFinished
            | EventKind::TraceEvicted
            | EventKind::StorageRefused => {}
        }
    }
    view
}

fn upsert_site(view: &mut RunView, site: u16, f: impl FnOnce(&mut SiteRow)) {
    let idx = match view.sites.iter().position(|r| r.site == site) {
        Some(i) => i,
        None => {
            view.sites.push(SiteRow {
                site,
                ..Default::default()
            });
            view.sites.len() - 1
        }
    };
    f(&mut view.sites[idx]);
}

impl Default for SiteRow {
    fn default() -> Self {
        Self {
            site: 0,
            dut_id: String::new(),
            state: "Idle".into(),
            current_test: String::new(),
            elapsed_s: 0,
            last_value: None,
            unit: String::new(),
            ll: "—".into(),
            ul: "—".into(),
            hbin: None,
            sbin: None,
            first_failure: None,
            value_fresh: false,
            skipped: false,
            released_to_sort: false,
        }
    }
}
