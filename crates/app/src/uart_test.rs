//! Live UART probe — the binary's one narrow live-I/O surface, and strictly
//! an engineering tool (C1 evidence gathering, plan §6).
//!
//! What it is: open a Windows COM port, send allow-listed read-only `tt_*`
//! commands through the *same* [`bpic_cyg`] frame codec the sim runs use,
//! and print the parsed responses. What it is not: a run. No recipe, no
//! journal, no state machine, no verdict — the output is evidence for a
//! human or an agent comparing against `.pi/wib-bridge.ps1`, not a station
//! result.
//!
//! Safety model (mirrors `.pi/wib-bridge.ps1`, verified against the live
//! WIB fixture):
//! - the default command set is the read-only allow-list below;
//! - anything else needs `--allow-write`;
//! - a hard deny-list (reset / write / power / motion / counter /
//!   baud-select) is refused even with `--allow-write`;
//! - the port is never energized beyond opening the FTDI VCP; DTR/RTS are
//!   asserted exactly as every working probe asserted them.

use std::time::{Duration, Instant};

use bpic_cyg::{FrameReader, Response};
use bpic_hal::UartPort;

use crate::tools::{Outcome, Report};

/// Commands the probe may send without any flag. Each one was verified
/// read-only against the live WIB fixture (2026-12-11 session: `tt_info` →
/// 388 B `fixture_done`, `tt_brddetect` → `board_detect=0`,
/// `tt_rfixture_station` → `calibration_done`, `tt_read_calibration_values`
/// → gain/current tables).
pub const READ_ONLY_ALLOWLIST: &[&str] = &[
    "tt_info",
    "tt_brddetect",
    "tt_rfixture_station",
    "tt_read_calibration_values",
];

/// What the command gate decided about one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// On the read-only allow-list.
    Allowed,
    /// Not allow-listed, not denied: needs `--allow-write`.
    NeedsAllowWrite,
    /// Never sent, whatever the flags say, with the reason.
    Denied(&'static str),
}

/// Classify a command against the allow/deny lists. The deny patterns are
/// the ones the session safety rules name explicitly: `tt_rst`, `tt_w*`,
/// `*pwr*`, `tt_fixture_in|out|up|down`, `tt_mcu_cnt_add`,
/// `tt_baudrate_pc_sel_*`.
pub fn classify(cmd: &str) -> Verdict {
    let c = cmd.trim();
    if c.is_empty() {
        return Verdict::Denied("empty command");
    }
    if READ_ONLY_ALLOWLIST
        .iter()
        .any(|a| a.eq_ignore_ascii_case(c))
    {
        return Verdict::Allowed;
    }
    let lower = c.to_ascii_lowercase();
    const DENIED_PREFIXES: &[(&str, &str)] = &[
        ("tt_rst", "fixture reset"),
        ("tt_fixture_", "fixture motion (in/out/up/down)"),
        ("tt_mcu_cnt_add", "MCU counter write"),
        ("tt_baudrate_pc_sel", "baud-rate select"),
        ("tt_w", "write command"),
    ];
    for (prefix, why) in DENIED_PREFIXES {
        if lower.starts_with(prefix) {
            return Verdict::Denied(why);
        }
    }
    if lower.contains("pwr") {
        return Verdict::Denied("power command");
    }
    Verdict::NeedsAllowWrite
}

/// A parsed response body: `label<delim>value` fields, plus the lines that
/// carried no delimiter (kept, never dropped — the response said what it
/// said, and hiding it would be inventing a cleaner fixture than exists).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedBody {
    pub fields: Vec<(String, String)>,
    pub extra: Vec<String>,
}

