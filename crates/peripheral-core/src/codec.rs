//! Shared codec primitives: RGB values, hex helpers and codec errors.

use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::transport::ReportKind;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    #[error("{field} value {value} is outside {min}..={max}")]
    OutOfRange {
        field: &'static str,
        value: i64,
        min: i64,
        max: i64,
    },
    #[error("{field} value {value} is not a multiple of {step}")]
    NotStepped {
        field: &'static str,
        value: u32,
        step: u32,
    },
    #[error("no {kind:?} report is large enough: need {needed} bytes, descriptor allows {avail}")]
    ReportTooSmall {
        kind: ReportKind,
        needed: usize,
        avail: usize,
    },
    #[error("unsupported by this model: {0}")]
    Unsupported(&'static str),
    #[error("{0}")]
    Invalid(String),
}

/// An 8-bit-per-channel RGB color, serialized as `"#rrggbb"`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self::new(0, 0, 0);
    pub const RED: Self = Self::new(0xff, 0, 0);
    pub const GREEN: Self = Self::new(0, 0xff, 0);
    pub const BLUE: Self = Self::new(0, 0, 0xff);
    pub const WHITE: Self = Self::new(0xff, 0xff, 0xff);

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn from_hex_u32(value: u32) -> Self {
        Self {
            r: ((value >> 16) & 0xff) as u8,
            g: ((value >> 8) & 0xff) as u8,
            b: (value & 0xff) as u8,
        }
    }

    pub fn parse_hex(text: &str) -> Result<Self, CodecError> {
        let trimmed = text.trim().trim_start_matches('#');
        if trimmed.len() != 6 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(CodecError::Invalid(format!(
                "expected #rrggbb, got {text:?}"
            )));
        }
        let value = u32::from_str_radix(trimmed, 16)
            .map_err(|err| CodecError::Invalid(format!("bad color {text:?}: {err}")))?;
        Ok(Self::from_hex_u32(value))
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub const fn channels(self) -> [u8; 3] {
        [self.r, self.g, self.b]
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RgbVisitor;

        impl Visitor<'_> for RgbVisitor {
            type Value = Rgb;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an RGB string such as \"#ff0000\"")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Rgb::parse_hex(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(RgbVisitor)
    }
}

/// Lowercase hex without separators.
pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parse hex that may contain spaces, `0x` prefixes or `:`/`-` separators.
pub fn from_hex(text: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = text
        .trim()
        .trim_start_matches("0x")
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '-' | '_'))
        .collect();
    if !cleaned.len().is_multiple_of(2) {
        return Err(format!("hex string has odd length: {text:?}"));
    }
    let mut bytes = Vec::with_capacity(cleaned.len() / 2);
    for pair in cleaned.as_bytes().as_chunks::<2>().0 {
        let pair = std::str::from_utf8(pair).map_err(|err| err.to_string())?;
        bytes.push(
            u8::from_str_radix(pair, 16)
                .map_err(|_| format!("{pair:?} is not a hex byte in {text:?}"))?,
        );
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_round_trips_through_hex() {
        let color = Rgb::new(0x12, 0x34, 0xab);
        assert_eq!(color.to_hex(), "#1234ab");
        assert_eq!(Rgb::parse_hex("#1234AB").unwrap(), color);
        assert_eq!(Rgb::parse_hex("1234ab").unwrap(), color);
        assert!(Rgb::parse_hex("#1234").is_err());
        assert!(Rgb::parse_hex("#zzzzzz").is_err());
    }

    #[test]
    fn rgb_serializes_as_a_readable_string() {
        let color = Rgb::RED;
        let json = serde_json::to_string(&color).unwrap();
        assert_eq!(json, "\"#ff0000\"");
        let back: Rgb = serde_json::from_str(&json).unwrap();
        assert_eq!(back, color);
    }

    #[test]
    fn hex_helpers_accept_common_separators() {
        let bytes = from_hex("0x53 00:01-00_42").unwrap();
        assert_eq!(bytes, [0x53, 0x00, 0x01, 0x00, 0x42]);
        assert_eq!(to_hex(&bytes), "5300010042");
        assert!(from_hex("abc").is_err());
    }
}
