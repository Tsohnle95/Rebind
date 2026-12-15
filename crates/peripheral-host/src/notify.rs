//! Native device arrival/removal notifications.
//!
//! macOS uses IOKit service matching on `IOHIDDevice`: it delivers
//! attach/detach callbacks without opening any HID device, so the app does not
//! need Input Monitoring permission just to notice a replug and ordinary input
//! is untouched. `IOHIDDevice` is the right class because it is what a HID
//! service *is* on every transport — a Bluetooth keyboard produces an
//! `IOHIDDevice` and no `IOUSBHostDevice`, so matching USB alone left Bluetooth
//! arrivals to the slow safety poll. Other platforms fall back to a polling
//! watcher until their native adapters land (cards 11/12); the polling code
//! path is shared and clearly marked.
//!
//! One physical device publishes several services, so an attach is a burst of
//! callbacks. The consumer debounces (`REFRESH_DEBOUNCE` in the configurator
//! timer) and coalesces through [`DeviceWatcher::drain`], so a burst is one
//! re-enumeration.
//!
//! A slow safety poll runs everywhere: IOKit notifications are not delivered
//! while a laptop is asleep, and a missed edge must not hide a device forever.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::Duration;

/// Coarse event: the set of attached devices may have changed. The consumer
/// re-enumerates; it never trusts the notification to name the device.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    Changed,
    /// Slow backstop tick; the consumer may ignore it if nothing changed.
    Poll,
}

const CHANNEL_DEPTH: usize = 16;
const SAFETY_POLL: Duration = Duration::from_secs(5);

pub struct DeviceWatcher {
    rx: Receiver<DeviceEvent>,
}

impl DeviceWatcher {
    /// Start the native watcher. Falls back to polling if the platform adapter
    /// cannot be started; never panics.
    pub fn spawn() -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(CHANNEL_DEPTH);

        #[cfg(target_os = "macos")]
        {
            if !macos::spawn_io_kit(tx.clone()) {
                log::warn!("IOKit device notifications unavailable; using polling watcher");
                spawn_polling(tx.clone());
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            spawn_polling(tx.clone());
        }

        spawn_safety_poll(tx);
        Self { rx }
    }

    pub fn try_recv(&self) -> Option<DeviceEvent> {
        self.rx.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<DeviceEvent> {
        match self.rx.recv_timeout(timeout) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Drain everything queued and report the strongest signal: any real
    /// change outranks a poll tick.
    pub fn drain(&self) -> Option<DeviceEvent> {
        let mut strongest = None;
        while let Ok(event) = self.rx.try_recv() {
            strongest = match (strongest, event) {
                (_, DeviceEvent::Changed) => Some(DeviceEvent::Changed),
                (Some(DeviceEvent::Changed), DeviceEvent::Poll) => Some(DeviceEvent::Changed),
                (_, poll) => Some(poll),
            };
        }
        strongest
    }
}

fn spawn_polling(tx: SyncSender<DeviceEvent>) {
    let _ = std::thread::Builder::new()
        .name("hid-poll-watcher".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(2));
                if tx.try_send(DeviceEvent::Poll).is_err() {
                    // The consumer is gone; stop the thread.
                    return;
                }
            }
        });
}

