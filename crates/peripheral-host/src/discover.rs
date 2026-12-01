//! Read-only device discovery.
//!
//! [`collect`] asks HIDAPI for every HID collection and stores only metadata:
//! no device is opened, no report is sent. [`classify`] is pure and turns that
//! list into one row per physical supported device plus a discovery-only list
//! for unknown hardware.
//!
//! Identity rules (plan contract "One physical device, one row"):
//! * a supported model is matched by VID:PID only;
//! * collections are assigned roles from the model's measured usage page/usage
//!   pairs, never from a guessed product string;
//! * host-local open paths stay out of serialized fixtures and portable
//!   profiles;
//! * identical devices without a serial are grouped together and marked
//!   ambiguous so the owner must choose a target before anything is written.

use std::collections::BTreeMap;

use peripheral_core::hid_report::{DescriptorError, ReportDescriptor};
use peripheral_core::ids::{CollectionRole, Model, UsbId};
use peripheral_core::util::fingerprint;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum DiscoverError {
    #[error("HIDAPI enumeration failed: {0}")]
    Hid(#[from] peripheral_core::TransportError),
    #[error(transparent)]
    Descriptor(#[from] DescriptorError),
}

/// One HID collection as reported by the OS. Serialized evidence never
/// contains the path, the serial number, or a reversible form of either.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawCollection {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    pub release_number: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub interface_number: i32,
    pub bus: String,
    #[serde(default)]
    pub serial_present: bool,
    /// Non-reversible local identity token derived from the serial, when the
    /// device exposes one. Never serialized.
    #[serde(skip)]
    pub serial_token: Option<String>,
    /// Host-local open path. Never serialized, never part of a profile.
    #[serde(skip)]
    pub path: String,
}

impl RawCollection {
    pub fn usb_id(&self) -> UsbId {
        UsbId::new(self.vendor_id, self.product_id)
    }

    pub fn role_for(&self, model: Model) -> CollectionRole {
        model
            .collections()
            .iter()
            .find(|hint| hint.usage_page == self.usage_page && hint.usage == self.usage)
            .map(|hint| hint.role)
            .unwrap_or(CollectionRole::Other)
    }
}

/// Collect every HID collection visible to the OS. Read-only.
pub fn collect() -> Result<Vec<RawCollection>, DiscoverError> {
    let devices = crate::hid::enumerate_devices()?;
    Ok(devices
        .iter()
        .map(|info| {
            let serial = info.serial_number();
            RawCollection {
                vendor_id: info.vendor_id(),
                product_id: info.product_id(),
                product: info.product_string().map(str::to_owned),
                manufacturer: info.manufacturer_string().map(str::to_owned),
                release_number: info.release_number(),
                usage_page: info.usage_page(),
                usage: info.usage(),
                interface_number: info.interface_number(),
                bus: format!("{:?}", info.bus_type()),
                serial_present: serial.is_some(),
                serial_token: serial.map(|value| format!("s{}", fingerprint(value.as_bytes(), 10))),
                path: info.path().to_string_lossy().into_owned(),
            }
        })
        .collect())
}

/// What we know about access to one collection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state", content = "detail")]
pub enum AccessState {
    /// No open was attempted (startup inventory).
    #[default]
    Unprobed,
    /// Opened in shared mode and read without writing.
    Opened,
    /// The OS refused an open: permission, exclusive claim or missing device.
    Denied(String),
    /// Transient failure such as a device claimed by another process.
    Busy(String),
    /// Any other open failure.
    Failed(String),
}

impl AccessState {
    pub fn is_openable(&self) -> bool {
        matches!(self, Self::Opened | Self::Unprobed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionView {
    pub role: CollectionRole,
    pub usage_page: u16,
    pub usage: u16,
    pub interface_number: i32,
    pub raw: RawCollection,
    #[serde(default)]
    pub access: AccessState,
    #[serde(default)]
    pub reports: Option<ReportDescriptor>,
    #[serde(skip)]
    pub descriptor_raw: Option<Vec<u8>>,
    #[serde(default)]
    pub report_error: Option<String>,
}

impl CollectionView {
    pub fn describe_usage(&self) -> String {
        format!("{:04x}:{:04x}", self.usage_page, self.usage)
    }

    pub fn report_summary(&self) -> String {
        match (&self.reports, &self.report_error) {
            (_, Some(error)) => format!("descriptor error: {error}"),
            (Some(reports), None) => reports.summary(),
            (None, None) => "not probed".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceState {
    /// Model matched and exactly one vendor collection can be used.
    Ready,
    /// Model matched but no vendor collection: discovery only.
    MissingControlCollection,
    /// More than one candidate control collection: owner must choose.
    AmbiguousControlCollection,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRow {
    pub model: Model,
    pub usb_id: UsbId,
    pub name: String,
    pub serial_present: bool,
    /// Stable local identifier for evidence and profile assignment. Contains a
    /// non-reversible token, never the serial itself.
    pub identity: String,
    pub state: DeviceState,
    pub collections: Vec<CollectionView>,
    /// Index into `collections` of the single usable vendor collection.
    pub control: Option<usize>,
}

impl DeviceRow {
    pub fn control_collection(&self) -> Option<&CollectionView> {
        self.control.and_then(|index| self.collections.get(index))
    }

    pub fn collections_for(&self, role: CollectionRole) -> impl Iterator<Item = &CollectionView> {
        self.collections.iter().filter(move |c| c.role == role)
    }

    pub fn is_ready(&self) -> bool {
        self.state == DeviceState::Ready
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownDevice {
    pub usb_id: UsbId,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    pub collections: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub devices: Vec<DeviceRow>,
    pub unknown: Vec<UnknownDevice>,
}

impl Inventory {
    pub fn device(&self, model: Model) -> Option<&DeviceRow> {
        self.devices.iter().find(|row| row.model == model)
    }
}

struct UnknownAccumulator {
    product: Option<String>,
    manufacturer: Option<String>,
    collections: usize,
}

/// Pure classification of a collected list. Two identical supported devices
/// with the same (or missing) serial are deliberately collapsed into one row
/// with an ambiguous control collection; the owner picks the target before any
/// write instead of the app guessing.
pub fn classify(raw: &[RawCollection]) -> Inventory {
    let mut supported: BTreeMap<(u16, u16, Option<String>), Vec<&RawCollection>> = BTreeMap::new();
    let mut unknown: BTreeMap<(u16, u16), UnknownAccumulator> = BTreeMap::new();

    for collection in raw {
        let usb = collection.usb_id();
        if Model::from_usb(usb).is_some() {
            let key = (usb.vendor, usb.product, collection.serial_token.clone());
            supported.entry(key).or_default().push(collection);
        } else {
            let entry =
                unknown
                    .entry((usb.vendor, usb.product))
                    .or_insert_with(|| UnknownAccumulator {
                        product: collection.product.clone(),
                        manufacturer: collection.manufacturer.clone(),
                        collections: 0,
                    });
            entry.collections += 1;
        }
    }

    let mut devices = Vec::with_capacity(supported.len());
    for ((_, _, token), collections) in supported {
        let usb = collections[0].usb_id();
        let model = Model::from_usb(usb).expect("supported group");
        let mut views: Vec<CollectionView> = collections
            .iter()
            .map(|raw| CollectionView {
                role: raw.role_for(model),
                usage_page: raw.usage_page,
                usage: raw.usage,
                interface_number: raw.interface_number,
                raw: (*raw).clone(),
                access: AccessState::Unprobed,
                reports: None,
                descriptor_raw: None,
                report_error: None,
            })
            .collect();
        views.sort_by_key(|view| (view.usage_page, view.usage, view.interface_number));

        let controls: Vec<usize> = views
            .iter()
            .enumerate()
            .filter(|(_, view)| view.role == CollectionRole::Vendor)
            .map(|(index, _)| index)
            .collect();

        let (state, control) = match controls.as_slice() {
            [only] => (DeviceState::Ready, Some(*only)),
            [] => (DeviceState::MissingControlCollection, None),
            _ => (DeviceState::AmbiguousControlCollection, None),
        };

        let identity = match &token {
            Some(token) => format!("{}#{token}", model.slug()),
            None => format!("{}#unidentified", model.slug()),
        };

        devices.push(DeviceRow {
            model,
            usb_id: usb,
            name: model.display_name().to_string(),
            serial_present: collections[0].serial_present,
            identity,
            state,
            collections: views,
            control,
        });
    }

    // Stable display order: mouse first, keyboard second.
    devices.sort_by_key(|row| match row.model {
        Model::Sensei310 => 0,
        Model::K95Platinum => 1,
    });

    let unknown = unknown
        .into_iter()
        .map(|((vendor, product), accumulator)| UnknownDevice {
            usb_id: UsbId::new(vendor, product),
            product: accumulator.product,
            manufacturer: accumulator.manufacturer,
            collections: accumulator.collections,
        })
        .collect();

    Inventory { devices, unknown }
}

impl DeviceRow {
    /// Fingerprint of the control collection's descriptor, used in evidence
    /// instead of a raw dump.
    pub fn descriptor_fingerprint(&self) -> Option<String> {
        let view = self.control_collection()?;
        let reports = view.reports.as_ref()?;
        let text = format!("{reports:?}");
        Some(fingerprint(text.as_bytes(), 12))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection(
        vendor: u16,
        product: u16,
        usage_page: u16,
        usage: u16,
        serial: Option<&str>,
    ) -> RawCollection {
        RawCollection {
            vendor_id: vendor,
            product_id: product,
            product: Some("fixture".into()),
            manufacturer: Some("fixture".into()),
            release_number: 0,
            usage_page,
            usage,
            interface_number: 1,
            bus: "Usb".into(),
            serial_present: serial.is_some(),
            serial_token: serial.map(|s| format!("s{}", fingerprint(s.as_bytes(), 10))),
            path: format!("fixture-{vendor:04x}-{product:04x}-{usage_page:04x}-{usage:02x}"),
        }
    }

    fn sensei(serial: Option<&str>) -> Vec<RawCollection> {
        vec![
            collection(0x1038, 0x1722, 0x0001, 0x0006, serial),
            collection(0x1038, 0x1722, 0x0001, 0x0002, serial),
            collection(0x1038, 0x1722, 0xffc0, 0x0001, serial),
        ]
    }

    fn k95(serial: Option<&str>) -> Vec<RawCollection> {
        vec![
            collection(0x1b1c, 0x1b2d, 0x0001, 0x0006, serial),
            collection(0x1b1c, 0x1b2d, 0xffc2, 0x0004, serial),
        ]
    }

    #[test]
    fn two_devices_produce_two_ready_rows_with_distinct_roles() {
        let mut raw = sensei(Some("mouse-serial"));
        raw.extend(k95(Some("kb-serial")));
        let inventory = classify(&raw);

        assert_eq!(inventory.devices.len(), 2);
        assert_eq!(
            inventory.devices[0].model,
            Model::Sensei310,
            "the mouse is listed before the keyboard"
        );
        let mouse = inventory.device(Model::Sensei310).unwrap();
        let keyboard = inventory.device(Model::K95Platinum).unwrap();
        assert!(mouse.is_ready());
        assert!(keyboard.is_ready());

        let mouse_roles: Vec<CollectionRole> = mouse.collections.iter().map(|c| c.role).collect();
        assert_eq!(
            mouse_roles,
            vec![
                CollectionRole::Pointer,
                CollectionRole::Keyboard,
                CollectionRole::Vendor
            ]
        );
        let keyboard_roles: Vec<CollectionRole> =
            keyboard.collections.iter().map(|c| c.role).collect();
        assert_eq!(
            keyboard_roles,
            vec![CollectionRole::Keyboard, CollectionRole::Vendor]
        );

        // The mouse's keyboard collection is never the keyboard's control
        // collection, and vice versa.
        assert_eq!(
            keyboard.control_collection().unwrap().describe_usage(),
            "ffc2:0004"
        );
        assert_eq!(
            mouse.control_collection().unwrap().describe_usage(),
            "ffc0:0001"
        );
    }

    #[test]
    fn identical_devices_without_serials_are_ambiguous_not_guessed() {
        let mut raw = sensei(None);
        raw.extend(sensei(None));
        let inventory = classify(&raw);
        assert_eq!(inventory.devices.len(), 1);
        let row = &inventory.devices[0];
        assert_eq!(row.state, DeviceState::AmbiguousControlCollection);
        assert!(row.control.is_none());
        assert!(row.identity.ends_with("#unidentified"));
    }

    #[test]
    fn identical_devices_with_distinct_serials_stay_separate() {
        let mut raw = sensei(Some("serial-a"));
        raw.extend(sensei(Some("serial-b")));
        let inventory = classify(&raw);
        assert_eq!(inventory.devices.len(), 2);
        assert!(inventory.devices.iter().all(DeviceRow::is_ready));
        assert_ne!(inventory.devices[0].identity, inventory.devices[1].identity);
    }

    #[test]
    fn missing_vendor_collection_is_discovery_only() {
        let raw = vec![collection(0x1b1c, 0x1b2d, 0x0001, 0x0006, None)];
        let inventory = classify(&raw);
        assert_eq!(
            inventory.devices[0].state,
            DeviceState::MissingControlCollection
        );
        assert!(inventory.devices[0].control.is_none());
    }

    #[test]
    fn unknown_hardware_is_listed_but_never_opens() {
        let raw = vec![collection(0x046d, 0xc52b, 0x0001, 0x0006, None)];
        let inventory = classify(&raw);
        assert!(inventory.devices.is_empty());
        assert_eq!(inventory.unknown.len(), 1);
        assert_eq!(inventory.unknown[0].usb_id, UsbId::new(0x046d, 0xc52b));
    }

    #[test]
    fn serials_are_hashed_and_never_serialized() {
        let raw = k95(Some("KB-SECRET-123"));
        let collection = &raw[0];
        assert!(collection.serial_present);
        let token = collection.serial_token.as_ref().unwrap();
        assert!(!token.contains("KB-SECRET-123"));
        let json = serde_json::to_string(collection).unwrap();
        assert!(!json.contains("KB-SECRET-123"));
        assert!(!json.contains(&collection.path));
        assert!(json.contains("\"serial_present\":true"));
    }

    #[test]
    fn identity_is_stable_across_enumeration_order() {
        let mut first = sensei(Some("abc"));
        first.extend(k95(Some("def")));
        let reordered: Vec<RawCollection> = first.iter().rev().cloned().collect();
        let a = classify(&first);
        let b = classify(&reordered);
        assert_eq!(a.devices[0].identity, b.devices[0].identity);
        assert_eq!(a.devices[1].identity, b.devices[1].identity);
    }
}

#[cfg(test)]
mod captured_fixtures {
    use super::*;

    const MAC_COLLECTIONS: &str =
        include_str!("../../../evidence/inventory/collections-macos-aarch64.json");

    #[derive(serde::Deserialize)]
    struct Fixture {
        platform: String,
        collections: Vec<RawCollection>,
    }

    #[test]
    fn mac_fixture_has_both_physical_devices_with_distinct_collections() {
        let fixture: Fixture = serde_json::from_str(MAC_COLLECTIONS).unwrap();
        assert_eq!(fixture.platform, "macos-aarch64");
        let inventory = classify(&fixture.collections);

        assert_eq!(inventory.devices.len(), 2, "one row per physical device");
        let mouse = inventory
            .device(Model::Sensei310)
            .expect("Sensei 310 must be in the Mac fixture");
        let keyboard = inventory
            .device(Model::K95Platinum)
            .expect("K95 Platinum must be in the Mac fixture");

        assert!(mouse.is_ready());
        assert!(keyboard.is_ready());

        let mouse_roles: std::collections::BTreeSet<CollectionRole> =
            mouse.collections.iter().map(|c| c.role).collect();
        assert!(mouse_roles.contains(&CollectionRole::Pointer));
        assert!(mouse_roles.contains(&CollectionRole::Keyboard));
        assert!(mouse_roles.contains(&CollectionRole::Vendor));

        let keyboard_roles: std::collections::BTreeSet<CollectionRole> =
            keyboard.collections.iter().map(|c| c.role).collect();
        assert!(keyboard_roles.contains(&CollectionRole::Keyboard));
        assert!(keyboard_roles.contains(&CollectionRole::Vendor));

        let mouse_control = mouse.control_collection().unwrap();
        let keyboard_control = keyboard.control_collection().unwrap();
        assert_eq!(mouse_control.describe_usage(), "ffc0:0001");
        assert_eq!(keyboard_control.describe_usage(), "ffc2:0004");
        assert_eq!(mouse_control.interface_number, 0);
        assert_eq!(keyboard_control.interface_number, 1);
        assert_ne!(
            (mouse_control.usage_page, mouse_control.usage),
            (keyboard_control.usage_page, keyboard_control.usage),
            "each model has its own vendor control collection"
        );
    }

    #[test]
    fn captured_fixture_never_serializes_serials_or_paths() {
        let fixture: Fixture = serde_json::from_str(MAC_COLLECTIONS).unwrap();
        assert!(fixture.collections.iter().all(|c| c.serial_present));
        let reencoded = serde_json::to_string(&fixture.collections).unwrap();
        assert!(!reencoded.contains("serial_token"));
        assert!(!reencoded.contains("path"));
        // Paths in the captured file look like macOS registry IDs; ensure they
        // are not present in the serialized form we consume on CI.
        assert!(!reencoded.contains("DevSrvsID"));
    }
}
