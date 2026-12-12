//! CYG fixture protocol: pure frame codec + identity parsing (plan §1).
//! Wire evidence (decompiled `LuaDriver/Driver/instrument/MCU.lua`,
//! cross-checked against `MCU_p1_delete.lua` — same contract): requests are
//! **LF-terminated** — `_MCU.SendReceive` sends `cmd .. SendDetectString`
//! with `SendDetectString = "\n"` (MCU.lua:20,402); the CRLF variant
//! `SendReceiveEx` (MCU.lua:411–418, `tt_cmd_EndString = "\r\n"`) has zero
//! callers in the vendor bundle. Responses echo `cmd\r\n`, carry the body,
//! and end `_done\r\n` (`DetectString`, MCU.lua:23); `checkResponse` /
//! `parseResponse` (MCU.lua:428–436) judge on `fixture_done` /
//! `calibration_done`, so the completion set is configurable per profile,
//! not hardcoded. The `tt` crate ships the same LF default and the station's
//! MCU poll (`mcu/poll.rs::probe_link`) has always sent LF. Full audit:
//! `docs/BPIC_CYG_Wire_Audit_and_Transports.md` (finding F1).

use bpic_domain::identity::FixtureIdentity;
use bpic_domain::Result;

/// Request terminator: LF, per every vendor production call site
/// (`SendDetectString = "\n"`). The earlier CRLF default contradicted the
/// evidence — see the audit (F1); hardware re-verification is on its
/// checklist (§5).
pub const DEFAULT_REQUEST_END: &[u8] = b"\n";

#[derive(Debug, Clone)]
pub struct CompletionProfile {
    /// Completion markers, most specific first (e.g. calibration_done before
    /// _done ordering only matters if markers overlap; matching is suffix-based).
    pub completions: Vec<Vec<u8>>,
}

