//! The UART log: a per-step, human-readable trace derived from the journal.
//!
//! Every vendor station this project was audited against keeps one — Trantest
//! routes every `FileWriteLogCommand` (`logType="LogUART"`) through the DUT's own
//! serial port object, CYG opens `LOG_DATE_PATH/UART/<prefix>_UART.txt` per run.
//! The reason is practical: an operator at the station debugs with `tail -f`, not
//! with a JSON parser.
//!
//! The journal stays the authoritative record. This file is a *view*, regenerated
//! from the same events by [`render`], so it can never disagree with the journal
//! about what happened — and it is written line-by-line and flushed, so a run
//! that dies mid-step still leaves the steps it did reach.

use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use bpic_domain::event::{RunEvent, STEP_INDEX_KEY, STEP_KEY};
use bpic_domain::Result;

/// Suffix used when the log path is derived from a journal path.
pub const DEFAULT_SUFFIX: &str = ".uart.log";

/// Derive a UART log path from a journal path.
pub fn path_for(journal: &Path) -> PathBuf {
    let mut name = journal
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".to_string());
    // `run.jsonl` → `run.jsonl.uart.log`; a caller-supplied name is left alone.
    if !name.ends_with(DEFAULT_SUFFIX) {
        name.push_str(DEFAULT_SUFFIX);
    }
    journal.with_file_name(name)
}

/// A UART log file, flushed per line.
///
/// Flushing is the point: an unflushed log is a log of the steps that happened
/// *after* the crash, which is the opposite of what a debug log is for.
pub struct UartLog {
    path: PathBuf,
    writer: BufWriter<std::fs::File>,
}

impl UartLog {
    /// Create (or truncate) the log and write its header.
    ///
    /// # Errors
    ///
    /// Propagates any I/O failure. The caller has already passed storage
    /// preflight for the journal; a failure here is reported, never retried into
    /// a different location.
    pub fn create(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let file = std::fs::File::create(&path)?;
        let mut me = Self {
            path,
            writer: BufWriter::new(file),
        };
        me.raw_line(
            "# bpic UART log — derived from the run journal; the journal is authoritative",
        )?;
        Ok(me)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one already-rendered line.
    pub fn write_line(&mut self, line: &str) -> Result<()> {
        self.raw_line(line)
    }

    fn raw_line(&mut self, line: &str) -> Result<()> {
        writeln!(self.writer, "{line}")?;
        self.writer.flush()?;
        Ok(())
    }

    /// Consume the writer. The log is closed; the journal is unaffected.
    pub fn finish(mut self) -> Result<()> {
        self.writer.flush()?;
        Ok(())
    }
}

/// Render one event as a log line.
///
/// Total by design: an event whose payload does not look like what its kind
/// suggests still produces a line, because dropping it from a debug log would
/// hide exactly the moment someone needs to look at.
pub fn render_event(e: &RunEvent) -> String {
    let step = e.payload.get(STEP_KEY).and_then(|v| v.as_str());
    let index = e.payload.get(STEP_INDEX_KEY).and_then(|v| v.as_u64());
    let where_ = match (step, index) {
        (Some(name), Some(i)) => format!("step {i}:{name}"),
        (Some(name), None) => format!("step {name}"),
        (None, _) => "run".to_string(),
    };
    let detail = detail(e);
    format!(
        "[{}] site {} {:<22} {}",
        e.ts_wall,
        e.site,
        format!("{where_} {}", e.kind_tag()),
        detail
    )
}

/// The payload-specific part of a log line.
fn detail(e: &RunEvent) -> String {
    let p = &e.payload;
    let s = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("");
    match e.kind_tag() {
        "command_tx" => format!("TX {}", s("cmd")),
        // Raw bytes, newlines made visible: this is the evidence, and an
        // embedded newline must not be able to forge a log line.
        "command_rx" => format!("RX {}", escape(s("raw"))),
        "measurement" => {
            let value = p.get("value").and_then(|v| v.as_str());
            match value {
                Some(v) => format!("{} = {v}", s("key")),
                None => format!(
                    "{} = (none){}",
                    s("key"),
                    if s("detail").is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", s("detail"))
                    }
                ),
            }
        }
        "verdict" => format!("{}: {} ({})", s("key"), s("verdict"), s("detail")),
        "step_begin" => format!("--> start ({})", s("recipe")),
        "step_end" => match p.get("outcome").and_then(|v| v.as_str()) {
            None | Some("pass") => "<-- done".to_string(),
            Some(tag) => format!("<-- {tag}{}", reason_suffix(e)),
        },
        "step_skipped" => format!("~~ skipped{}", reason_suffix(e)),
        "station_state" => format!("state {}{}", s("state"), reason_suffix(e)),
        "error_raised" => format!("!! {}", s("error")),
        "safe_down" => "!! station safed down".to_string(),
        "run_started" => format!("=== run {} ({}/{})", s("mode"), s("adapter"), s("scenario")),
        "run_finished" => format!("=== finished ({})", s("final_state")),
        "trace_evicted" => format!(
            "trace evicted from {} ({} bytes lost)",
            s("evicted_run"),
            p.get("bytes_lost").and_then(|v| v.as_u64()).unwrap_or(0)
        ),
        "storage_refused" => format!("!! storage refused: {}", s("error")),
        other => format!("(unrecognised kind {other})"),
    }
}

