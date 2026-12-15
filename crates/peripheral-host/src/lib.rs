//! Host integration: HIDAPI enumeration and transport, native device-change
//! notifications, per-user profile storage and the one-writer session.

pub mod appnap;
pub mod discover;
pub mod hid;
pub mod hostkeymap;
pub mod input;
pub mod notify;
#[cfg(target_os = "macos")]
pub mod rawhid;
pub mod store;

pub use discover::{
    AccessState, CollectionView, DeviceRow, DeviceState, Inventory, OtherDevice, RawCollection,
    Transport, classify, collect,
};
pub use hid::HidapiTransport;
pub use hostkeymap::{HostTarget, KeyMapping, OwnedDevice, OwnedMappings};
pub use notify::{DeviceEvent, DeviceWatcher};
pub use store::{config_root, load_json_opt, write_atomic, write_json_atomic};

/// Drains Objective-C autoreleased objects created on a manually-created
/// worker thread. AppKit main-thread callbacks already run in a pool; device,
/// scan and listener threads do not, so IOKit calls would accumulate for the
/// lifetime of the thread.
#[cfg(target_os = "macos")]
pub struct AutoreleasePool {
    token: *mut std::ffi::c_void,
}

#[cfg(target_os = "macos")]
impl AutoreleasePool {
    pub fn new() -> Self {
        #[link(name = "objc")]
        unsafe extern "C" {
            fn objc_autoreleasePoolPush() -> *mut std::ffi::c_void;
        }
        Self {
            token: unsafe { objc_autoreleasePoolPush() },
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        #[link(name = "objc")]
        unsafe extern "C" {
            fn objc_autoreleasePoolPop(token: *mut std::ffi::c_void);
        }
        unsafe { objc_autoreleasePoolPop(self.token) };
    }
}

#[cfg(not(target_os = "macos"))]
pub struct AutoreleasePool;

#[cfg(not(target_os = "macos"))]
impl AutoreleasePool {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(target_os = "macos")]
impl Default for AutoreleasePool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_os = "macos"))]
impl Default for AutoreleasePool {
    fn default() -> Self {
        Self::new()
    }
}
