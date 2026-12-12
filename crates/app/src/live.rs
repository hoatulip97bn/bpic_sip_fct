//! The live (hardware) step backend: the recipe's measure vocabulary over a
//! real UART, journaled in the same shape the sim backend produces.
//!
//! Why this module exists (audit gap D1): the sim backend proved the recipe
//! semantics offline; the station still has to run the same plan against the
//! fixture. The contract is *same journal shape, same verdicts* — a run
//! recorded here must be comparable with one recorded in sim, so CI evidence
//! and bench evidence mean the same thing. The parity test at the bottom of
//! this file is the standing proof: the shipped template, run on both
//! backends, journals the same event sequence with the same payloads (the
//! `command_rx` bytes excepted — those are the transport's own evidence).
//!
//! What is wired, and why only this:
//!
//! * `mcu.selfcheck` → wire `tt_selfcheck_pwr-vol_1`, the command the
//!   vendor's driver sends (`instrument/MCU.lua` `_MCU.selfcheck`; the
//!   `-cur` variant sits commented out in the vendor source and is not sent
//!   here either). The verdict is the device's: an empty reply or one
//!   carrying "error" is `0`, anything else `1` — the station never invents
//!   a self-check result.
//! * `mcu.getinfo` → wire `tt_info` (verified read-only on the 2026-12-11
//!   bench session: 388 B, `fixture_done`) and read the requested field out
//!   of the `KEY:value` lines, exactly as the vendor's `_MCU.GetInfo` reads
//!   its parsed info table. The vendor caches the table across items; this
//!   backend re-reads the frame per item, because a cache hit would journal
//!   evidence the device did not just give, and a stale serial in the
//!   journal is worse than one extra frame on the wire. The key match is
//!   exact, as the vendor's table lookup is exact.
//! * `fixture.delay` → the wait itself, `param1` milliseconds. It measures
//!   nothing, so nothing is journaled as a measurement: the journal records
//!   the wait, not a value.
//! * Everything else refuses. Identity capture needs a trace-verified wire
//!   contract (the parity register in `crates/cyg`): capturing a serial the
//!   station cannot prove is worse than not capturing one.
//!
//! `timeout_ms` is enforced here (audit gap D10): every wire exchange runs
//! through [`crate::uart_test::exchange`], which pumps the port against the
//! CYG codec until the completion marker or the deadline. A timeout is
//! evidence, not a crash: the bytes seen are reported in the refusal, and
//! the item refuses — a fixture that went quiet did not fail a limit, the
//! station could not complete the item.
//!
//! The probe's write gate does not apply here, and must not be confused with
//! it: [`crate::uart_test::classify`] protects against a human typing an
//! arbitrary command at an engineering probe. A station run sends only the
//! wire commands its linted recipe's functions map to — the constants below,
//! each traced to vendor evidence. The vocabulary gate is the recipe lint
//! (`R1_FUNCTIONS`), not the probe's allow-list.

use std::path::Path;
use std::time::Duration;

use bpic_cyg::FrameReader;
use bpic_domain::event::EventKind;
use bpic_domain::Result;
use bpic_hal::UartPort;

use crate::mcu::config::McuEntry;

use crate::step::{
    validate_step, EventSink, MeasureCall, PlanStep, StepBackend, StepOutcome, Vars,
};
use crate::uart_test::{self, CmdResult};

/// The self-check command, as the vendor's driver sends it
/// (`instrument/MCU.lua` `_MCU.selfcheck`).
const WIRE_SELFCHECK: &str = "tt_selfcheck_pwr-vol_1";

/// The fixture information command: the source of the vendor's parsed info
/// table (`_MCU.ReadInfo` → `parseData`), verified read-only on the
/// 2026-12-11 bench session.
const WIRE_INFO: &str = "tt_info";

