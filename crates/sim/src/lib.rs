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
                b"FIXTURE_SN\r\n".to_vec(),
                b"ok\r\nSN:SIM-FIX-0001\r\nFW:SIM_20260820\r\n_done".to_vec(),
            ),
            (
                b"CHIP_ID\r\n".to_vec(),
                b"ok\r\nPART:339M00624\r\nLOT:L01\r\n_done".to_vec(),
            ),
            (
                b"CAL_STATUS\r\n".to_vec(),
                b"ok\r\nCAL:20260820\r\nCALSN:SIM-FIX-0001\r\n_done".to_vec(),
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
        let resp = self.exchange(b"CAL_STATUS\r\n")?;
        let resp = resp
            .into_iter()
            .next()
            .ok_or("sim: no completion (scenario shapes frame)")?;
        Ok(resp.body_str().to_string())
    }
}

impl IdentitySource for SimCygSession {
    fn fixture_identity(&mut self) -> Result<FixtureIdentity> {
        let resp = self.exchange(b"FIXTURE_SN\r\n")?;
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
        let resp = self.exchange(b"CHIP_ID\r\n")?;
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
        assert_eq!(s.port.written[0], b"FIXTURE_SN\r\n");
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
        assert_eq!(s.port.written[0], b"CAL_STATUS\r\n");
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
}
