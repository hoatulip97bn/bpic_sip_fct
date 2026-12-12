//! Deterministic scripted fixture simulator (plan §2 `sim`).
//! CI must have no live I/O; sim scenarios include fault injection
//! (partial-frame, missing-suffix, duplicate, wrong-site) for offline tests.

use bpic_domain::identity::{ChipIdentity, FixtureIdentity};
use bpic_domain::Result;
use bpic_hal::{IdentitySource, UartPort};

/// Fieldless, so it is cheap to pass by value and safe to copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Clean PASS identity exchange.
    Ok,
    /// Device replies but never sends the completion marker.
    MissingSuffix,
    /// Fixture reports a serial that will not match station_profile.
    WrongFixture,
    /// Reply split mid-frame across reads.
    PartialFrame,
    /// The fixture answers, but reports that no calibration factors are present.
    /// A station must refuse to run production work on an uncalibrated fixture:
    /// the refusal is the safe default, inventing factors is not.
    Uncalibrated,
}

/// In-memory UART script: request bytes → canned response bytes.
///
/// Requests are LF-terminated — the vendor wire contract (`SendDetectString
/// = "\n"`, MCU.lua:20,402; audit finding F1). Responses keep the CRLF echo
/// (`cmd\r\n<body>\r\n<marker>`, MCU.lua:435–436): the terminator asymmetry
/// is the fixture's own, and the sim mirrors it.
#[derive(Debug)]
pub struct SimPort {
    script: Vec<(Vec<u8>, Vec<u8>)>,
    scenario: Scenario,
    pub written: Vec<Vec<u8>>,
    pending_second_half: Option<Vec<u8>>,
}

impl SimPort {
    pub fn new(scenario: Scenario) -> Self {
        let script = vec![
            (
                b"FIXTURE_SN\n".to_vec(),
                b"ok\r\nSN:SIM-FIX-0001\r\nFW:SIM_20260820\r\n_done".to_vec(),
            ),
            (
                b"CHIP_ID\n".to_vec(),
                b"ok\r\nPART:339M00624\r\nLOT:L01\r\n_done".to_vec(),
            ),
            (
                b"CAL_STATUS\n".to_vec(),
                b"ok\r\nCAL:20260820\r\nCALSN:SIM-FIX-0001\r\n_done".to_vec(),
            ),
            // The CYG measure vocabulary (plan execution audit): the wire
            // commands the vendor's Lua drivers send for the Fixture_info
            // family. Scripted here so a measure item runs offline exactly
            // where the vendor's `_MCU.*` drivers would run on the bench.
            (
                b"tt_selfcheck_pwr-vol_1\n".to_vec(),
                b"ok\r\nSELFTEST-PASS\r\n_done".to_vec(),
            ),
            (
                b"MCUCB_SN\n".to_vec(),
                b"ok\r\nSN:SIM-MCU-0001\r\n_done".to_vec(),
            ),
            (
                b"MCU_Version\n".to_vec(),
                b"ok\r\nVER:SIM_MCU_20260923\r\n_done".to_vec(),
            ),
        ];
        Self {
            script,
            scenario,
            written: Vec::new(),
            pending_second_half: None,
        }
    }

    fn response_for(&self, req: &[u8]) -> Vec<u8> {
        for (k, v) in &self.script {
            if k.as_slice() == req {
                if self.scenario == Scenario::Uncalibrated && req.starts_with(b"CAL") {
                    // Answers perfectly well; there are simply no factors. The
                    // fixture is not broken, it is uncalibrated.
                    return b"ok\r\nCAL:\r\n_done".to_vec();
                }
                return match self.scenario {
                    Scenario::Ok | Scenario::WrongFixture => v.clone(),
                    Scenario::MissingSuffix => {
                        let mut t = v.clone();
                        if t.ends_with(b"_done") {
                            let n = t.len() - 5;
                            t.truncate(n);
                        }
                        t
                    }
                    Scenario::PartialFrame => v.clone(),
                    // Handled above: an uncalibrated fixture answers, but the
                    // answer carries no factor set.
                    Scenario::Uncalibrated => v.clone(),
                };
            }
        }
        b"error\r\n_done".to_vec()
    }
}

impl UartPort for SimPort {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        self.written.push(bytes.to_vec());
        Ok(())
    }

    fn read_bytes(&mut self, _max: usize) -> Result<Vec<u8>> {
        // Sim drives responses through the session helper below; direct
        // reads return nothing (single-owner exchange uses exchange()).
        Ok(Vec::new())
    }

    fn purge_input(&mut self) -> Result<()> {
        // Scripted responses are deterministic and travel through exchange(),
        // never the port's read side: there is no stale input to drop.
        Ok(())
    }
}

