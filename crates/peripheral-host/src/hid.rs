//! HIDAPI-backed transport.
//!
//! Framing rule: [`Report`] payloads never contain HIDAPI's leading report-ID
//! byte; [`Report::framed`] adds it. That keeps "zero for unnumbered reports"
//! testable without hardware and separates it from the model payload.

use std::ffi::CString;
use std::sync::Mutex;
use std::thread::ThreadId;
use std::time::Duration;

use hidapi::{HidApi, HidDevice};
use peripheral_core::hid_report::ReportDescriptor;
use peripheral_core::transport::{Report, ReportKind, Transport, TransportError};
use peripheral_core::util::fingerprint;

/// A descriptor read from a device, without keeping the handle.
#[derive(Clone, Debug)]
pub struct DescriptorProbe {
    pub descriptor: ReportDescriptor,
    pub raw: Vec<u8>,
    pub fingerprint: String,
}

/// HIDAPI's macOS backend keeps shared IOKit/CF state per enumeration pass.
/// Concurrent `HidApi` instances (for example a background refresh racing a
/// device open) can corrupt that state, so every enumeration, refresh and open
/// in this process goes through one context guarded by this lock.
static API: Mutex<Option<HidApi>> = Mutex::new(None);
/// The thread that is allowed to create the context. Recorded by
/// [`initialize`]; no other thread may lazily create one.
static API_OWNER: Mutex<Option<ThreadId>> = Mutex::new(None);

/// Whether `current` may create the process-wide HIDAPI context. Only the
/// thread that recorded itself through [`initialize`] may; a missing owner is
/// also a refusal, so a worker can never quietly become the initializer.
fn context_creation_error(owner: Option<ThreadId>, current: ThreadId) -> Option<TransportError> {
    match owner {
        Some(owner) if owner == current => None,
        Some(_) | None => Some(TransportError::NotInitialized),
    }
}

fn with_api<T>(
    action: impl FnOnce(&mut HidApi) -> Result<T, hidapi::HidError>,
) -> Result<T, TransportError> {
    let mut guard = API
        .lock()
        .map_err(|_| TransportError::Io("HIDAPI context lock was poisoned".into()))?;
    if guard.is_none() {
        let owner = *API_OWNER
            .lock()
            .map_err(|_| TransportError::Io("HIDAPI owner lock was poisoned".into()))?;
        if let Some(error) = context_creation_error(owner, std::thread::current().id()) {
            return Err(error);
        }
        *guard = Some(HidApi::new().map_err(|error| TransportError::Io(error.to_string()))?);
    }
    let api = guard.as_mut().expect("context initialized above");
    action(api).map_err(|error| map_error(error, Duration::ZERO))
}

/// Initialize HIDAPI on the calling thread. Must be called on the long-lived
/// main thread before any worker enumerates: hidapi's macOS backend keeps one
/// global IOHIDManager scheduled on the run loop of the initializing thread, so
/// initializing from a short-lived thread leaves it bound to a dead run loop
/// and later enumerations corrupt CoreFoundation state.
pub fn initialize() -> Result<(), TransportError> {
    let current = std::thread::current().id();
    {
        let mut owner = API_OWNER
            .lock()
            .map_err(|_| TransportError::Io("HIDAPI owner lock was poisoned".into()))?;
        match *owner {
            Some(existing) if existing != current => return Err(TransportError::NotInitialized),
            _ => *owner = Some(current),
        }
    }
    with_api(|_| Ok::<(), hidapi::HidError>(()))
}

/// Refresh and return every HID collection. Serialized with device opens.
pub fn enumerate_devices() -> Result<Vec<hidapi::DeviceInfo>, TransportError> {
    with_api(|api| {
        api.refresh_devices()?;
        Ok(api.device_list().cloned().collect())
    })
}

pub struct HidapiTransport {
    device: HidDevice,
    path: String,
}

