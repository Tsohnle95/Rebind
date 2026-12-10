//! Host integration: HIDAPI enumeration and transport, native device-change
//! notifications, per-user profile storage and the one-writer session.

pub mod appnap;
pub mod discover;
pub mod hid;
pub mod hostkeymap;
pub mod input;
pub mod notify;
pub mod store;

pub use discover::{
    AccessState, CollectionView, DeviceRow, DeviceState, Inventory, RawCollection, UnknownDevice,
    classify, collect,
};
pub use hid::HidapiTransport;
pub use hostkeymap::{KeyMapping, OwnedMappings};
pub use notify::{DeviceEvent, DeviceWatcher};
pub use store::{config_root, load_json_opt, write_atomic, write_json_atomic};