impl Default for CompletionProfile {
    fn default() -> Self {
        Self {
            // `_done` covers both `_done` and `fixture_done`/`calibration_done`
            // as suffixes only if we match full markers; keep explicit set.
            completions: vec![
                b"_done".to_vec(),
                b"fixture_done".to_vec(),
                b"calibration_done".to_vec(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Raw bytes of the complete response including completion marker.
    pub raw: Vec<u8>,
    /// Marker that completed the frame.
    pub completion: Vec<u8>,
}

impl Response {
    /// Body between the first CRLF and the completion marker (evidence-based
    /// extraction, mirrors `string.match(result, cmd .. "\r\n(.+)\r\n_done")`).
    pub fn body(&self) -> &[u8] {
        if let Some(p) = self.raw.windows(2).position(|w| w == b"\r\n") {
            let start = p + 2;
            // strip trailing completion marker (and the CRLF preceding it if present)
            let mut end = self.raw.len().saturating_sub(self.completion.len());
            if end >= 2 && &self.raw[end - 2..end] == b"\r\n" {
                end -= 2;
            }
            if end >= start {
                return &self.raw[start..end];
            }
        }
        &[]
    }

    pub fn body_str(&self) -> String {
        String::from_utf8_lossy(self.body()).into_owned()
    }
}

/// Incremental frame reader: feed bytes, get complete responses. Untagged
/// stream ⇒ callers keep exactly one request in flight (plan §1).
#[derive(Debug)]
pub struct FrameReader {
    buf: Vec<u8>,
    profile: CompletionProfile,
}

#[derive(Debug, thiserror::Error)]
#[error("frame too large: {0} bytes without completion marker")]
pub struct FrameOverflow(pub usize);

impl FrameReader {
    pub const MAX_FRAME: usize = 64 * 1024;

    pub fn new(profile: CompletionProfile) -> Self {
        Self {
            buf: Vec::new(),
            profile,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Response>> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() > Self::MAX_FRAME {
            // Lost framing: never guess. Caller must reset the channel. The
            // offending length is reported *before* the buffer is dropped, so
            // the error says how far the stream ran away.
            let seen = self.buf.len();
            self.buf.clear();
            return Err(Box::new(FrameOverflow(seen)));
        }
        let mut out = Vec::new();
        while let Some((end, completion)) = self.find_completion() {
            let raw: Vec<u8> = self.buf.drain(..end).collect();
            out.push(Response { raw, completion });
        }
        Ok(out)
    }

    fn find_completion(&self) -> Option<(usize, Vec<u8>)> {
        // Frame ends at the earliest marker END position; on equal ends,
        // prefer the longest marker (`fixture_done` over its `_done` suffix).
        let mut best: Option<(usize, usize, Vec<u8>)> = None; // (end, -len, marker)
        for marker in &self.profile.completions {
            if let Some(p) = self
                .buf
                .windows(marker.len())
                .position(|w| w == marker.as_slice())
            {
                let end = p + marker.len();
                let better = match &best {
                    None => true,
                    Some((b_end, b_len, _)) => {
                        end < *b_end || (end == *b_end && marker.len() > *b_len)
                    }
                };
                if better {
                    best = Some((end, marker.len(), marker.clone()));
                }
            }
        }
        best.map(|(end, _, marker)| (end, marker))
    }

    /// Bytes of a request for `cmd` with the wire terminator (LF, per the
    /// vendor contract — see the module docs).
    pub fn encode_request(cmd: &str) -> Vec<u8> {
        let mut v = cmd.as_bytes().to_vec();
        v.extend_from_slice(DEFAULT_REQUEST_END);
        v
    }
}

/// Parse a FIXTURE_SN/CHIP_ID style response into typed identity.
/// Format assumption for R1 (label: value lines); the parity register must
/// confirm against real traces before C1 — parsing never invents values.
pub fn parse_fixture_identity(
    raw: &Response,
    vendor: &str,
    model: &str,
) -> Result<FixtureIdentity> {
    let text = raw.body_str();
    let mut serial = None;
    let mut firmware = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "sn" | "serial" | "fixture_sn" => serial = Some(v.trim().to_string()),
            "fw" | "firmware" | "fw_version" => firmware = Some(v.trim().to_string()),
            _ => {}
        }
    }
    let serial = serial.ok_or("fixture identity: missing serial in response")?;
    Ok(FixtureIdentity {
        vendor: vendor.into(),
        model: model.into(),
        serial,
        firmware,
        // Evidence rule: keep the complete raw response; body extraction is
        // for parsing only (plan §3).
        raw_response: String::from_utf8_lossy(&raw.raw).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_frame_with_done_marker() {
        let mut r = FrameReader::new(Default::default());
        let resp = r
            .feed(b"ok\r\nSN:CYG-0001\r\nFW:20260820_01\r\n_done")
            .unwrap();
        assert_eq!(resp.len(), 1);
        let body = resp[0].body_str();
        assert!(body.contains("SN:CYG-0001"));
        assert!(!body.contains("_done"));
    }

    #[test]
    fn split_frame_across_reads() {
        let mut r = FrameReader::new(Default::default());
        assert!(r.feed(b"ok\r\nSN:CY").unwrap().is_empty());
        assert!(r.feed(b"-0001\r\n_do").unwrap().is_empty());
        let resp = r.feed(b"ne").unwrap();
        assert_eq!(resp.len(), 1);
        assert!(resp[0].body_str().contains("SN:CY-0001"));
    }

    #[test]
    fn multiple_frames_in_one_chunk() {
        let mut r = FrameReader::new(Default::default());
        let resp = r.feed(b"a\r\n_doneb\r\nfixture_done").unwrap();
        assert_eq!(resp.len(), 2);
        assert_eq!(resp[1].completion, b"fixture_done");
    }

    #[test]
    fn fixture_done_marker_supported() {
        let mut r = FrameReader::new(Default::default());
        let resp = r.feed(b"ok\r\nSN:X\r\nfixture_done").unwrap();
        assert_eq!(resp.len(), 1);
        assert_eq!(resp[0].completion, b"fixture_done");
    }

    #[test]
    fn request_encoding_preserves_bytes() {
        // LF terminator: every vendor production call sends `cmd .. "\n"`
        // (`SendDetectString`, MCU.lua:20,402); the CRLF variant is dead code.
        assert_eq!(FrameReader::encode_request("CHIP_ID"), b"CHIP_ID\n");
    }

    #[test]
    fn identity_parse_requires_serial() {
        let mut r = FrameReader::new(Default::default());
        let bad = r.feed(b"ok\r\nFW:1.0\r\n_done").unwrap();
        assert!(parse_fixture_identity(&bad[0], "cyg", "SIP").is_err());
        let good = r.feed(b"ok\r\nSN:F-9\r\n_done").unwrap();
        let id = parse_fixture_identity(&good[0], "cyg", "SIP").unwrap();
        assert_eq!(id.serial, "F-9");
    }

    #[test]
    fn overflow_reports_the_runaway_length() {
        let mut r = FrameReader::new(Default::default());
        let big = vec![b'x'; FrameReader::MAX_FRAME + 1];
        match r.feed(&big) {
            Err(e) => {
                // Regression: the length used to be read after the buffer was
                // cleared, so every overflow reported "0 bytes".
                let downcast = e.downcast_ref::<FrameOverflow>().expect("FrameOverflow");
                assert_eq!(downcast.0, FrameReader::MAX_FRAME + 1);
            }
            Ok(_) => panic!("overflow must be an error"),
        }
    }

    #[test]
    fn overflow_clears_buffer() {
        let mut r = FrameReader::new(Default::default());
        let big = vec![b'x'; FrameReader::MAX_FRAME + 1];
        assert!(r.feed(&big).is_err());
        // channel reset required; next feed starts clean
        let resp = r.feed(b"ok\r\n_done").unwrap();
        assert_eq!(resp.len(), 1);
    }
}