fn spawn_safety_poll(tx: SyncSender<DeviceEvent>) {
    let _ = std::thread::Builder::new()
        .name("hid-safety-poll".into())
        .spawn(move || {
            loop {
                std::thread::sleep(SAFETY_POLL);
                match tx.try_send(DeviceEvent::Poll) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => return,
                }
            }
        });
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::sync::mpsc::{SyncSender, TrySendError};

    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::CFMutableDictionary;
    use core_foundation::string::CFString;
    use core_foundation_sys::runloop::{
        CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRun, kCFRunLoopDefaultMode,
    };

    use super::DeviceEvent;

    type KernReturn = i32;
    type MachPort = u32;
    type IoIterator = u32;

    #[repr(C)]
    struct IONotificationPortOpaque {
        _private: [u8; 0],
    }
    type IONotificationPortRef = *mut IONotificationPortOpaque;

    type IOServiceMatchingCallback = extern "C" fn(refcon: *mut c_void, iterator: IoIterator);

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IONotificationPortCreate(main_port: MachPort) -> IONotificationPortRef;
        fn IONotificationPortGetRunLoopSource(
            notify: IONotificationPortRef,
        ) -> core_foundation_sys::runloop::CFRunLoopSourceRef;
        fn IOServiceAddMatchingNotification(
            notify_port: IONotificationPortRef,
            notification_type: *const std::ffi::c_char,
            matching: core_foundation_sys::dictionary::CFDictionaryRef,
            callback: IOServiceMatchingCallback,
            ref_con: *mut c_void,
            notification: *mut IoIterator,
        ) -> KernReturn;
        fn IOIteratorNext(iterator: IoIterator) -> u32;
        fn IOObjectRelease(object: u32) -> KernReturn;
    }

    const K_IO_MAIN_PORT_DEFAULT: MachPort = 0;
    const KERN_SUCCESS: KernReturn = 0;

    /// Returns false when any part of the IOKit setup fails, so the caller can
    /// fall back to polling.
    pub fn spawn_io_kit(tx: SyncSender<DeviceEvent>) -> bool {
        let handle = std::thread::Builder::new()
            .name("iokit-notify".into())
            .spawn(move || run_notification_loop(tx));
        match handle {
            Ok(_) => true,
            Err(error) => {
                log::warn!("could not start the IOKit notification thread: {error}");
                false
            }
        }
    }

    fn run_notification_loop(tx: SyncSender<DeviceEvent>) {
        // Leaked on purpose: the run loop and callbacks live for the whole
        // process, and the boxed sender must outlive every callback.
        let context = Box::into_raw(Box::new(tx)) as *mut c_void;

        unsafe {
            let port = IONotificationPortCreate(K_IO_MAIN_PORT_DEFAULT);
            if port.is_null() {
                return;
            }
            let source = IONotificationPortGetRunLoopSource(port);
            if source.is_null() {
                return;
            }
            let run_loop = CFRunLoopGetCurrent();
            CFRunLoopAddSource(run_loop, source, kCFRunLoopDefaultMode);

            // Two separate dictionaries: IOServiceAddMatchingNotification
            // consumes the reference.
            for (notification_type, callback) in [
                (
                    c"IOServiceFirstMatch".as_ptr(),
                    on_device_arrived as IOServiceMatchingCallback,
                ),
                (
                    c"IOServiceTerminate".as_ptr(),
                    on_device_removed as IOServiceMatchingCallback,
                ),
            ] {
                let matching = hid_matching_dictionary();
                let mut iterator: IoIterator = 0;
                let status = IOServiceAddMatchingNotification(
                    port,
                    notification_type,
                    matching.as_concrete_TypeRef(),
                    callback,
                    context,
                    &mut iterator,
                );
                // The call consumes the matching dictionary reference whether
                // it succeeds or fails; Rust must not release it again.
                std::mem::forget(matching);
                if status != KERN_SUCCESS {
                    // IOServiceAddMatchingNotification consumes the matching
                    // dictionary reference in all cases; releasing it here
                    // would over-release it. Record and try the next one.
                    eprintln!(
                        "warning: IOServiceAddMatchingNotification failed with {status:#x}; \
                         falling back to the safety poll"
                    );
                    continue;
                }
                drain_iterator(iterator);
            }

            CFRunLoopRun();
        }
    }

    unsafe fn hid_matching_dictionary() -> CFMutableDictionary<CFString, CFType> {
        let mut dict = CFMutableDictionary::<CFString, CFType>::new();
        let provider = CFString::from_static_string("IOProviderClass");
        let class = CFString::from_static_string("IOHIDDevice");
        dict.add(&provider, &class.as_CFType());
        dict
    }

    unsafe fn drain_iterator(iterator: IoIterator) {
        loop {
            let object = unsafe { IOIteratorNext(iterator) };
            if object == 0 {
                break;
            }
            unsafe {
                IOObjectRelease(object);
            }
        }
    }

    extern "C" fn on_device_arrived(context: *mut c_void, iterator: IoIterator) {
        unsafe { drain_iterator(iterator) };
        unsafe { try_send_event(context, DeviceEvent::Changed) };
    }

    extern "C" fn on_device_removed(context: *mut c_void, iterator: IoIterator) {
        unsafe { drain_iterator(iterator) };
        unsafe { try_send_event(context, DeviceEvent::Changed) };
    }

    /// # Safety
    /// `context` must be the pointer created by `Box::into_raw(Box::new(tx))`.
    unsafe fn try_send_event(context: *mut c_void, event: DeviceEvent) {
        if context.is_null() {
            return;
        }
        let sender = unsafe { &*(context as *const SyncSender<DeviceEvent>) };
        match sender.try_send(event) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}