impl SimPort {
    /// Request/response exchange with scenario shaping; returns raw response.
    /// For PartialFrame, returns only the first half; call `read_rest()`.
    pub fn exchange(&mut self, req: &[u8]) -> Vec<u8> {
        self.write_bytes(req).unwrap();
        let resp = self.response_for(req);
        match self.scenario {
            Scenario::PartialFrame => {
                let half = resp.len() / 2;
                self.pending_second_half = Some(resp[half..].to_vec());
                resp[..half].to_vec()
            }
            _ => resp,
        }
    }

    /// Second half of a PartialFrame response, if any.
    pub fn read_rest(&mut self) -> Vec<u8> {
        self.pending_second_half.take().unwrap_or_default()
    }
}

/// Identity session over a SimPort using the CYG codec.
pub struct SimCygSession {
    pub port: SimPort,
    reader: bpic_cyg::FrameReader,
}

impl SimCygSession {
    pub fn new(scenario: Scenario) -> Self {
        Self {
            port: SimPort::new(scenario),
            reader: bpic_cyg::FrameReader::new(Default::default()),
        }
    }

    pub fn exchange(&mut self, req: &[u8]) -> Result<Vec<bpic_cyg::Response>> {
        let raw = self.port.exchange(req);
        let mut out = self.reader.feed(&raw)?;
        if matches!(self.port.scenario, Scenario::PartialFrame) {
            // Feed the remainder to complete the frame.
            let rest = self.port.read_rest();
            out.extend(self.reader.feed(&rest)?);
        }
        Ok(out)
    }

    /// Read the fixture's calibration evidence, as raw text.
    ///
    /// Returns `Err` when the reply cannot be parsed into a dated factor set.
    /// An uncalibrated fixture is *not* an error at the transport level — the
    /// transport answered fine — so the "is it calibrated" judgement belongs to
    /// the caller (the station gate), not to this method.
    pub fn calibration_status(&mut self) -> Result<String> {
        let resp = self.exchange(b"CAL_STATUS\n")?;
        let resp = resp
            .into_iter()
            .next()
            .ok_or("sim: no completion (scenario shapes frame)")?;
        Ok(resp.body_str().to_string())
    }

    /// MCU self-check, with the vendor's own judgement: `instrument/MCU.lua`
    /// `_MCU.selfcheck` sends `tt_selfcheck_pwr-vol_1` and returns 0 when the
    /// reply is empty or contains "error", 1 otherwise. The station never
    /// invents a self-check result — it reports what the device answered.
    pub fn self_check(&mut self) -> Result<ScriptedValue> {
        let resp = self.exchange(b"tt_selfcheck_pwr-vol_1\n")?;
        let body = resp
            .into_iter()
            .next()
            .ok_or("sim: no completion (scenario shapes frame)")?;
        let text = body.body_str().to_string();
        let verdict = if text.trim().is_empty() || text.to_ascii_lowercase().contains("error") {
            "0"
        } else {
            "1"
        };
        Ok(ScriptedValue {
            value: verdict.to_string(),
            raw: text,
        })
    }

    /// One MCU info field, as the vendor's `_MCU.GetInfo` reads it. The SIM
    /// scripts the fields the BPIC plans ask for; anything else is refused
    /// rather than answered with a guess.
    pub fn mcu_info(&mut self, field: &str) -> Result<ScriptedValue> {
        let req: &[u8] = match field {
            "MCUCB_SN" => b"MCUCB_SN\n",
            "MCU_Version" => b"MCU_Version\n",
            other => {
                return Err(format!("sim: MCU info field '{other}' is not scripted").into())
            }
        };
        let resp = self.exchange(req)?;
        let body = resp
            .into_iter()
            .next()
            .ok_or("sim: no completion (scenario shapes frame)")?;
        let text = body.body_str().to_string();
        // The reply carries `KEY:value` lines; the value is what the plan judges.
        let value = text
            .lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(_, v)| v.trim().to_string())
            .find(|v| !v.is_empty())
            .ok_or_else(|| format!("sim: MCU info reply for '{field}' carries no value"))?;
        Ok(ScriptedValue { value, raw: text })
    }
}

/// What a scripted measure call returned: the value the station acts on, and
/// the raw reply body the journal shows the operator.
#[derive(Debug, Clone)]
pub struct ScriptedValue {
    pub value: String,
    pub raw: String,
}

