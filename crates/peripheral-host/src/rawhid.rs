//! Minimal macOS IOHIDDevice transport for the G-key path.
//!
//! HIDAPI registers an input-report callback, which materialises the device's
//! whole HIDElement graph (thousands of objects for the K95). The G-key and
//! brightness reports are small state reports, so poll `IOHIDDeviceGetReport`
//! instead and return only changed reports. No callback, no element graph.

use std::ffi::c_void;
use std::os::raw::c_char;
use std::time::{Duration, Instant};

use peripheral_core::transport::{Report, ReportKind, Transport, TransportError};

type CfIndex = isize;
type IoObject = u32;
type IoIterator = u32;
type IOReturn = i32;
type IOHIDDeviceRef = *mut c_void;

const K_IO_RETURN_SUCCESS: IOReturn = 0;
const K_IO_RETURN_EXCLUSIVE_ACCESS: IOReturn = 0xE000_02C5_u32 as IOReturn;
const K_IO_RETURN_NOT_PERMITTED: IOReturn = 0xE000_02E2_u32 as IOReturn;
const K_IO_HID_REPORT_TYPE_INPUT: u32 = 0;
const K_IO_HID_REPORT_TYPE_OUTPUT: u32 = 1;
const K_IO_HID_REPORT_TYPE_FEATURE: u32 = 2;
const REPORT_IDS: usize = 5;
const REPORT_CAPACITY: usize = 256;
const POLL_SLEEP: Duration = Duration::from_millis(20);

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: *mut c_void,
        existing: *mut IoIterator,
    ) -> IOReturn;
    fn IOIteratorNext(iterator: IoIterator) -> IoObject;
    fn IOObjectRelease(object: IoObject) -> IOReturn;
    fn IORegistryEntryGetRegistryEntryID(entry: IoObject, id: *mut u64) -> IOReturn;

    fn IOHIDDeviceCreate(allocator: *const c_void, service: IoObject) -> IOHIDDeviceRef;
    fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: u32) -> IOReturn;
    fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: u32) -> IOReturn;
    fn IOHIDDeviceGetReport(
        device: IOHIDDeviceRef,
        report_type: u32,
        report_id: CfIndex,
        report: *mut u8,
        report_length: *mut CfIndex,
    ) -> IOReturn;
    fn IOHIDDeviceSetReport(
        device: IOHIDDeviceRef,
        report_type: u32,
        report_id: CfIndex,
        report: *const u8,
        report_length: CfIndex,
    ) -> IOReturn;

    fn CFRelease(value: *const c_void);
}

pub struct RawTransport {
    device: IOHIDDeviceRef,
    last: [[u8; REPORT_CAPACITY]; REPORT_IDS],
    last_len: [usize; REPORT_IDS],
}

unsafe impl Send for RawTransport {}

impl RawTransport {
    pub fn open(path: &str) -> Result<Self, TransportError> {
        let id = path
            .strip_prefix("DevSrvsID:")
            .ok_or_else(|| TransportError::Malformed(format!("not a DevSrvsID path: {path}")))?
            .parse::<u64>()
            .map_err(|error| TransportError::Malformed(format!("bad DevSrvsID: {error}")))?;

        let service = unsafe { find_service(id)? };
        let device = unsafe { IOHIDDeviceCreate(std::ptr::null(), service) };
        unsafe {
            let _ = IOObjectRelease(service);
        }
        if device.is_null() {
            return Err(TransportError::Io("IOHIDDeviceCreate failed".into()));
        }
        let opened = unsafe { IOHIDDeviceOpen(device, 0) };
        if opened != K_IO_RETURN_SUCCESS {
            unsafe {
                CFRelease(device.cast());
            }
            return Err(map_return(opened));
        }
        Ok(Self {
            device,
            last: [[0u8; REPORT_CAPACITY]; REPORT_IDS],
            last_len: [0usize; REPORT_IDS],
        })
    }

