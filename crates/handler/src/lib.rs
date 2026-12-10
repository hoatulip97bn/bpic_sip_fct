//! Editable handler protocol (plan §1, Rev 5 G4): one profile per actual
//! handler model/protocol revision, bound to the station manifest.
//!
//! Boundary: this crate is a PURE CODEC. It never opens ports, files or
//! sockets. Rust `station_io` alone authorizes, transmits, correlates and
//! permits sort. Semantic intent names (ready/start/result/sort_ack) are
//! illustrative until TDE/Automation supply verified wire contracts (X3).

pub mod checksum;
pub mod profile;

use serde::{Deserialize, Serialize};

use checksum::ChecksumAlgo;
use profile::HandlerProfile;

/// Permitted station intents the codec may encode. New physical actions
/// require engineering review (plan §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Ready,
    Start,
    /// Report the DUT result to the handler.
    SendResult,
    SortAck,
}

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("unknown intent token '{0}' for this profile")]
    UnknownIntent(String),
    #[error("frame missing field '{0}'")]
    MissingField(String),
    #[error("checksum mismatch: computed {computed}, frame carries {found}")]
    ChecksumMismatch { computed: String, found: String },
    #[error("malformed frame: {0}")]
    Malformed(String),
    #[error("unexpected NACK from handler: {0}")]
    Nacked(String),
    #[error("refused to transmit: {0}")]
    UnverifiedContract(String),
}

/// Decoded handler reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandlerEvent {
    pub intent: Intent,
    /// Raw field values keyed by profile field name.
    pub fields: Vec<(String, String)>,
    /// True when the reply is an ACK; false for NACK patterns.
    pub ack: bool,
    /// Payload bytes the checksum covers (for journal evidence).
    pub covered: String,
}

