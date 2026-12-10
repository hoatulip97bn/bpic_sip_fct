//! Handler profile (handler.toml). Pure data + strict validation; loading
//! an edited bundle happens between lots only (plan §1) — enforcement of
//! that workflow lives in station_io, not here.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::checksum::ChecksumAlgo;
use crate::Intent;

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("profile field '{field}': {msg}")]
    Invalid { field: String, msg: String },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandlerProfile {
    pub name: String,
    #[serde(default)]
    pub model: String,
    pub request_end: String,
    #[serde(default)]
    pub ack_token: Option<String>,
    #[serde(default)]
    pub nack_token: Option<String>,
    pub delimiter: String,
    #[serde(default)]
    pub site_base: u16,
    /// Only the reviewed set is accepted (Rev 5 G4).
    pub checksum: ChecksumSpec,
    #[serde(default)]
    pub intents: IntentTokens,
    pub field_order: FieldOrder,
    /// Whether TDE/Automation have supplied and signed a verified wire
    /// contract for this handler (X3). Absent means `Illustrative`: the codec
    /// may replay and lint it, but encoding a frame for transmission is
    /// refused, so an unverified token can never reach a live handler.
    #[serde(default)]
    pub contract_status: ContractStatus,
}

/// Evidence state of a handler wire contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractStatus {
    /// Tokens are placeholders; no live transmission is permitted.
    #[default]
    Illustrative,
    /// Direction, byte samples, firmware, timing bounds and successful/failed
    /// exchanges were supplied and replayed against golden frames (X3).
    Verified,
}

#[derive(Debug, Clone)]
pub struct ChecksumSpec {
    pub algo: ChecksumAlgo,
}