impl HidapiTransport {
    pub fn open(path: &str) -> Result<Self, TransportError> {
        let c_path = CString::new(path.as_bytes())
            .map_err(|_| TransportError::Malformed("device path contains a NUL byte".into()))?;
        let device = with_api(|api| api.open_path(c_path.as_c_str()))?;
        Ok(Self {
            device,
            path: path.to_owned(),
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Non-blocking read used by the session loop.
    pub fn read_now(&mut self, kind: ReportKind, buf: &mut [u8]) -> Result<usize, TransportError> {
        self.read_inner(kind, buf, Duration::from_millis(0))
    }

    fn read_inner(
        &mut self,
        kind: ReportKind,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError> {
        match kind {
            ReportKind::Feature => self
                .device
                .get_feature_report(buf)
                .map_err(|err| map_error(err, timeout)),
            ReportKind::Input => {
                let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
                match self
                    .device
                    .read_timeout(buf, millis)
                    .map_err(|err| map_error(err, timeout))?
                {
                    // HIDAPI reports "no input report" as 0 bytes; treat it as
                    // a timeout instead of a successful empty read.
                    0 => Err(TransportError::Timeout(timeout)),
                    count => Ok(count),
                }
            }
            ReportKind::Output => Err(TransportError::Unsupported),
        }
    }

    /// Read the HID report descriptor by opening the collection read-only.
    /// Nothing is written to the device.
    pub fn probe_descriptor(path: &str) -> Result<DescriptorProbe, TransportError> {
        let transport = Self::open(path)?;
        let mut raw = vec![0u8; hidapi::MAX_REPORT_DESCRIPTOR_SIZE];
        let len = transport
            .device
            .get_report_descriptor(&mut raw)
            .map_err(|err| map_error(err, Duration::ZERO))?;
        raw.truncate(len);
        let descriptor = ReportDescriptor::parse(&raw)
            .map_err(|err| TransportError::Malformed(err.to_string()))?;
        let fingerprint = fingerprint(&raw, 12);
        Ok(DescriptorProbe {
            descriptor,
            raw,
            fingerprint,
        })
    }
}

impl Transport for HidapiTransport {
    fn write(&mut self, report: &Report) -> Result<(), TransportError> {
        let bytes = report.framed();
        match report.kind {
            ReportKind::Feature => self
                .device
                .send_feature_report(&bytes)
                .map_err(|err| map_error(err, Duration::ZERO)),
            ReportKind::Output => {
                let written = self
                    .device
                    .write(&bytes)
                    .map_err(|err| map_error(err, Duration::ZERO))?;
                if written != bytes.len() {
                    return Err(TransportError::Io(format!(
                        "short write: {written} of {} bytes",
                        bytes.len()
                    )));
                }
                Ok(())
            }
            ReportKind::Input => Err(TransportError::Unsupported),
        }
    }

    fn read(
        &mut self,
        kind: ReportKind,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError> {
        self.read_inner(kind, buf, timeout)
    }
}

/// Map HIDAPI's string errors onto the small transport error set. The C
/// library does not return typed errors, so this classifies by message and is
/// deliberately conservative: anything unknown is reported verbatim.
fn map_error(err: hidapi::HidError, timeout: Duration) -> TransportError {
    let text = err.to_string();
    let lower = text.to_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return TransportError::Timeout(timeout);
    }
    let denied = [
        "permission",
        "not permitted",
        "access denied",
        "insufficient",
    ];
    if denied.iter().any(|needle| lower.contains(needle)) {
        return TransportError::AccessDenied;
    }
    // Contention is transient, not a TCC grant failure: "exclusive access"
    // belongs here, not in the Input Monitoring path.
    if lower.contains("busy") || lower.contains("claimed") || lower.contains("exclusive access") {
        return TransportError::Busy;
    }
    if lower.contains("no such device")
        || lower.contains("disconnected")
        || lower.contains("device is gone")
        || lower.contains("not found")
    {
        return TransportError::Disconnected;
    }
    TransportError::Io(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_initializing_thread_may_create_the_context() {
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .expect("thread id");
        let current = std::thread::current().id();
        assert!(
            context_creation_error(Some(current), current).is_none(),
            "the recorded owner may create the context"
        );
        assert!(
            matches!(
                context_creation_error(Some(other), current),
                Some(TransportError::NotInitialized)
            ),
            "another thread must get the typed not-initialized error, not a new context"
        );
        assert!(
            matches!(
                context_creation_error(None, current),
                Some(TransportError::NotInitialized)
            ),
            "without initialize() there is no owner, so nobody may lazily create one"
        );
    }

    #[test]
    fn error_mapping_classifies_common_messages() {
        let timeout = Duration::from_millis(50);
        let err = hidapi::HidError::HidApiError {
            message: "hid_read_timeout: timed out".into(),
        };
        assert_eq!(map_error(err, timeout), TransportError::Timeout(timeout));

        let err = hidapi::HidError::HidApiError {
            message: "failed to open device: permission denied".into(),
        };
        assert_eq!(map_error(err, Duration::ZERO), TransportError::AccessDenied);

        let err = hidapi::HidError::HidApiError {
            message: "failed to open device: exclusive access".into(),
        };
        assert_eq!(
            map_error(err, Duration::ZERO),
            TransportError::Busy,
            "contention must not be reported as a missing Input Monitoring grant"
        );

        let err = hidapi::HidError::HidApiError {
            message: "The device is gone".into(),
        };
        assert_eq!(map_error(err, Duration::ZERO), TransportError::Disconnected);

        let err = hidapi::HidError::HidApiError {
            message: "something odd".into(),
        };
        assert!(matches!(
            map_error(err, Duration::ZERO),
            TransportError::Io(_)
        ));
    }
}