impl HandlerEvent {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Encode a permitted station intent into the profile's message.
///
/// Offline use only (lint, replay, golden frames): it does **not** require a
/// verified wire contract. Live transmission goes through [`encode_live`].
pub fn encode(
    profile: &HandlerProfile,
    intent: Intent,
    fields: &[(&str, &str)],
) -> Result<Vec<u8>, CodecError> {
    let token = profile
        .intent_token(intent)
        .ok_or_else(|| CodecError::UnknownIntent(format!("{intent:?}")))?
        .to_string();
    let mut parts = vec![token];
    for name in &profile.field_order.order {
        let (_, v) = fields
            .iter()
            .find(|(k, _)| k == name)
            .ok_or_else(|| CodecError::MissingField(name.clone()))?;
        parts.push((*v).to_string());
    }
    let body = parts.join(&profile.delimiter);
    // Checksum covers the body (no end marker) and travels as the final
    // delimiter-separated token (skipped entirely under `none`).
    let cs = profile.checksum.algo.apply(body.as_bytes());
    let mut frame = body.into_bytes();
    if profile.checksum.algo != ChecksumAlgo::None {
        frame.extend_from_slice(profile.delimiter.as_bytes());
        frame.extend_from_slice(cs.as_bytes());
    }
    frame.extend_from_slice(profile.request_end.as_bytes());
    // covered is intentionally not returned: station_io journals the raw
    // frame plus this encoder's deterministic output for replay evidence.
    Ok(frame)
}

/// Encode a frame for **transmission** to a real handler (X3 gate).
///
/// Refuses any profile whose wire contract is still `illustrative`, so a
/// placeholder token can never reach a live handler by accident. The only
/// caller is the `station_io` transport.
pub fn encode_live(
    profile: &HandlerProfile,
    intent: Intent,
    fields: &[(&str, &str)],
) -> Result<Vec<u8>, CodecError> {
    profile
        .require_verified()
        .map_err(|e| CodecError::UnverifiedContract(e.to_string()))?;
    encode(profile, intent, fields)
}

/// Decode a reply frame into a typed handler event. Missing, duplicate,
/// stale, wrong-site or out-of-order acknowledgements are correlated by the
/// station (station_io), never here; this codec reports what the bytes say.
///
/// Ack/Nack classification is **structural**: only the *first* delimiter-
/// separated token can be a status token. A field value that merely contains
/// the NACK token (`RES,3,NACKED_TEST`) is data, never a NACK, and nothing is
/// rewritten on the way through.
///
/// # Errors
///
/// [`CodecError::Malformed`] for a non-UTF8 frame, an empty body, or a frame
/// whose profile demands a checksum but carries no checksum token;
/// [`CodecError::ChecksumMismatch`] when the trailing token does not match the
/// body; [`CodecError::UnknownIntent`] / [`CodecError::MissingField`] when the
/// profile cannot name the frame; [`CodecError::Nacked`] for a bare NACK.
pub fn decode(profile: &HandlerProfile, frame: &[u8]) -> Result<HandlerEvent, CodecError> {
    // Strip the request/response end marker if present.
    let end = profile.request_end.as_bytes();
    let stripped = frame.strip_suffix(end).unwrap_or(frame);
    let text = std::str::from_utf8(stripped)
        .map_err(|_| CodecError::Malformed("non-UTF8 frame".into()))?;
    let sep = profile.delimiter.as_str();

    // A status token is the whole first token — never a substring match, which
    // would silently rewrite a legitimate field value (bin, verdict text).
    let (first, rest) = text.split_once(sep).unwrap_or((text, ""));
    let mut ack = true;
    let mut payload = text;
    if profile.nack_token.as_deref() == Some(first) {
        ack = false;
        payload = rest;
    } else if profile.ack_token.as_deref() == Some(first) {
        // An explicit ACK prefix acknowledges; it is not an intent token.
        payload = rest;
    }
    if payload.is_empty() {
        return if ack {
            Err(CodecError::Malformed("empty frame".into()))
        } else {
            Err(CodecError::Nacked(String::new()))
        };
    }

    // Split off checksum (last field after delimiter) only when the profile
    // actually carries one; with `none` the last token is a real field.
    // A profile that demands a checksum is *refused* when the token is missing
    // or empty: a truncated frame must never decode as a good one.
    let (body, found) = if profile.checksum.algo != ChecksumAlgo::None {
        let (b, c) = payload.rsplit_once(sep).ok_or_else(|| {
            CodecError::Malformed(format!("no checksum token after delimiter {sep:?}"))
        })?;
        (b.to_string(), c.to_string())
    } else {
        (payload.to_string(), String::new())
    };
    let computed = profile.checksum.algo.apply(body.as_bytes()).to_string();
    if profile.checksum.algo != ChecksumAlgo::None && found != computed {
        return Err(CodecError::ChecksumMismatch { computed, found });
    }
    // Parse fields in profile order.
    let tokens: Vec<&str> = body.split(sep).collect();
    if tokens.is_empty() {
        return Err(CodecError::Malformed("empty body".into()));
    }
    let intent = profile
        .intent_from_token(tokens[0])
        .ok_or_else(|| CodecError::UnknownIntent(tokens[0].to_string()))?;
    let mut fields = Vec::new();
    for (i, name) in profile.field_order.order.iter().enumerate() {
        let v = tokens
            .get(i + 1)
            .ok_or_else(|| CodecError::MissingField(name.clone()))?;
        fields.push((name.clone(), v.to_string()));
    }
    Ok(HandlerEvent {
        intent,
        fields,
        ack,
        covered: body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> HandlerProfile {
        HandlerProfile::from_toml_str(
            r#"
name = "test-handler"
model = "HD-NX1-001"
request_end = "\r\n"
ack_token = "ACK"
nack_token = "NACK"
delimiter = ","
site_base = 0
checksum = "crc8_ccitt"

[intents]
ready = "RDY"
start = "STA"
result = "RES"
sort_ack = "SAK"

[field_order]
order = ["site", "bin", "verdict"]
"#,
        )
        .unwrap()
    }

    #[test]
    fn live_encode_refuses_illustrative_profile() {
        // X3 gate: placeholder tokens may be linted and replayed offline, but
        // they must not be encodable for a live handler.
        let p = profile();
        let fields = [("site", "3"), ("bin", "7"), ("verdict", "pass")];
        let err = encode_live(&p, Intent::SendResult, &fields).unwrap_err();
        assert!(matches!(err, CodecError::UnverifiedContract(_)), "{err}");
        let mut signed = p;
        signed.contract_status = profile::ContractStatus::Verified;
        assert!(encode_live(&signed, Intent::SendResult, &fields).is_ok());
    }

    #[test]
    fn roundtrip_result_frame() {
        let p = profile();
        let frame = encode(
            &p,
            Intent::SendResult,
            &[("site", "3"), ("bin", "7"), ("verdict", "pass")],
        )
        .unwrap();
        assert!(frame.ends_with(b"\r\n"));
        let ev = decode(&p, &frame).unwrap();
        assert_eq!(ev.intent, Intent::SendResult);
        assert_eq!(ev.field("site"), Some("3"));
        assert_eq!(ev.field("verdict"), Some("pass"));
        assert!(ev.ack);
    }

    #[test]
    fn checksum_mismatch_rejected() {
        let p = profile();
        let mut frame = encode(
            &p,
            Intent::SendResult,
            &[("site", "3"), ("bin", "7"), ("verdict", "pass")],
        )
        .unwrap();
        // Corrupt the body (first byte) but leave the checksum.
        frame[0] = b'X';
        assert!(matches!(
            decode(&p, &frame),
            Err(CodecError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn nack_reported_not_thrown_as_ack() {
        let p = profile();
        let ev = decode(&p, b"NACK").unwrap_err();
        assert!(matches!(ev, CodecError::Nacked(_)));
    }

    /// M2: the NACK token must be matched structurally. A field value that
    /// happens to contain it is data — rewriting it would corrupt a bin.
    #[test]
    fn field_values_containing_the_nack_token_are_data() {
        let mut p = profile();
        p.checksum.algo = ChecksumAlgo::None;
        let ev = decode(&p, b"RES,3,NACKED_TEST,pass\r\n").unwrap();
        assert!(ev.ack, "a value mentioning NACK is not a NACK: {ev:?}");
        assert_eq!(ev.intent, Intent::SendResult);
        assert_eq!(ev.field("bin"), Some("NACKED_TEST"), "bin was rewritten");
        assert_eq!(ev.field("verdict"), Some("pass"));
    }

    /// M4: an explicit ACK prefix is recognised instead of being reported as an
    /// unknown intent, so a handler that answers "ACK,RES,..." decodes.
    #[test]
    fn ack_prefixed_reply_is_recognised_as_an_ack() {
        let mut p = profile();
        p.checksum.algo = ChecksumAlgo::None;
        let ev = decode(&p, b"ACK,RES,3,7,pass\r\n").unwrap();
        assert!(ev.ack);
        assert_eq!(ev.intent, Intent::SendResult);
        assert_eq!(ev.field("site"), Some("3"));
        assert_eq!(ev.field("verdict"), Some("pass"));
    }

    /// M3: a frame whose checksum token was truncated away is refused, not
    /// accepted as unverified.
    #[test]
    fn truncated_checksum_token_is_refused_not_accepted() {
        let p = profile(); // crc8_ccitt
                           // Same body, delimiter present, checksum token empty.
        let err = decode(&p, b"RES,3,7,pass,\r\n").unwrap_err();
        assert!(
            matches!(err, CodecError::ChecksumMismatch { .. }),
            "empty checksum must not pass: {err}"
        );
        // And a frame with no delimiter at all carries no checksum either.
        let err = decode(&p, b"RDY\r\n").unwrap_err();
        assert!(matches!(err, CodecError::Malformed(_)), "{err}");
    }

    #[test]
    fn missing_field_rejected_at_encode() {
        let p = profile();
        let e = encode(&p, Intent::Start, &[("site", "1")]).unwrap_err();
        assert!(matches!(e, CodecError::MissingField(_)));
    }

    #[test]
    fn unknown_checksum_algorithm_rejected_by_loader() {
        let err = HandlerProfile::from_toml_str(
            r#"
name = "bad"
request_end = "\r\n"
delimiter = ","
checksum = "sha256"
[intents]
ready = "RDY"
[start]
[field_order]
order = []
"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("checksum"), "{err}");
    }

    #[test]
    fn field_order_edit_changes_wire_format() {
        let mut p = profile();
        p.field_order.order = vec!["verdict".into(), "site".into(), "bin".into()];
        let frame = encode(
            &p,
            Intent::SendResult,
            &[("site", "3"), ("bin", "7"), ("verdict", "pass")],
        )
        .unwrap();
        let text = String::from_utf8_lossy(&frame).into_owned();
        assert!(text.starts_with("RES,pass,3,7,"), "{text}");
        let ev = decode(&p, &frame).unwrap();
        assert_eq!(ev.field("site"), Some("3"));
    }

    #[test]
    fn every_checksum_in_reviewed_set_roundtrips() {
        // Ready carries no fields: use SendResult with the profile layout.
        for algo in ["none", "sum8", "xor8", "crc8_ccitt", "crc16_ccitt"] {
            let mut p = profile();
            p.checksum.algo = ChecksumAlgo::parse(algo).unwrap();
            let frame = encode(
                &p,
                Intent::SendResult,
                &[("site", "3"), ("bin", "7"), ("verdict", "pass")],
            )
            .unwrap();
            let ev = decode(&p, &frame).unwrap();
            assert_eq!(ev.intent, Intent::SendResult, "{algo}");
            assert_eq!(ev.field("site"), Some("3"), "{algo}");
        }
    }
}