/// Split a response body into fields on the first `:` or `=`. Both
/// delimiters are live evidence, not guesses: `tt_info` answers with `:`,
/// `tt_brddetect` with `=`. The command echo itself is dropped; everything
/// else without a delimiter lands in `extra`.
pub fn parse_body(body: &str, cmd: &str) -> ParsedBody {
    let mut out = ParsedBody::default();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.eq_ignore_ascii_case(cmd) {
            continue; // blank line or command echo, not data
        }
        match line.find([':', '=']) {
            Some(i) => {
                let key = line[..i].trim().to_string();
                let value = line[i + 1..].trim().to_string();
                out.fields.push((key, value));
            }
            None => out.extra.push(line.to_string()),
        }
    }
    out
}

/// The outcome of sending one command — the shape both the human report
/// and the `--json` output consume.
#[derive(Debug, Clone)]
pub struct CmdResult {
    pub cmd: String,
    pub ok: bool,
    pub elapsed_ms: u128,
    pub bytes: usize,
    /// The completion marker that ended the frame (`fixture_done`,
    /// `calibration_done`, `_done`) — it varies per command; live evidence.
    pub completion: Option<String>,
    /// The answer's body text: between the first CRLF and the completion
    /// marker, command echo dropped by [`parse_body`]. Empty on a failed
    /// exchange — a timeout has no body, only the bytes seen (`raw`). The
    /// live step backend judges the device's answer from this; the probe's
    /// report renders `fields`/`extra`.
    pub body: String,
    pub fields: Vec<(String, String)>,
    pub extra: Vec<String>,
    pub error: Option<String>,
    /// Raw response bytes (or everything seen on timeout), lossy text.
    pub raw: String,
}