impl<'de> Deserialize<'de> for ChecksumSpec {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        match ChecksumAlgo::parse(&s) {
            Some(algo) => Ok(Self { algo }),
            None => Err(serde::de::Error::custom(format!(
                "unsupported checksum '{s}': only none/sum8/xor8/crc8_ccitt/crc16_ccitt are profile-editable (Rev 5 G4)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentTokens {
    #[serde(default, rename = "ready")]
    pub ready: Option<String>,
    #[serde(default, rename = "start")]
    pub start: Option<String>,
    #[serde(default, rename = "result")]
    pub result: Option<String>,
    #[serde(default, rename = "sort_ack")]
    pub sort_ack: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldOrder {
    #[serde(default)]
    pub order: Vec<String>,
}

impl HandlerProfile {
    pub fn from_toml_str(s: &str) -> Result<Self, ProfileError> {
        let p: Self = toml::from_str(s)?;
        p.validate()?;
        Ok(p)
    }

    /// Refuse to encode for transmission unless X3 signed the wire contract.
    pub fn require_verified(&self) -> Result<(), ProfileError> {
        match self.contract_status {
            ContractStatus::Verified => Ok(()),
            ContractStatus::Illustrative => Err(ProfileError::Invalid {
                field: "contract_status".into(),
                msg: format!(
                    "profile '{}' is illustrative: X3 must supply a verified wire contract before live transmission",
                    self.name
                ),
            }),
        }
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.name.is_empty() {
            return Err(ProfileError::Invalid {
                field: "name".into(),
                msg: "empty".into(),
            });
        }
        if self.request_end.is_empty() {
            return Err(ProfileError::Invalid {
                field: "request_end".into(),
                msg: "empty".into(),
            });
        }
        if self.delimiter.is_empty() || self.delimiter.chars().count() != 1 {
            return Err(ProfileError::Invalid {
                field: "delimiter".into(),
                msg: "must be exactly one character".into(),
            });
        }
        for t in [&self.ack_token, &self.nack_token].into_iter().flatten() {
            if t.is_empty() {
                return Err(ProfileError::Invalid {
                    field: "ack/nack token".into(),
                    msg: "empty".into(),
                });
            }
        }
        if self.ack_token.is_none() && self.nack_token.is_none() {
            return Err(ProfileError::Invalid {
                field: "ack_token".into(),
                msg: "a profile must define at least an ACK or NACK pattern".into(),
            });
        }
        // A status token that collides with an intent token is ambiguous on
        // decode: is it the acknowledgement, or the action? Refuse at load
        // rather than let the codec pick one.
        let intent_tokens: Vec<&str> = Intent::ALL_INTENTS
            .into_iter()
            .filter_map(|i| self.intent_token(i))
            .collect();
        for status in [&self.ack_token, &self.nack_token].into_iter().flatten() {
            if intent_tokens.contains(&status.as_str()) {
                return Err(ProfileError::Invalid {
                    field: "ack_token/nack_token".into(),
                    msg: format!(
                        "'{status}' collides with an intent token; decode cannot tell an \n\
                         acknowledgement from an action"
                    ),
                });
            }
        }
        for f in &self.field_order.order {
            if f.is_empty() {
                return Err(ProfileError::Invalid {
                    field: "field_order".into(),
                    msg: "empty field name".into(),
                });
            }
        }
        Ok(())
    }

    pub fn intent_token(&self, intent: Intent) -> Option<&str> {
        match intent {
            Intent::Ready => self.intents.ready.as_deref(),
            Intent::Start => self.intents.start.as_deref(),
            Intent::SendResult => self.intents.result.as_deref(),
            Intent::SortAck => self.intents.sort_ack.as_deref(),
        }
    }

    pub fn intent_from_token(&self, token: &str) -> Option<Intent> {
        let mut found: Vec<Intent> = Intent::ALL_INTENTS
            .into_iter()
            .filter(|i| self.intent_token(*i) == Some(token))
            .collect();
        // Ambiguous tokens (same string for two intents) are rejected: the
        // codec never guesses.
        if found.len() == 1 {
            Some(found.pop().unwrap())
        } else {
            None
        }
    }
}

impl Intent {
    /// Every intent, kept in one place for reverse lookup and load-time checks.
    pub const ALL_INTENTS: [Intent; 4] = [
        Intent::Ready,
        Intent::Start,
        Intent::SendResult,
        Intent::SortAck,
    ];

    /// Unused map helper kept for symmetry with field_order handling.
    #[allow(dead_code)]
    pub fn token_map(profile: &HandlerProfile) -> BTreeMap<&str, Intent> {
        let mut m = BTreeMap::new();
        for i in Self::ALL_INTENTS {
            if let Some(t) = profile.intent_token(i) {
                m.insert(t, i);
            }
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
name = "h1"
request_end = "\n"
delimiter = ","
ack_token = "ACK"
checksum = "none"
[intents]
ready = "RDY"
[field_order]
order = ["site"]
"#;

    #[test]
    fn minimal_profile_loads() {
        let p = HandlerProfile::from_toml_str(MINIMAL).unwrap();
        assert_eq!(p.intent_token(Intent::Ready), Some("RDY"));
        assert_eq!(p.intent_from_token("RDY"), Some(Intent::Ready));
    }

    #[test]
    fn illustrative_profile_cannot_transmit() {
        // X3 gate: an unverified token set may be linted and replayed, but
        // encoding it for a live handler is refused.
        let p = HandlerProfile::from_toml_str(MINIMAL).unwrap();
        assert!(matches!(
            p.require_verified(),
            Err(ProfileError::Invalid { .. })
        ));
        let mut verified = p.clone();
        verified.contract_status = ContractStatus::Verified;
        assert!(verified.require_verified().is_ok());
    }

    #[test]
    fn unknown_field_rejected() {
        let bad = MINIMAL.replace("name =", "surplus = 1\nname =");
        assert!(HandlerProfile::from_toml_str(&bad).is_err());
    }

    #[test]
    fn multi_char_delimiter_rejected() {
        let bad = MINIMAL.replace("delimiter = \",\"", "delimiter = \"::\"");
        assert!(HandlerProfile::from_toml_str(&bad).is_err());
    }

    #[test]
    fn no_ack_no_nack_rejected() {
        let bad = MINIMAL.replace("ack_token = \"ACK\"\n", "");
        assert!(HandlerProfile::from_toml_str(&bad).is_err());
    }

    #[test]
    fn ambiguous_intent_token_rejected_on_decode() {
        let mut p = HandlerProfile::from_toml_str(MINIMAL).unwrap();
        p.intents.start = Some("RDY".into()); // collides with ready
        assert_eq!(p.intent_from_token("RDY"), None);
    }

    /// A status token that is also an intent token would make decode guess
    /// between "acknowledgement" and "action": refused at load (M4).
    #[test]
    fn status_token_colliding_with_an_intent_is_rejected() {
        let src = MINIMAL.replace("ack_token = \"ACK\"", "ack_token = \"RDY\"");
        assert_ne!(src, MINIMAL, "test precondition: profile must carry an ACK");
        let err = HandlerProfile::from_toml_str(&src).unwrap_err();
        assert!(err.to_string().contains("collides"), "{err}");
    }
}
