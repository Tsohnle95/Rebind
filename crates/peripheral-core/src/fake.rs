//! A scriptable fake transport used by unit tests, the app's self-tests and
//! card 02's "delayed callback after unplug / cross-device write" checks.

use std::collections::VecDeque;
use std::time::Duration;

use crate::transport::{Report, ReportKind, Transport, TransportError};

/// Upper bound on retained reports so a runaway test cannot grow without
/// limit (mirrors the bounded queue the real session enforces).
const MAX_RECORDED: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptedResponse {
    pub kind: ReportKind,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadRequest {
    pub kind: ReportKind,
    pub buf_len: usize,
    pub timeout: Duration,
}

/// Records every write and read, can answer reads from a script, and can
/// simulate timeouts, denials and disconnects. Cloning gives a test another
/// handle with its own scripted queue but the same recorded history snapshot;
/// scan-probe tests use one clone per candidate path.
#[derive(Clone, Debug, Default)]
pub struct FakeTransport {
    written: Vec<Report>,
    read_requests: Vec<ReadRequest>,
    responses: VecDeque<ScriptedResponse>,
    pending_write_error: Option<TransportError>,
    pending_read_error: Option<TransportError>,
    connected: bool,
    dropped_writes: usize,
    dropped_reads: usize,
}

impl FakeTransport {
    pub fn new() -> Self {
        Self {
            connected: true,
            ..Self::default()
        }
    }

    pub fn queue_response(&mut self, kind: ReportKind, bytes: impl Into<Vec<u8>>) {
        self.responses.push_back(ScriptedResponse {
            kind,
            bytes: bytes.into(),
        });
    }

    pub fn queue_feature(&mut self, bytes: impl Into<Vec<u8>>) {
        self.queue_response(ReportKind::Feature, bytes);
    }

    pub fn queue_input(&mut self, bytes: impl Into<Vec<u8>>) {
        self.queue_response(ReportKind::Input, bytes);
    }

    pub fn fail_next_write(&mut self, error: TransportError) {
        self.pending_write_error = Some(error);
    }

    pub fn fail_next_read(&mut self, error: TransportError) {
        self.pending_read_error = Some(error);
    }

    /// Simulate removal: every subsequent operation fails like a closed handle
    /// would, and attempts are counted so a stale session is detectable.
    pub fn disconnect(&mut self) {
        self.connected = false;
    }

    pub fn reconnect(&mut self) {
        self.connected = true;
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn written(&self) -> &[Report] {
        &self.written
    }

    pub fn read_requests(&self) -> &[ReadRequest] {
        &self.read_requests
    }

    pub fn writes_of_kind(&self, kind: ReportKind) -> Vec<&Report> {
        self.written.iter().filter(|r| r.kind == kind).collect()
    }

    pub fn last_write(&self) -> Option<&Report> {
        self.written.last()
    }

    pub fn take_written(&mut self) -> Vec<Report> {
        std::mem::take(&mut self.written)
    }

    pub fn clear(&mut self) {
        self.written.clear();
        self.read_requests.clear();
        self.responses.clear();
    }

    pub fn dropped_writes(&self) -> usize {
        self.dropped_writes
    }

    pub fn dropped_reads(&self) -> usize {
        self.dropped_reads
    }

    fn check_connected(&mut self, read: bool) -> Result<(), TransportError> {
        if self.connected {
            Ok(())
        } else {
            if read {
                self.dropped_reads += 1;
            } else {
                self.dropped_writes += 1;
            }
            Err(TransportError::Disconnected)
        }
    }
}

impl Transport for FakeTransport {
    fn write(&mut self, report: &Report) -> Result<(), TransportError> {
        self.check_connected(false)?;
        if let Some(error) = self.pending_write_error.take() {
            return Err(error);
        }
        if self.written.len() >= MAX_RECORDED {
            self.written.remove(0);
        }
        self.written.push(report.clone());
        Ok(())
    }

    fn read(
        &mut self,
        kind: ReportKind,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError> {
        self.check_connected(true)?;
        if self.read_requests.len() < MAX_RECORDED {
            self.read_requests.push(ReadRequest {
                kind,
                buf_len: buf.len(),
                timeout,
            });
        }
        if let Some(error) = self.pending_read_error.take() {
            return Err(error);
        }
        match self.responses.front() {
            Some(response) if response.kind == kind => {
                let response = self.responses.pop_front().expect("front checked");
                let count = response.bytes.len().min(buf.len());
                buf[..count].copy_from_slice(&response.bytes[..count]);
                Ok(count)
            }
            _ => Err(TransportError::Timeout(timeout)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_writes_and_answers_scripted_reads() {
        let mut fake = FakeTransport::new();
        let report = Report::new(ReportKind::Feature, 0, [0x5b, 0x01]);
        fake.write(&report).unwrap();
        assert_eq!(fake.last_write(), Some(&report));

        fake.queue_feature([0x90, 0x31]);
        let mut buf = [0u8; 8];
        let count = fake
            .read(ReportKind::Feature, &mut buf, Duration::from_millis(50))
            .unwrap();
        assert_eq!(&buf[..count], [0x90, 0x31]);
        assert_eq!(fake.read_requests().len(), 1);
    }

    #[test]
    fn unscripted_read_times_out_and_failed_read_is_consumed_once() {
        let mut fake = FakeTransport::new();
        let mut buf = [0u8; 4];
        let err = fake
            .read(ReportKind::Input, &mut buf, Duration::from_millis(5))
            .unwrap_err();
        assert!(matches!(err, TransportError::Timeout(_)));

        fake.fail_next_read(TransportError::Busy);
        let err = fake
            .read(ReportKind::Input, &mut buf, Duration::from_millis(5))
            .unwrap_err();
        assert_eq!(err, TransportError::Busy);
        // the injected error was consumed; next read times out normally
        let err = fake
            .read(ReportKind::Input, &mut buf, Duration::from_millis(5))
            .unwrap_err();
        assert!(matches!(err, TransportError::Timeout(_)));
    }

    #[test]
    fn disconnect_blocks_writes_and_counts_them() {
        let mut fake = FakeTransport::new();
        fake.disconnect();
        let err = fake
            .write(&Report::new(ReportKind::Output, 0, [0x53]))
            .unwrap_err();
        assert_eq!(err, TransportError::Disconnected);
        assert_eq!(fake.dropped_writes(), 1);
        assert!(fake.written().is_empty());

        fake.reconnect();
        fake.write(&Report::new(ReportKind::Output, 0, [0x53]))
            .unwrap();
        assert_eq!(fake.written().len(), 1);
    }

    #[test]
    fn read_only_returns_what_fits_in_the_buffer() {
        let mut fake = FakeTransport::new();
        fake.queue_input([1, 2, 3, 4, 5]);
        let mut buf = [0u8; 2];
        let count = fake
            .read(ReportKind::Input, &mut buf, Duration::from_millis(5))
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(buf, [1, 2]);
    }
}