impl IdentitySource for SimCygSession {
    fn fixture_identity(&mut self) -> Result<FixtureIdentity> {
        let resp = self.exchange(b"FIXTURE_SN\n")?;
        let resp = resp
            .into_iter()
            .next()
            .ok_or("sim: no completion (scenario shapes frame)")?;
        let raw_text = String::from_utf8_lossy(&resp.raw).into_owned();
        if matches!(self.port.scenario, Scenario::WrongFixture) {
            return Ok(FixtureIdentity {
                vendor: "sim".into(),
                model: "SIP".into(),
                serial: "SIM-WRONG-9999".into(),
                firmware: None,
                raw_response: raw_text,
            });
        }
        bpic_cyg::parse_fixture_identity(&resp, "sim", "SIP")
    }

    fn chip_identity(&mut self) -> Result<ChipIdentity> {
        let resp = self.exchange(b"CHIP_ID\n")?;
        let resp = resp.into_iter().next().ok_or("sim: no completion")?;
        let text = resp.body_str();
        let mut part = None;
        let mut lot = None;
        for line in text.lines() {
            if let Some((k, v)) = line.split_once(':') {
                match k.trim().to_ascii_lowercase().as_str() {
                    "part" => part = Some(v.trim().to_string()),
                    "lot" => lot = Some(v.trim().to_string()),
                    _ => {}
                }
            }
        }
        Ok(ChipIdentity {
            part: part.ok_or("sim: no PART in response")?,
            lot,
            wafer: None,
            unit_id: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_ok_identity() {
        let mut s = SimCygSession::new(Scenario::Ok);
        let id = s.fixture_identity().unwrap();
        assert_eq!(id.serial, "SIM-FIX-0001");
        assert_eq!(id.firmware.as_deref(), Some("SIM_20260820"));
        assert_eq!(s.port.written[0], b"FIXTURE_SN\n");
    }

    #[test]
    fn an_uncalibrated_fixture_answers_without_factors() {
        let mut s = SimCygSession::new(Scenario::Uncalibrated);
        let text = s.calibration_status().unwrap();
        assert!(text.contains("CAL:"), "{text}");
        assert!(!text.contains("CAL:2"), "{text}");
    }

    #[test]
    fn sim_reports_calibration_evidence_when_present() {
        let mut s = SimCygSession::new(Scenario::Ok);
        let text = s.calibration_status().unwrap();
        assert!(text.contains("CAL:20260820"), "{text}");
        assert_eq!(s.port.written[0], b"CAL_STATUS\n");
    }

    #[test]
    fn sim_missing_suffix_no_frame() {
        let mut s = SimCygSession::new(Scenario::MissingSuffix);
        assert!(s.fixture_identity().is_err());
    }

    #[test]
    fn sim_wrong_fixture_detected_by_serial() {
        let mut s = SimCygSession::new(Scenario::WrongFixture);
        let id = s.fixture_identity().unwrap();
        assert_eq!(id.serial, "SIM-WRONG-9999");
    }

    #[test]
    fn sim_partial_frame_completes_via_two_reads() {
        let mut s = SimCygSession::new(Scenario::PartialFrame);
        let id = s.fixture_identity().unwrap();
        assert_eq!(id.serial, "SIM-FIX-0001");
    }

    #[test]
    fn sim_chip_identity() {
        let mut s = SimCygSession::new(Scenario::Ok);
        let c = s.chip_identity().unwrap();
        assert_eq!(c.part, "339M00624");
    }

    #[test]
    fn the_scripted_self_check_carries_the_vendors_verdict() {
        let mut s = SimCygSession::new(Scenario::Ok);
        let r = s.self_check().unwrap();
        assert_eq!(r.value, "1");
        assert!(!r.raw.is_empty());
        assert_eq!(s.port.written[0], b"tt_selfcheck_pwr-vol_1\n");
    }

    #[test]
    fn mcu_info_fields_are_scripted_and_unknown_ones_are_refused() {
        let mut s = SimCygSession::new(Scenario::Ok);
        assert_eq!(s.mcu_info("MCUCB_SN").unwrap().value, "SIM-MCU-0001");
        assert_eq!(
            s.mcu_info("MCU_Version").unwrap().value,
            "SIM_MCU_20260923"
        );
        // An unscripted field is refused, never answered with a guess.
        assert!(s.mcu_info("NOPE").is_err());
    }

    #[test]
    fn a_shaped_scenario_leaves_the_self_check_unanswered() {
        // MissingSuffix: the frame never completes, so there is no verdict —
        // the station must not report a self-check result it never received.
        let mut s = SimCygSession::new(Scenario::MissingSuffix);
        assert!(s.self_check().is_err());
    }
}
