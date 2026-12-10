//! Transport abstraction shared by the fake and the real HID backend.
//!
//! A [`Report`] carries the model payload *without* HIDAPI's leading report-ID
//! byte. [`Report::framed`] produces exactly the buffer handed to HIDAPI, which
//! keeps the "zero for unnumbered reports" framing testable independently of
//! the model payload (plan card 02).

use std::time::Duration;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ReportKind {
    Feature,
    Output,
    Input,
}

impl ReportKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Feature => "feature",
            Self::Output => "output",
            Self::Input => "input",
        }
    }
}

/// One device-directed report, payload only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub kind: ReportKind,
    /// HID report ID; 0 means "unnumbered" and is still transmitted as a
    /// leading zero byte by HIDAPI.
    pub report_id: u8,
    pub payload: Vec<u8>,
}

impl Report {
    pub fn new(kind: ReportKind, report_id: u8, payload: impl Into<Vec<u8>>) -> Self {
        Self {
            kind,
            report_id,
            payload: payload.into(),
        }
    }

    /// Pad the payload with zeroes to `len` bytes.
    pub fn padded(mut self, len: usize) -> Self {
        if self.payload.len() < len {
            self.payload.resize(len, 0);
        }
        self
    }

    pub fn len(&self) -> usize {
        self.payload.len()
    }

    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }

    /// The exact buffer passed to `HidDevice::write`/`send_feature_report`.
    pub fn framed(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.payload.len() + 1);
        bytes.push(self.report_id);
        bytes.extend_from_slice(&self.payload);
        bytes
    }

    pub fn hex(&self) -> String {
        crate::codec::to_hex(&self.payload)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("operation timed out after {0:?}")]
    Timeout(Duration),
    #[error("device disconnected")]
    Disconnected,
    #[error("access denied (permission or exclusive-open failure)")]
    AccessDenied,
    #[error("device is busy (claimed by another process or transient error)")]
    Busy,
    #[error("unsupported by this transport")]
    Unsupported,
    #[error(
        "HIDAPI is not initialized on this thread; call hid::initialize() on the long-lived main thread first"
    )]
    NotInitialized,
    #[error("malformed response: {0}")]
    Malformed(String),
    #[error("transport I/O error: {0}")]
    Io(String),
}

/// Enumerated read/write operations. Implementations must be bounded: every
/// read takes an explicit timeout and writes must not retry forever.
pub trait Transport: Send {
    fn write(&mut self, report: &Report) -> Result<(), TransportError>;

    /// Read one report of `kind` into `buf`; returns the byte count, which may
    /// be shorter than `buf`.
    fn read(
        &mut self,
        kind: ReportKind,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError>;
}

/// Helper for the common "write payload padded to the descriptor's report
/// length" pattern used by both device codecs.
pub fn pad_to(payload: Vec<u8>, len: usize) -> Result<Vec<u8>, crate::codec::CodecError> {
    use crate::codec::CodecError;

    if payload.len() > len {
        return Err(CodecError::ReportTooSmall {
            kind: ReportKind::Output,
            needed: payload.len(),
            avail: len,
        });
    }
    let mut out = payload;
    out.resize(len, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_buffer_starts_with_the_report_id() {
        let report = Report::new(ReportKind::Feature, 0, [0x5b, 0x00, 0xaa]);
        assert_eq!(report.framed(), [0x00, 0x5b, 0x00, 0xaa]);
        assert_eq!(report.hex(), "5b00aa");

        let numbered = Report::new(ReportKind::Output, 0x02, [0x01]);
        assert_eq!(numbered.framed(), [0x02, 0x01]);
    }

    #[test]
    fn padding_only_extends() {
        let report = Report::new(ReportKind::Output, 0, [0x01]).padded(4);
        assert_eq!(report.payload, [0x01, 0x00, 0x00, 0x00]);
        let short = Report::new(ReportKind::Output, 0, [0x01]).padded(1);
        assert_eq!(short.payload, [0x01]);
    }

    #[test]
    fn pad_to_refuses_oversized_payloads() {
        assert!(pad_to(vec![0; 8], 4).is_err());
        assert_eq!(pad_to(vec![1, 2], 4).unwrap(), [1, 2, 0, 0]);
    }
}