    fn poll_once(&mut self, buf: &mut [u8]) -> Option<usize> {
        for id in 1..REPORT_IDS {
            let mut report = [0u8; REPORT_CAPACITY];
            let mut length = REPORT_CAPACITY as CfIndex;
            let result = unsafe {
                IOHIDDeviceGetReport(
                    self.device,
                    K_IO_HID_REPORT_TYPE_INPUT,
                    id as CfIndex,
                    report.as_mut_ptr(),
                    &mut length,
                )
            };
            if result != K_IO_RETURN_SUCCESS {
                continue;
            }
            let length = (length as usize).min(REPORT_CAPACITY);
            if length == 0 {
                continue;
            }
            if self.last_len[id] == length && self.last[id][..length] == report[..length] {
                continue;
            }
            self.last[id][..length].copy_from_slice(&report[..length]);
            self.last_len[id] = length;
            let framed_len = length.saturating_add(1);
            if framed_len > buf.len() {
                continue;
            }
            buf[0] = id as u8;
            buf[1..framed_len].copy_from_slice(&report[..length]);
            return Some(framed_len);
        }
        None
    }
}

unsafe fn find_service(id: u64) -> Result<IoObject, TransportError> {
    let matching = unsafe { IOServiceMatching(c"IOHIDDevice".as_ptr()) };
    if matching.is_null() {
        return Err(TransportError::Io("IOServiceMatching failed".into()));
    }
    let mut iterator = 0;
    let result = unsafe { IOServiceGetMatchingServices(0, matching, &mut iterator) };
    if result != K_IO_RETURN_SUCCESS {
        return Err(map_return(result));
    }
    if iterator == 0 {
        return Err(TransportError::Disconnected);
    }
    let mut service = unsafe { IOIteratorNext(iterator) };
    while service != 0 {
        let mut entry_id = 0u64;
        let status = unsafe { IORegistryEntryGetRegistryEntryID(service, &mut entry_id) };
        if status == K_IO_RETURN_SUCCESS && entry_id == id {
            unsafe {
                let _ = IOObjectRelease(iterator);
            }
            return Ok(service);
        }
        unsafe {
            let _ = IOObjectRelease(service);
        }
        service = unsafe { IOIteratorNext(iterator) };
    }
    unsafe {
        let _ = IOObjectRelease(iterator);
    }
    Err(TransportError::Disconnected)
}

fn map_return(result: IOReturn) -> TransportError {
    match result {
        K_IO_RETURN_NOT_PERMITTED => TransportError::AccessDenied,
        K_IO_RETURN_EXCLUSIVE_ACCESS => TransportError::Busy,
        _ => TransportError::Io(format!("IOHIDDevice error {result:#x}")),
    }
}

impl Transport for RawTransport {
    fn write(&mut self, report: &Report) -> Result<(), TransportError> {
        let _pool = crate::AutoreleasePool::new();
        let report_type = match report.kind {
            ReportKind::Output => K_IO_HID_REPORT_TYPE_OUTPUT,
            ReportKind::Feature => K_IO_HID_REPORT_TYPE_FEATURE,
            ReportKind::Input => return Err(TransportError::Unsupported),
        };
        let result = unsafe {
            IOHIDDeviceSetReport(
                self.device,
                report_type,
                CfIndex::from(report.report_id),
                report.payload.as_ptr(),
                report.payload.len() as CfIndex,
            )
        };
        if result == K_IO_RETURN_SUCCESS {
            Ok(())
        } else {
            Err(map_return(result))
        }
    }

    fn read(
        &mut self,
        kind: ReportKind,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, TransportError> {
        if kind != ReportKind::Input {
            return Err(TransportError::Unsupported);
        }
        let _pool = crate::AutoreleasePool::new();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(count) = self.poll_once(buf) {
                return Ok(count);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(TransportError::Timeout(timeout));
            }
            std::thread::sleep(POLL_SLEEP.min(deadline.saturating_duration_since(now)));
        }
    }
}

impl Drop for RawTransport {
    fn drop(&mut self) {
        unsafe {
            let _ = IOHIDDeviceClose(self.device, 0);
            CFRelease(self.device.cast());
        }
    }
}