fn reason_suffix(e: &RunEvent) -> String {
    match e.payload.get("reason").and_then(|v| v.as_str()) {
        Some(r) => format!(": {r}"),
        None => String::new(),
    }
}

/// Make a raw payload safe to put on one line.
///
/// The whole log is only useful if one line means one event; a DUT reply
/// containing a newline would otherwise forge the next line.
fn escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

/// Render a whole journal.
pub fn render(events: &[RunEvent]) -> String {
    let mut out = String::new();
    out.push_str("# bpic UART log — derived from the run journal; the journal is authoritative\n");
    for e in events {
        out.push_str(&render_event(e));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpic_domain::event::{EventBuilder, EventKind, StepRef};

    fn events() -> Vec<RunEvent> {
        let mut ev = EventBuilder::new("R-LOG", "A1");
        let mut v = Vec::new();
        v.push(ev.event(
            0,
            EventKind::RunStarted,
            serde_json::json!({
            "mode": "sim", "adapter": "cyg", "scenario": "Ok"}),
        ));
        ev.with_step(StepRef {
            name: "fixture_sn".into(),
            index: 0,
        });
        v.push(ev.event(
            0,
            EventKind::StepBegin,
            serde_json::json!({"recipe": "fixture.identity"}),
        ));
        v.push(ev.event(
            0,
            EventKind::CommandTx,
            serde_json::json!({"cmd": "FIXTURE_SN"}),
        ));
        v.push(ev.event(
            0,
            EventKind::CommandRx,
            serde_json::json!({"raw": "ok\r\nSN:X\r\n_done"}),
        ));
        v.push(ev.event(
            0,
            EventKind::Measurement,
            serde_json::json!({"key": "calibration.status", "value": serde_json::Value::Null,
                "detail": "no dated factor set in the reply"}),
        ));
        v.push(ev.event(
            0,
            EventKind::StepEnd,
            serde_json::json!({"outcome": "fail", "reason": "no factors"}),
        ));
        ev.clear_step();
        v.push(ev.event(0, EventKind::SafeDown, serde_json::json!({})));
        v
    }

    #[test]
    fn one_event_is_always_one_line() {
        // A reply containing a newline must not be able to forge a log line.
        let lines = render(&events());
        assert_eq!(lines.lines().count(), events().len() + 1, "{lines}");
        assert!(lines.contains("RX ok\\r\\nSN:X\\r\\n_done"), "{lines}");
    }

    #[test]
    fn every_line_names_the_step_it_belongs_to() {
        let text = render(&events());
        let lines: Vec<&str> = text.lines().skip(1).collect();
        for line in &lines[1..=5] {
            assert!(line.contains("step 0:fixture_sn"), "{line}");
        }
        // Events outside a step say so, rather than inheriting a stale name.
        assert!(lines.last().unwrap().contains(" run "), "{lines:?}");
    }

    #[test]
    fn a_missing_measurement_is_shown_as_missing() {
        let text = render(&events());
        assert!(
            text.contains("calibration.status = (none) — no dated factor set in the reply"),
            "{text}"
        );
    }

    #[test]
    fn the_log_is_flushed_per_line() {
        let dir = std::env::temp_dir().join(format!("bpic-uart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("run.jsonl.uart.log");
        {
            let mut log = UartLog::create(&path).unwrap();
            for e in events() {
                log.write_line(&render_event(&e)).unwrap();
            }
            // No explicit finish: the file must already be complete on disk.
        }
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert_eq!(on_disk.lines().count(), events().len() + 1, "{on_disk}");
        assert_eq!(
            path_for(Path::new("a/b.jsonl")),
            PathBuf::from("a/b.jsonl.uart.log")
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