/// CR/LF-safe rendering for one-line reports — the same discipline
/// `uart_log` keeps: one line means one event.
//
// The Windows probe is the only production caller; the tests call it on every
// platform. On a non-Windows, non-test build it is therefore unreferenced and
// the dead_code lint fires — but it is platform-gated, not dead. Scoped to this
// item only.
#[allow(dead_code)]
fn escape_ctrl(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

/// Between polls. Short enough that a real 85 ms `tt_info` still reports
/// ~85 ms; long enough not to spin the CPU.
const POLL: Duration = Duration::from_millis(2);
/// One read chunk. The fixture's largest known response is 388 B, but the
/// calibration tables can grow, and the codec caps frames at 64 KiB anyway.
const READ_CHUNK: usize = 8192;

/// Send `cmd`, then pump the port into `reader` until the CYG codec yields
/// a complete response or `timeout` passes. Generic over [`UartPort`] so
/// the unit tests drive it with a scripted fake; on timeout the command is
/// reported `ok: false` with the bytes seen — a fixture that went quiet is
/// evidence, not a crash.
pub fn exchange(
    port: &mut dyn UartPort,
    reader: &mut FrameReader,
    cmd: &str,
    timeout: Duration,
) -> CmdResult {
    let start = Instant::now();
    let mut seen = Vec::new();
    let req = FrameReader::encode_request(cmd);
    if let Err(e) = port.write_bytes(&req) {
        return failed(cmd, start, 0, Some(format!("write: {e}")), seen);
    }
    let mut bytes = 0usize;
    loop {
        match port.read_bytes(READ_CHUNK) {
            Ok(chunk) if !chunk.is_empty() => {
                bytes += chunk.len();
                seen.extend_from_slice(&chunk);
                match reader.feed(&chunk) {
                    Ok(responses) if !responses.is_empty() => {
                        return succeeded(cmd, start, bytes, responses);
                    }
                    Ok(_) => {}
                    Err(e) => return failed(cmd, start, bytes, Some(e.to_string()), seen),
                }
            }
            Ok(_) => {
                if start.elapsed() >= timeout {
                    return failed(
                        cmd,
                        start,
                        bytes,
                        Some(format!(
                            "timeout after {} ms; {} byte(s) seen, no completion marker",
                            timeout.as_millis(),
                            bytes
                        )),
                        seen,
                    );
                }
                std::thread::sleep(POLL);
            }
            Err(e) => return failed(cmd, start, bytes, Some(format!("read: {e}")), seen),
        }
    }
}

fn succeeded(cmd: &str, start: Instant, bytes: usize, responses: Vec<Response>) -> CmdResult {
    let first = &responses[0];
    let body = first.body_str();
    let mut parsed = parse_body(&body, cmd);
    if responses.len() > 1 {
        // Untagged stream: extra frames after the answer are noted, never
        // silently swallowed.
        parsed.extra.push(format!(
            "[probe] {} further frame(s) arrived with the answer",
            responses.len() - 1
        ));
    }
    CmdResult {
        cmd: cmd.to_string(),
        ok: true,
        elapsed_ms: start.elapsed().as_millis(),
        bytes,
        completion: Some(String::from_utf8_lossy(&first.completion).into_owned()),
        body,
        fields: parsed.fields,
        extra: parsed.extra,
        error: None,
        raw: String::from_utf8_lossy(&first.raw).into_owned(),
    }
}

fn failed(
    cmd: &str,
    start: Instant,
    bytes: usize,
    error: Option<String>,
    seen: Vec<u8>,
) -> CmdResult {
    CmdResult {
        cmd: cmd.to_string(),
        ok: false,
        elapsed_ms: start.elapsed().as_millis(),
        bytes,
        completion: None,
        body: String::new(),
        fields: Vec::new(),
        extra: Vec::new(),
        error,
        raw: String::from_utf8_lossy(&seen).into_owned(),
    }
}

/// Everything the `uart-test` subcommand carries.
#[derive(Debug, Clone)]
pub struct UartTestRequest {
    /// Fixture MCU COM port, e.g. `COM3`.
    pub port: String,
    pub baud: u32,
    /// Empty ⇒ the read-only allow-list.
    pub cmds: Vec<String>,
    /// Per-command response timeout.
    pub timeout: Duration,
    /// Machine-readable output instead of human lines.
    pub json: bool,
    /// Allow commands outside the read-only allow-list (the deny-list
    /// still applies — `--allow-write` never overrides it).
    pub allow_write: bool,
}

impl Default for UartTestRequest {
    fn default() -> Self {
        Self {
            port: "COM3".into(),
            baud: 230400,
            cmds: Vec::new(),
            timeout: Duration::from_millis(4000),
            json: false,
            allow_write: false,
        }
    }
}

/// The requested commands after defaulting (empty ⇒ allow-list).
fn requested_cmds(req: &UartTestRequest) -> Vec<String> {
    if req.cmds.is_empty() {
        READ_ONLY_ALLOWLIST.iter().map(|s| s.to_string()).collect()
    } else {
        req.cmds.clone()
    }
}

/// Gate pass: what the allow/deny decision means for each requested
/// command, as report lines. Returns (lines, sendable count, blocked
/// count). Runs *before* the port is opened: a refused command is an
/// operator error and must not cost a device handle.
//
// Platform-gated like `escape_ctrl`: the Windows probe is the only production
// caller, the tests cover it everywhere, so a non-Windows non-test build sees
// it unreferenced. Scoped to this item only.
#[allow(dead_code)]
fn gate(cmds: &[String], allow_write: bool) -> (Vec<String>, usize, usize) {
    let mut lines = Vec::new();
    let mut sendable = 0usize;
    let mut blocked = 0usize;
    for c in cmds {
        match classify(c) {
            Verdict::Allowed => sendable += 1,
            Verdict::NeedsAllowWrite => {
                if allow_write {
                    lines.push(format!(
                        "  sending  {c} — outside allow-list, permitted by --allow-write"
                    ));
                    sendable += 1;
                } else {
                    lines.push(format!(
                        "  skipped  {c} — not on the read-only allow-list (pass --allow-write to send it)"
                    ));
                    blocked += 1;
                }
            }
            Verdict::Denied(why) => {
                lines.push(format!(
                    "  REFUSED  {c} ({why}) — hard deny-list; --allow-write does not override"
                ));
                blocked += 1;
            }
        }
    }
    (lines, sendable, blocked)
}

/// Run the probe and render a [`Report`]. Exit 0 only when every requested
/// command produced a complete frame and nothing was refused or skipped.
/// Windows opens the port through [`bpic_hal::windows::WinUartPort`]; any
/// other platform refuses with a clear line — the transport does not exist
/// there, and pretending otherwise would be a lie an operator could trust.
pub fn run(req: &UartTestRequest) -> Report {
    let cmds = requested_cmds(req);
    #[cfg(windows)]
    {
        live(req, &cmds)
    }
    #[cfg(not(windows))]
    {
        Report {
            lines: vec![
                "uart-test: the live UART transport (bpic_hal::windows::WinUartPort) exists only on Windows".to_string(),
                format!("requested: {}", cmds.join(", ")),
            ],
            outcome: Outcome::Diagnostics,
        }
    }
}

/// The Windows live path: gate → open → per-command exchange → render.
#[cfg(windows)]
fn live(req: &UartTestRequest, cmds: &[String]) -> Report {
    use bpic_hal::windows::{UartConfig, WinUartPort};

    let (gate_lines, sendable, blocked) = gate(cmds, req.allow_write);
    let mut lines = vec![format!(
        "[uart-test] {} @ {} 8N1 DTR/RTS=1/1 — engineering probe, not a station run",
        req.port, req.baud
    )];
    lines.extend(gate_lines);
    if sendable == 0 {
        lines.push("nothing to send: every requested command was refused or skipped".to_string());
        return Report {
            lines,
            outcome: Outcome::Diagnostics,
        };
    }

    let cfg = UartConfig {
        port_name: req.port.clone(),
        baud: req.baud,
        ..Default::default()
    };
    let mut port = match WinUartPort::open(&cfg) {
        Ok(p) => {
            lines.push(format!("open OK: {}", req.port));
            p
        }
        Err(e) => {
            lines.push(format!("open FAILED: {e}"));
            lines.push(
                "hint: is the FTDI cable in this port, and is no other program holding it? \
                 the VCP allows one owner at a time."
                    .to_string(),
            );
            return Report {
                lines,
                outcome: Outcome::Diagnostics,
            };
        }
    };

    let mut reader = FrameReader::new(Default::default());
    let mut results: Vec<CmdResult> = Vec::new();
    for c in cmds {
        let send = match classify(c) {
            Verdict::Allowed => true,
            Verdict::NeedsAllowWrite => req.allow_write,
            Verdict::Denied(_) => false,
        };
        if !send {
            continue; // already reported by the gate pass
        }
        // Clean channel per command, exactly like the verified bridge: a
        // late reply from a timed-out command must never be read as the
        // answer to the next one.
        if let Err(e) = port.purge_input() {
            lines.push(format!("  purge before {c}: {e} (continuing anyway)"));
        }
        results.push(exchange(&mut port, &mut reader, c, req.timeout));
    }

    if req.json {
        match serde_json::to_string_pretty(&json_results(&results)) {
            Ok(j) => lines.push(j),
            Err(e) => lines.push(format!("json error: {e}")),
        }
    } else {
        for r in &results {
            lines.push(String::new());
            lines.push(format!("--- {} + LF ---", r.cmd));
            if r.ok {
                lines.push(format!(
                    "  ok    {} B  {} ms  marker={}",
                    r.bytes,
                    r.elapsed_ms,
                    r.completion.as_deref().unwrap_or("?")
                ));
                for (k, v) in &r.fields {
                    lines.push(format!("  {k:<28}= {v}"));
                }
                for e in &r.extra {
                    lines.push(format!("  extra: {e}"));
                }
            } else {
                lines.push(format!(
                    "  FAIL  {} B  {} ms  {}",
                    r.bytes,
                    r.elapsed_ms,
                    r.error.as_deref().unwrap_or("no response")
                ));
                if !r.raw.is_empty() {
                    lines.push(format!("  seen: {}", escape_ctrl(&r.raw)));
                }
            }
        }
    }

    let all_ok = !results.is_empty() && results.iter().all(|r| r.ok);
    let outcome = if all_ok && blocked == 0 {
        Outcome::Ok
    } else {
        Outcome::Diagnostics
    };
    Report { lines, outcome }
}

/// The `--json` shape: one object per command, fields as a map, the raw
/// response carried alongside so machine consumers never lose evidence.
#[cfg(windows)]
fn json_results(results: &[CmdResult]) -> serde_json::Value {
    use serde_json::json;
    let arr: Vec<serde_json::Value> = results
        .iter()
        .map(|r| {
            let fields: serde_json::Map<String, serde_json::Value> = r
                .fields
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            json!({
                "cmd": r.cmd,
                "ok": r.ok,
                "elapsed_ms": r.elapsed_ms,
                "bytes": r.bytes,
                "completion": r.completion,
                "fields": fields,
                "extra": r.extra,
                "error": r.error,
                "raw": r.raw,
            })
        })
        .collect();
    json!(arr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bpic_domain::Result as DomainResult;

    /// A scripted port: queued response chunks come out one per read; the
    /// write side records bytes and can be told to fail. CI stays offline —
    /// nothing here touches a real COM port.
    struct ScriptedPort {
        written: Vec<Vec<u8>>,
        chunks: std::collections::VecDeque<Vec<u8>>,
        write_fails: bool,
    }

    impl ScriptedPort {
        fn with_chunks(chunks: Vec<&[u8]>) -> Self {
            Self {
                written: Vec::new(),
                chunks: chunks.into_iter().map(|c| c.to_vec()).collect(),
                write_fails: false,
            }
        }
    }

    impl UartPort for ScriptedPort {
        fn write_bytes(&mut self, bytes: &[u8]) -> DomainResult<()> {
            if self.write_fails {
                return Err("scripted write failure".into());
            }
            self.written.push(bytes.to_vec());
            Ok(())
        }
        fn read_bytes(&mut self, _max: usize) -> DomainResult<Vec<u8>> {
            Ok(self.chunks.pop_front().unwrap_or_default())
        }
        fn purge_input(&mut self) -> DomainResult<()> {
            // Scripted chunks are deterministic: nothing stale can be queued.
            Ok(())
        }
    }

    fn reader() -> FrameReader {
        FrameReader::new(Default::default())
    }

    #[test]
    fn the_allowlist_is_exactly_the_verified_read_only_commands() {
        for c in [
            "tt_info",
            "tt_brddetect",
            "tt_rfixture_station",
            "tt_read_calibration_values",
        ] {
            assert_eq!(classify(c), Verdict::Allowed, "{c}");
        }
        assert_eq!(classify("TT_INFO"), Verdict::Allowed);
    }

    #[test]
    fn the_denylist_beats_everything() {
        for c in [
            "tt_rst",
            "tt_wlmp",
            "tt_wcal",
            "tt_pwr_on",
            "tt_fixture_up",
            "tt_fixture_down",
            "tt_fixture_in",
            "tt_fixture_out",
            "tt_mcu_cnt_add",
            "tt_baudrate_pc_sel_230400",
        ] {
            assert!(
                matches!(classify(c), Verdict::Denied(_)),
                "{c} must be denied"
            );
        }
    }

    #[test]
    fn empty_commands_are_refused() {
        assert!(matches!(classify(""), Verdict::Denied(_)));
        assert!(matches!(classify("   "), Verdict::Denied(_)));
    }

    #[test]
    fn unknown_commands_need_the_explicit_flag() {
        assert_eq!(classify("get_adc_value"), Verdict::NeedsAllowWrite);
        assert_eq!(classify("FIXTURE_SN"), Verdict::NeedsAllowWrite);
    }

    #[test]
    fn the_gate_counts_sendable_and_blocked_separately() {
        let cmds = vec![
            "tt_info".to_string(),
            "tt_rst".to_string(),
            "get_adc_value".to_string(),
        ];
        let (lines, sendable, blocked) = gate(&cmds, false);
        assert_eq!(sendable, 1);
        assert_eq!(blocked, 2);
        assert_eq!(lines.len(), 2);
        // --allow-write lets get_adc_value through …
        let (lines2, sendable2, blocked2) = gate(&cmds, true);
        assert_eq!(sendable2, 2);
        assert_eq!(blocked2, 1);
        assert_eq!(lines2.len(), 2);
        // … but never tt_rst.
        assert!(lines2
            .iter()
            .any(|l| l.contains("REFUSED") && l.contains("tt_rst")));
    }

    #[test]
    fn parse_body_handles_both_live_delimiters_and_drops_the_echo() {
        let body = "tt_info\r\nMCU_Version: CYG_GEN4\r\nPCB_VER: MCUCB-538\r\nboard_detect=0\r\nweird line";
        let p = parse_body(body, "tt_info");
        assert_eq!(
            p.fields,
            vec![
                ("MCU_Version".to_string(), "CYG_GEN4".to_string()),
                ("PCB_VER".to_string(), "MCUCB-538".to_string()),
                ("board_detect".to_string(), "0".to_string()),
            ]
        );
        assert_eq!(p.extra, vec!["weird line".to_string()]);
    }

    #[test]
    fn exchange_sends_lf_and_parses_a_whole_frame() {
        let mut port = ScriptedPort::with_chunks(vec![
            b"\r\ntt_brddetect\r\nboard_detect=0\r\nfixture_done" as &[u8],
        ]);
        let mut r = reader();
        let out = exchange(
            &mut port,
            &mut r,
            "tt_brddetect",
            Duration::from_millis(500),
        );
        assert!(out.ok, "{:?}", out.error);
        // LF terminator — the vendor contract (audit F1, MCU.lua:20,402).
        assert_eq!(port.written[0], b"tt_brddetect\n");
        assert_eq!(out.completion.as_deref(), Some("fixture_done"));
        assert_eq!(
            out.fields,
            vec![("board_detect".to_string(), "0".to_string())]
        );
        assert!(out.bytes > 0);
    }

    #[test]
    fn exchange_assembles_a_frame_split_across_reads() {
        let mut port = ScriptedPort::with_chunks(vec![
            b"\r\ntt_info\r\nMCU_Version: CYG" as &[u8],
            b"_GEN4\r\nfixture_done",
        ]);
        let mut r = reader();
        let out = exchange(&mut port, &mut r, "tt_info", Duration::from_millis(500));
        assert!(out.ok, "{:?}", out.error);
        assert_eq!(out.completion.as_deref(), Some("fixture_done"));
        assert!(out
            .fields
            .iter()
            .any(|(k, v)| k == "MCU_Version" && v == "CYG_GEN4"));
    }

    #[test]
    fn exchange_reports_a_quiet_fixture_as_a_timeout_not_a_crash() {
        let mut port = ScriptedPort::with_chunks(vec![]);
        let mut r = reader();
        let start = Instant::now();
        let out = exchange(
            &mut port,
            &mut r,
            "get_adc_value",
            Duration::from_millis(60),
        );
        assert!(!out.ok);
        let err = out.error.expect("timeout carries an error");
        assert!(err.contains("timeout"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(2));
        // LF terminator (audit F1) — the request on the wire, bytes exact.
        assert_eq!(port.written[0], b"get_adc_value\n");
    }

    #[test]
    fn exchange_surfaces_write_failures() {
        let mut port = ScriptedPort::with_chunks(vec![]);
        port.write_fails = true;
        let mut r = reader();
        let out = exchange(&mut port, &mut r, "tt_info", Duration::from_millis(100));
        assert!(!out.ok);
        assert!(out.error.unwrap().contains("write"));
    }

    #[test]
    fn escape_ctrl_keeps_one_line_per_event() {
        assert_eq!(escape_ctrl("a\r\nb"), "a\\r\\nb");
    }
}