/// The fixture link a live run will use, opened from the station's device
/// config.
///
/// The device config (`mcu_devices.toml`, resolved through the console's data
/// directory) is the one statement of how the station is wired; the run path
/// reads it instead of inventing a port. The first `[[mcu]]` entry is the
/// fixture link — the station's own convention: the sample config declares the
/// WIB first, and the vendor's FCT runs against one fixture. The entry travels
/// back so the run report can name the link it used.
///
/// The entry's `transport` decides how the link is opened: `serial` (a COM
/// port, Windows backend) or `tcp` (a LAN/IP endpoint, any platform — audit
/// F6: the fixture's wire contract is transport-agnostic, so a station
/// without a COM cable can still run against a device server on the LAN).
///
/// Refuses, with a reason, when the config is missing or unreadable, declares
/// no device, or the declared transport cannot be opened here: a run that
/// cannot reach a fixture must say so, and never guess a port.
pub fn open_fixture_port(devices: &Path) -> Result<(Box<dyn UartPort>, McuEntry)> {
    open_fixture_port_cfg(devices)
}

fn open_fixture_port_cfg(devices: &Path) -> Result<(Box<dyn UartPort>, McuEntry)> {
    let cfg = crate::mcu::config::load(devices)?;
    let Some(entry) = cfg.mcu.first().cloned() else {
        return Err(format!(
            "no [[mcu]] device declared in {}; configure the fixture link before a live run",
            devices.display()
        )
        .into());
    };
    open_entry(&entry)
}

/// Open one configured entry over its declared transport.
///
/// `config::load` has already refused unknown vocabulary, so the catch-all
/// arm below is belt-and-braces for a hand-built entry (e.g. a test):
/// an unknown transport is a refusal, never a silent downgrade to serial.
fn open_entry(entry: &McuEntry) -> Result<(Box<dyn UartPort>, McuEntry)> {
    match entry.transport.as_str() {
        "tcp" => {
            let link = bpic_hal::tcp::TcpLink::connect(&entry.address)?;
            Ok((Box::new(link), entry.clone()))
        }
        "serial" => open_serial(entry),
        other => Err(format!(
            "unknown transport '{other}' for link '{}'; supported: serial, tcp",
            entry.display_label()
        )
        .into()),
    }
}

#[cfg(windows)]
fn open_serial(entry: &McuEntry) -> Result<(Box<dyn UartPort>, McuEntry)> {
    use bpic_hal::windows::{UartConfig, WinUartPort};
    let port = WinUartPort::open(&UartConfig {
        port_name: entry.port.clone(),
        baud: entry.baud,
        // hal's defaults: both lines asserted, as the verified fixture
        // session had them.
        ..Default::default()
    })?;
    Ok((Box::new(port), entry.clone()))
}

#[cfg(not(windows))]
fn open_serial(entry: &McuEntry) -> Result<(Box<dyn UartPort>, McuEntry)> {
    Err(format!(
        "mode 'online' over transport 'serial' needs the Windows UART backend (bpic_hal::windows::WinUartPort); on this platform declare transport = \"tcp\" with the fixture endpoint's ip:port (link '{}')",
        entry.display_label()
    )
    .into())
}

/// A step backend bound to an opened fixture MCU port.
///
/// One owner per port, as [`UartPort`] requires: the session opens the port,
/// binds it here, and runs the recipe to completion before the handle is
/// dropped.
pub struct LiveBackend<'a> {
    port: &'a mut dyn UartPort,
    reader: FrameReader,
    /// The serial a station would expect; `None` means none was bound.
    pub expected_sn: Option<&'a str>,
}

impl<'a> LiveBackend<'a> {
    /// Bind the backend to an opened port. The completion profile is the
    /// default: the P1 firmware marks frames with `_done`, `fixture_done` or
    /// `calibration_done`, and the codec accepts all three.
    pub fn new(port: &'a mut dyn UartPort, expected_sn: Option<&'a str>) -> Self {
        Self {
            port,
            reader: FrameReader::new(Default::default()),
            expected_sn,
        }
    }

