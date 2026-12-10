//! Reviewed, implementable checksum set (Rev 5 G4). Anything outside this
//! set is an engineering change, not a profile edit — the profile loader
//! rejects unknown algorithms.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksumAlgo {
    None,
    Sum8,
    Xor8,
    Crc8Ccitt,
    Crc16Ccitt,
}

impl ChecksumAlgo {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "sum8" => Some(Self::Sum8),
            "xor8" => Some(Self::Xor8),
            "crc8_ccitt" => Some(Self::Crc8Ccitt),
            "crc16_ccitt" => Some(Self::Crc16Ccitt),
            _ => None,
        }
    }

    /// Rendered as the on-wire token (uppercase hex, fixed width).
    pub fn apply(&self, data: &[u8]) -> String {
        match self {
            Self::None => String::new(),
            Self::Sum8 => format!("{:02X}", data.iter().fold(0u8, |a, b| a.wrapping_add(*b))),
            Self::Xor8 => format!("{:02X}", data.iter().fold(0u8, |a, b| a ^ *b)),
            Self::Crc8Ccitt => format!("{:02X}", crc8_ccitt(data)),
            Self::Crc16Ccitt => format!("{:04X}", crc16_ccitt(data)),
        }
    }
}

fn crc8_ccitt(data: &[u8]) -> u8 {
    let mut crc = 0x00u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // "123456789" standard check vectors.
        assert_eq!(ChecksumAlgo::Crc8Ccitt.apply(b"123456789"), "F4"); // CRC-8/SMBUS (poly 0x07) = 0xF4
        assert_eq!(ChecksumAlgo::Crc16Ccitt.apply(b"123456789"), "29B1"); // CRC-16/CCITT-FALSE
        assert_eq!(ChecksumAlgo::Sum8.apply(&[1, 2, 255]), "02"); // 258 wraps to 2
        assert_eq!(ChecksumAlgo::Xor8.apply(&[0b1010_1010, 0b1111_0000]), "5A"); // 0xAA ^ 0xF0
        assert_eq!(ChecksumAlgo::None.apply(b"anything"), "");
    }

    #[test]
    fn unknown_algorithm_rejected() {
        assert!(ChecksumAlgo::parse("md5").is_none());
        assert!(ChecksumAlgo::parse("SHA256").is_none());
    }
}
