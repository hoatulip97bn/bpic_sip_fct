//! Trantest fixture protocol: pure frame codec (plan §1).
//! Evidence: TT scripts use LF-terminated requests and `fixture_done`
//! completion with prefix/value extraction. Baud per station — not a
//! one-to-one translation table from CYG vocabulary (spec §4.2).

use bpic_domain::Result;

pub const DEFAULT_REQUEST_END: &[u8] = b"\n";
pub const DEFAULT_COMPLETION: &[u8] = b"fixture_done";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub raw: Vec<u8>,
}

impl Response {
    /// Extract `prefix...` value up to end-of-line or the completion marker
    /// (mirrors TT prefix/value extraction; never substitutes a default).
    pub fn extract(&self, prefix: &str) -> Option<String> {
        let text = String::from_utf8_lossy(&self.raw);
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if let Some(v) = line.strip_prefix(prefix) {
                return Some(v.trim().to_string());
            }
        }
        None
    }
}

#[derive(Debug, Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
#[error("frame too large: no completion marker within {0} bytes")]
pub struct FrameOverflow(pub usize);

impl FrameReader {
    pub const MAX_FRAME: usize = 256 * 1024;

    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Response>> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() > Self::MAX_FRAME {
            // Report the runaway length before dropping the buffer (see cyg).
            let seen = self.buf.len();
            self.buf.clear();
            return Err(Box::new(FrameOverflow(seen)));
        }
        let mut out = Vec::new();
        while let Some(p) = self
            .buf
            .windows(DEFAULT_COMPLETION.len())
            .position(|w| w == DEFAULT_COMPLETION)
        {
            let end = p + DEFAULT_COMPLETION.len();
            let raw = self.buf.drain(..end).collect();
            out.push(Response { raw });
        }
        Ok(out)
    }

    pub fn encode_request(cmd: &str) -> Vec<u8> {
        let mut v = cmd.as_bytes().to_vec();
        v.extend_from_slice(DEFAULT_REQUEST_END);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lf_request_encoding() {
        assert_eq!(
            FrameReader::encode_request("tt_read_sts_global_rdy"),
            b"tt_read_sts_global_rdy\n"
        );
    }

    #[test]
    fn frame_and_prefix_extraction() {
        let mut r = FrameReader::new();
        let resp = r.feed(b"bit0 = 1\nfixture_done").unwrap();
        assert_eq!(resp.len(), 1);
        assert_eq!(resp[0].extract("bit0 ="), Some("1".into()));
        assert_eq!(resp[0].extract("missing"), None);
    }

    #[test]
    fn split_frame() {
        let mut r = FrameReader::new();
        assert!(r.feed(b"bit0 ").unwrap().is_empty());
        let resp = r.feed(b"= 0\nfixture_done").unwrap();
        assert_eq!(resp[0].extract("bit0 ="), Some("0".into()));
    }

    #[test]
    fn overflow_reports_the_runaway_length() {
        let mut r = FrameReader::default();
        let big = vec![b'x'; FrameReader::MAX_FRAME + 1];
        let e = r.feed(&big).unwrap_err();
        let downcast = e.downcast_ref::<FrameOverflow>().expect("FrameOverflow");
        assert_eq!(downcast.0, FrameReader::MAX_FRAME + 1);
        assert!(r.feed(b"bit0 = 1\nfixture_done").unwrap().len() == 1);
    }

    #[test]
    fn two_frames_one_chunk() {
        let mut r = FrameReader::new();
        let resp = r.feed(b"a\nfixture_doneb\nfixture_done").unwrap();
        assert_eq!(resp.len(), 2);
    }
}