    /// One wire exchange: clean channel first, then the timeout-enforced
    /// pump.
    ///
    /// The purge is hygiene, not evidence — if the handle is so broken that
    /// purging fails, the exchange itself fails and the item refuses, which
    /// is where a transport fault belongs. What the purge protects is the
    /// evidence: a late reply from a timed-out command must never be read as
    /// the answer to this one.
    fn exchange(&mut self, cmd: &str, timeout_ms: u64) -> CmdResult {
        let _ = self.port.purge_input();
        uart_test::exchange(
            self.port,
            &mut self.reader,
            cmd,
            Duration::from_millis(timeout_ms),
        )
    }

    /// `MCU.selfcheck`: the device's own verdict, in the vendor's words.
    ///
    /// `instrument/MCU.lua` `_MCU.selfcheck` returns 0 when the reply is
    /// empty or carries "error", 1 otherwise. The station never invents a
    /// self-check result — it reports what the device answered.
    fn selfcheck(&mut self, call: &MeasureCall) -> Result<(String, String)> {
        let res = self.exchange(WIRE_SELFCHECK, call.timeout_ms);
        if !res.ok {
            return Err(res
                .error
                .unwrap_or_else(|| format!("{WIRE_SELFCHECK}: no answer"))
                .into());
        }
        let verdict = if res.body.trim().is_empty()
            || res.body.to_ascii_lowercase().contains("error")
        {
            "0"
        } else {
            "1"
        };
        Ok((verdict.to_string(), res.body))
    }

    /// `MCU.GetInfo`: one field out of the fixture information frame.
    ///
    /// A field the fixture did not answer with refuses rather than guesses —
    /// the vendor's own fallback is a failure marker, and a marker is not a
    /// value the station may capture.
    fn getinfo(&mut self, field: &str, call: &MeasureCall) -> Result<(String, String)> {
        let res = self.exchange(WIRE_INFO, call.timeout_ms);
        if !res.ok {
            return Err(res
                .error
                .unwrap_or_else(|| format!("{WIRE_INFO}: no answer"))
                .into());
        }
        match res.fields.iter().find(|(k, _)| k == field) {
            Some((_, value)) => Ok((value.clone(), res.body)),
            None => Err(format!("fixture info carries no value for field '{field}'").into()),
        }
    }
}

impl StepBackend for LiveBackend<'_> {
    fn capture(
        &mut self,
        step: &PlanStep,
        _vars: &mut Vars,
        sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        let capability = match &step.capability {
            Some(c) => c.clone(),
            None => {
                return Ok(StepOutcome::Refused(
                    "capture step without capability".into(),
                ))
            }
        };
        match capability.as_str() {
            "fixture.identity.read" | "chip.identity.read" | "calibration.status.read" => {
                // The wire contract for identity is a format assumption until
                // the parity register confirms it against real traces
                // (`crates/cyg`): parsing never invents values. Capturing a
                // serial the station cannot prove is worse than not capturing
                // one — refuse, with the reason on the record.
                sink.emit(
                    0,
                    EventKind::ErrorRaised,
                    serde_json::json!({"error": format!("capability {capability} is not scripted by the live backend")}),
                )?;
                Ok(StepOutcome::Refused(format!(
                    "capability '{capability}' needs a trace-verified wire contract (parity register); the live backend scripts measure only"
                )))
            }
            other => {
                sink.emit(
                    0,
                    EventKind::ErrorRaised,
                    serde_json::json!({"error": format!("unknown capability {other}")}),
                )?;
                Ok(StepOutcome::Refused(format!(
                    "capability '{other}' is not implemented by this build"
                )))
            }
        }
    }

    fn validate(
        &mut self,
        step: &PlanStep,
        vars: &Vars,
        sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        // A rule is a judgement about evidence, shared with the sim backend
        // so it cannot mean different things on different transports.
        validate_step(step, vars, self.expected_sn, sink)
    }

    fn measure(
        &mut self,
        _step: &PlanStep,
        call: &MeasureCall,
        sink: &mut EventSink,
    ) -> Result<StepOutcome> {
        // The call is journaled exactly as the sim backend journals it — same
        // function name, same fields, same order: what was asked, what came
        // back, and only then what it measured. The journal shape is the
        // contract that makes bench evidence and CI evidence comparable; the
        // wire command is an implementation detail of the function, not a
        // second vocabulary in the journal.
        sink.emit(
            0,
            EventKind::CommandTx,
            serde_json::json!({
                "cmd": call.function,
                "param1": call.param1,
                "timeout_ms": call.timeout_ms,
            }),
        )?;
        // Function names are matched case-insensitively, as the vendor
        // lowercases the FUNCTION column before dispatch (sequence.py).
        let measured: Result<(String, String)> =
            match call.function.to_ascii_lowercase().as_str() {
                "mcu.selfcheck" => self.selfcheck(call),
                "mcu.getinfo" => match call.param1.as_deref() {
                    Some(field) => self.getinfo(field, call),
                    None => Err("live: MCU.GetInfo needs the info field as param1".into()),
                },
                // The wait itself. param1 is the delay in milliseconds (the
                // plan's UNIT column says ms). Nothing is measured, so
                // nothing is journaled as a measurement. A delay that cannot
                // say how long to wait refuses rather than silently not
                // waiting: on hardware, measuring an unsettled DUT is worse
                // than saying no. (The timeout column does not cap the wait:
                // it governs wire exchanges, and this is not one.)
                "fixture.delay" => {
                    return match call.param1.as_deref().and_then(|p| p.trim().parse::<u64>().ok())
                    {
                        Some(ms) => {
                            std::thread::sleep(Duration::from_millis(ms));
                            Ok(StepOutcome::Pass)
                        }
                        None => {
                            let reason = "fixture.delay needs param1 in milliseconds";
                            sink.emit(
                                0,
                                EventKind::ErrorRaised,
                                serde_json::json!({"error": reason}),
                            )?;
                            Ok(StepOutcome::Refused(reason.into()))
                        }
                    };
                }
                // Not scripted by this build: refuse in the journal, never
                // answer with a guess.
                other => {
                    return Ok(StepOutcome::Refused(format!(
                        "function '{other}' is not scripted by the live backend"
                    )))
                }
            };
        match measured {
            Ok((value, raw)) => {
                sink.emit(
                    0,
                    EventKind::CommandRx,
                    serde_json::json!({"raw": raw}),
                )?;
                sink.emit(
                    0,
                    EventKind::Measurement,
                    serde_json::json!({"key": call.function, "value": value}),
                )?;
                Ok(StepOutcome::Pass)
            }
            Err(e) => {
                sink.emit(
                    0,
                    EventKind::ErrorRaised,
                    serde_json::json!({"error": e.to_string()}),
                )?;
                Ok(StepOutcome::Refused(e.to_string()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::step::execute;

    /// A scripted port: queued response chunks come out one per read;
    /// `silent` makes it a fixture that went quiet mid-exchange. CI stays
    /// hardware-free — nothing here touches a real COM port.
    struct FakePort {
        chunks: std::collections::VecDeque<Vec<u8>>,
        written: Vec<Vec<u8>>,
        purges: usize,
        silent: bool,
    }

    impl FakePort {
        fn answering(script: &[&[u8]]) -> Self {
            Self {
                chunks: script.iter().map(|c| c.to_vec()).collect(),
                written: Vec::new(),
                purges: 0,
                silent: false,
            }
        }
        fn silent() -> Self {
            Self {
                chunks: std::collections::VecDeque::new(),
                written: Vec::new(),
                purges: 0,
                silent: true,
            }
        }
        fn last_write(&self) -> String {
            String::from_utf8_lossy(self.written.last().map(|v| v.as_slice()).unwrap_or(b""))
                .into_owned()
        }
    }

    impl UartPort for FakePort {
        fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
            self.written.push(bytes.to_vec());
            Ok(())
        }
        fn read_bytes(&mut self, _max: usize) -> Result<Vec<u8>> {
            if self.silent {
                return Ok(Vec::new());
            }
            Ok(self.chunks.pop_front().unwrap_or_default())
        }
        fn purge_input(&mut self) -> Result<()> {
            self.purges += 1;
            Ok(())
        }
    }

    /// The info frame the bench session verified: `KEY:value` lines, the
    /// fields the BPIC plans ask for, framed with `fixture_done`'s sibling.
    const INFO_FRAME: &[u8] = b"ok\r\nFixture_Vendor:CYG\r\nMCUCB_SN:53701101304\r\nMCU_Version:20201203_1615_V5A_C\r\nMCUCB_CNT:431\r\n_done";

    fn measure_step() -> PlanStep {
        PlanStep {
            index: 0,
            name: "SELF_TEST".into(),
            capability: None,
            rule_ref: None,
            measure: None,
            skipped: false,
        }
    }

    fn call(function: &str, param1: Option<&str>, timeout_ms: u64) -> MeasureCall {
        MeasureCall {
            function: function.into(),
            param1: param1.map(|p| p.into()),
            param2: None,
            timeout_ms,
        }
    }

    fn tags(sink: &EventSink) -> Vec<String> {
        sink.events()
            .iter()
            .map(|e| e.kind_tag().to_string())
            .collect()
    }

    #[test]
    fn selfcheck_reports_the_device_verdict_on_a_clean_reply() {
        let mut port = FakePort::answering(&[b"ok\r\nSELFTEST-PASS\r\n_done"]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("MCU.selfcheck", None, 500), &mut sink)
            .unwrap();
        assert!(matches!(outcome, StepOutcome::Pass));
        // The wire command is the vendor's, LF-terminated (audit F1:
        // `SendDetectString = "\n"`, MCU.lua:20,402).
        assert_eq!(port.last_write(), "tt_selfcheck_pwr-vol_1\n");
        // The journal: asked, answered, measured — a clean reply is verdict 1.
        assert_eq!(
            tags(&sink),
            vec!["command_tx", "command_rx", "measurement"]
        );
        assert_eq!(sink.events()[0].payload["cmd"], "MCU.selfcheck");
        assert_eq!(sink.events()[0].payload["timeout_ms"], 500);
        assert_eq!(sink.events()[1].payload["raw"], "SELFTEST-PASS");
        assert_eq!(sink.events()[2].payload["key"], "MCU.selfcheck");
        assert_eq!(sink.events()[2].payload["value"], "1");
    }

    #[test]
    fn a_selfcheck_reply_carrying_error_is_verdict_zero() {
        let mut port = FakePort::answering(&[b"ok\r\nerror: vol out of range\r\n_done"]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("MCU.selfcheck", None, 500), &mut sink)
            .unwrap();
        // The backend reports the device's verdict; judging it against the
        // plan's limits is the executor's job, not the transport's.
        assert!(matches!(outcome, StepOutcome::Pass));
        assert_eq!(sink.events()[2].payload["value"], "0");
    }

    #[test]
    fn an_empty_selfcheck_reply_is_verdict_zero() {
        let mut port = FakePort::answering(&[b"ok\r\n\r\n_done"]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        backend
            .measure(&measure_step(), &call("MCU.selfcheck", None, 500), &mut sink)
            .unwrap();
        assert_eq!(sink.events()[2].payload["value"], "0");
    }

    #[test]
    fn getinfo_reads_the_requested_field_from_the_info_frame() {
        let mut port = FakePort::answering(&[INFO_FRAME]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(
                &measure_step(),
                &call("MCU.GetInfo", Some("MCUCB_SN"), 500),
                &mut sink,
            )
            .unwrap();
        assert!(matches!(outcome, StepOutcome::Pass));
        // One info frame answers every field the plan asks of it; the
        // request is LF-terminated per the vendor contract (audit F1).
        assert_eq!(port.last_write(), "tt_info\n");
        assert_eq!(sink.events()[2].payload["key"], "MCU.GetInfo");
        assert_eq!(sink.events()[2].payload["value"], "53701101304");
    }

    #[test]
    fn getinfo_refuses_a_field_the_fixture_did_not_answer() {
        let mut port = FakePort::answering(&[INFO_FRAME]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(
                &measure_step(),
                &call("MCU.GetInfo", Some("FIXTURE_SN"), 500),
                &mut sink,
            )
            .unwrap();
        match outcome {
            StepOutcome::Refused(reason) => assert!(reason.contains("no value for field")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        // A refusal carries its reason, and no measurement masquerades as a value.
        assert_eq!(tags(&sink), vec!["command_tx", "error_raised"]);
    }

    #[test]
    fn getinfo_without_param1_refuses() {
        let mut port = FakePort::answering(&[INFO_FRAME]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("MCU.GetInfo", None, 500), &mut sink)
            .unwrap();
        match outcome {
            StepOutcome::Refused(reason) => assert!(reason.contains("needs the info field")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        // Nothing was sent: the call cannot be performed before it is written.
        assert!(port.written.is_empty());
    }

    #[test]
    fn a_silent_fixture_times_out_and_refuses_with_the_bytes_seen() {
        // D10: timeout_ms is enforced, not merely journaled. The refusal is
        // evidence — a fixture that went quiet did not fail a limit.
        let mut port = FakePort::silent();
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("MCU.selfcheck", None, 30), &mut sink)
            .unwrap();
        match &outcome {
            StepOutcome::Refused(reason) => {
                assert!(reason.contains("timeout after 30 ms"), "{reason}");
                assert!(reason.contains("0 byte(s) seen"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(sink.events()[1].payload["error"], outcome_refused(&outcome));
    }

    /// The refusal text, lifted so the assertion above can compare the
    /// journal's error event with the outcome without borrowing twice.
    fn outcome_refused(outcome: &StepOutcome) -> String {
        match outcome {
            StepOutcome::Refused(reason) => reason.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn delay_waits_without_touching_the_wire() {
        let mut port = FakePort::answering(&[]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("fixture.delay", Some("1"), 4000), &mut sink)
            .unwrap();
        assert!(matches!(outcome, StepOutcome::Pass));
        // The wait is not a command: no bytes, no answer, no measurement.
        assert!(port.written.is_empty());
        assert_eq!(tags(&sink), vec!["command_tx"]);
    }

    #[test]
    fn delay_without_param1_refuses_rather_than_silently_not_waiting() {
        let mut port = FakePort::answering(&[]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("fixture.delay", None, 4000), &mut sink)
            .unwrap();
        match outcome {
            StepOutcome::Refused(reason) => assert!(reason.contains("param1 in milliseconds")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(tags(&sink), vec!["command_tx", "error_raised"]);
    }

    #[test]
    fn an_unknown_function_refuses_in_the_journal() {
        let mut port = FakePort::answering(&[]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend
            .measure(&measure_step(), &call("MCU.SendCmd", None, 500), &mut sink)
            .unwrap();
        match outcome {
            StepOutcome::Refused(reason) => assert!(reason.contains("not scripted by the live backend")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        // A refusal is distinct from a failure: nothing measured, no guess sent.
        assert!(port.written.is_empty());
        assert_eq!(tags(&sink), vec!["command_tx"]);
    }

    #[test]
    fn identity_capture_refuses_until_the_wire_contract_is_verified() {
        let mut port = FakePort::answering(&[]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut vars = Vars::default();
        let mut sink = EventSink::new("R1", "A1");
        let step = PlanStep {
            capability: Some("fixture.identity.read".into()),
            ..measure_step()
        };
        let outcome = backend.capture(&step, &mut vars, &mut sink).unwrap();
        match outcome {
            StepOutcome::Refused(reason) => assert!(reason.contains("parity register")),
            other => panic!("expected a refusal, got {other:?}"),
        }
        // The refusal is a message in the journal, and nothing was captured.
        assert_eq!(tags(&sink), vec!["error_raised"]);
        assert!(vars.get("SELF_TEST").is_none());

        // An unknown capability is a different refusal: not implemented at all.
        let mut sink = EventSink::new("R1", "A1");
        let step = PlanStep {
            capability: Some("fixture.warp_drive".into()),
            ..measure_step()
        };
        let outcome = backend.capture(&step, &mut vars, &mut sink).unwrap();
        match outcome {
            StepOutcome::Refused(reason) => {
                assert!(reason.contains("not implemented by this build"), "{reason}")
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        // Nothing went to the wire for either capability.
        assert!(port.written.is_empty());
    }

    #[test]
    fn every_wire_command_starts_from_a_clean_channel() {
        // A late reply from a timed-out command must never be read as the
        // answer to the next one: one purge per exchange, before the write.
        let mut port = FakePort::answering(&[
            b"ok\r\nSELFTEST-PASS\r\n_done",
            b"ok\r\nSELFTEST-PASS\r\n_done",
        ]);
        let mut backend = LiveBackend::new(&mut port, None);
        let mut sink = EventSink::new("R1", "A1");
        for _ in 0..2 {
            backend
                .measure(&measure_step(), &call("MCU.selfcheck", None, 500), &mut sink)
                .unwrap();
        }
        assert_eq!(port.purges, 2);
        assert_eq!(port.purges, port.written.len());
    }

    #[test]
    fn validate_rules_mean_the_same_on_both_transports() {
        // The rules are shared with the sim backend (validate_step), so a
        // judgement about evidence cannot depend on the transport that
        // captured it. Two rules, pass and fail, plus the unknown-rule guard.
        let mut port = FakePort::answering(&[]);
        let mut backend = LiveBackend::new(&mut port, Some("SIM-FIX-0001"));
        let mut sink = EventSink::new("R1", "A1");
        let mut vars = Vars::default();
        vars.set("fixture_sn", "SIM-FIX-0001");
        let step = PlanStep {
            name: "fixture_sn".into(),
            rule_ref: Some("station_profile.expected_fixture".into()),
            ..measure_step()
        };
        let outcome = backend.validate(&step, &vars, &mut sink).unwrap();
        assert!(matches!(outcome, StepOutcome::Pass));
        assert_eq!(sink.events()[0].payload["verdict"], "pass");

        let mut vars = Vars::default();
        vars.set("fixture_sn", "OTHER-FIX-9999");
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend.validate(&step, &vars, &mut sink).unwrap();
        assert!(matches!(outcome, StepOutcome::Fail(_)));
        assert_eq!(sink.events()[0].payload["verdict"], "fail");

        // Calibration evidence is judged from the captured reply, not trusted.
        let mut vars = Vars::default();
        vars.set("cal", "ok\r\nCAL:20260820\r\n_done");
        let step = PlanStep {
            name: "cal".into(),
            rule_ref: Some("calibration.required".into()),
            ..measure_step()
        };
        let mut sink = EventSink::new("R1", "A1");
        let outcome = backend.validate(&step, &vars, &mut sink).unwrap();
        assert!(matches!(outcome, StepOutcome::Pass));

        // An unknown rule refuses the run rather than guessing a verdict.
        let mut sink = EventSink::new("R1", "A1");
        let step = PlanStep {
            name: "x".into(),
            rule_ref: Some("station_profile.vibes".into()),
            ..measure_step()
        };
        let outcome = backend.validate(&step, &vars, &mut sink).unwrap();
        assert!(matches!(outcome, StepOutcome::Refused(_)));
    }

    /// The shipped template, compiled and run exactly as the station runs it
    /// — on the live backend, against a fixture scripted with the same values
    /// the sim scripts, so the comparison is about the journal, not the data.
    const TEMPLATE: &str = include_str!("../../../examples/recipes/mcu_info_selftest.yaml");

    #[test]
    fn the_shipped_template_journals_the_same_shape_on_both_backends() {
        // The audit's D1 contract: same journal shape, same verdicts. The
        // script mirrors the SIM's own values (MCUCB_SN → SIM-MCU-0001,
        // MCU_Version → SIM_MCU_20260923, self-check pass), so every payload
        // except `command_rx` — the transport's own bytes — must agree.
        let plan_recipes = bpic_flow::compile_yaml(TEMPLATE).unwrap();
        let recipe = &plan_recipes[0];
        let plan = crate::step::StepPlan::new(recipe);

        let mut sim_sink = EventSink::new("R1", "A1");
        let mut sim = crate::step::SimBackend {
            session: bpic_sim::SimCygSession::new(bpic_sim::Scenario::Ok),
            expected_sn: Some("SIM-FIX-0001"),
        };
        let sim_result = execute(&plan, &mut sim, &mut sim_sink, None).unwrap();

        let mut port = FakePort::answering(&[
            // SELF_TEST: byte-identical to the SIM's scripted reply.
            b"ok\r\nSELFTEST-PASS\r\n_done",
            // MCU_SN + MCUFW_Ver: one info frame per item, no cache — the
            // values the SIM scripts, so the measurements must agree.
            b"ok\r\nFixture_Vendor:CYG\r\nMCUCB_SN:SIM-MCU-0001\r\nMCU_Version:SIM_MCU_20260923\r\n_done",
            b"ok\r\nFixture_Vendor:CYG\r\nMCUCB_SN:SIM-MCU-0001\r\nMCU_Version:SIM_MCU_20260923\r\n_done",
        ]);
        let mut live_backend = LiveBackend::new(&mut port, Some("SIM-FIX-0001"));
        let mut live_sink = EventSink::new("R1", "A1");
        let live_result = execute(&plan, &mut live_backend, &mut live_sink, None).unwrap();

        assert!(sim_result.all_passed(), "{:?}", sim_result.first_failure());
        assert!(live_result.all_passed(), "{:?}", live_result.first_failure());

        let sim_tags: Vec<&str> = sim_sink.events().iter().map(|e| e.kind_tag()).collect();
        let live_tags: Vec<&str> = live_sink.events().iter().map(|e| e.kind_tag()).collect();
        assert_eq!(live_tags, sim_tags);
        // The shape, pinned: every measure step is asked, answered, measured
        // and closed — three steps, fifteen events.
        assert_eq!(
            live_tags,
            vec![
                "step_begin",
                "command_tx",
                "command_rx",
                "measurement",
                "step_end",
                "step_begin",
                "command_tx",
                "command_rx",
                "measurement",
                "step_end",
                "step_begin",
                "command_tx",
                "command_rx",
                "measurement",
                "step_end",
            ]
        );
        for (s, l) in sim_sink.events().iter().zip(live_sink.events().iter()) {
            if s.kind_tag() == "command_rx" {
                // Transport evidence: the same measurement travels different
                // wires (the SIM answers per-field commands; the live backend
                // reads one info frame). The journal shape is the contract;
                // the bytes belong to the bench.
                continue;
            }
            assert_eq!(s.payload, l.payload, "divergence at {}", s.kind_tag());
        }
        // The values the template's steps end on, on the live backend.
        let ends: Vec<_> = live_sink
            .events()
            .iter()
            .filter(|e| e.kind_tag() == "step_end")
            .collect();
        assert_eq!(ends[0].payload["value"], "1");
        assert_eq!(ends[1].payload["value"], "SIM-MCU-0001");
        assert_eq!(ends[2].payload["value"], "SIM_MCU_20260923");
        // Two info frames for two GetInfo items: the backend re-reads per
        // item instead of caching across items.
        assert_eq!(
            port.written.iter().filter(|w| w.starts_with(b"tt_info")).count(),
            2
        );
        assert_eq!(port.purges, 3);
    }
}
