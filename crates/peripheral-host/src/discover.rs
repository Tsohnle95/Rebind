//! Read-only device discovery.
//!
//! [`collect`] asks HIDAPI for every HID collection, enriches each row with the
//! IORegistry metadata HIDAPI does not expose (transport, built-in, physical
//! port), and stores only metadata: no device is opened, no report is sent.
//! [`classify`] is pure and turns that list into one row per physical supported
//! device plus one row per other input device the user actually has.
//!
//! Identity rules (plan contract "One physical device, one row"):
//! * a supported model is matched by VID:PID only;
//! * collections are assigned roles from the model's measured usage page/usage
//!   pairs, never from a guessed product string;
//! * host-local open paths stay out of serialized fixtures and portable
//!   profiles;
//! * identical devices without a serial are grouped together and marked
//!   ambiguous so the owner must choose a target before anything is written;
//! * everything else that looks like a pointer or keyboard is a first-class
//!   read-only row, so the app can say what is attached instead of counting it.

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

/// How the device reaches the machine. Derived from the OS transport, never
/// from a product string.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transport {
    Usb,
    Bluetooth,
    /// Internal transport (FIFO/SPI/I2C) — the machine's own keyboard/trackpad.
    Internal,
    #[default]
    Unknown,
}

impl Transport {
    /// Classify a raw IOKit transport string, falling back to HIDAPI's bus name.
    pub fn from_raw(raw: Option<&str>, bus: &str) -> Self {
        let text = raw
            .filter(|value| !value.is_empty())
            .unwrap_or(bus)
            .to_ascii_lowercase();
        if text.contains("bluetooth") {
            Self::Bluetooth
        } else if text == "usb" {
            Self::Usb
        } else if matches!(text.as_str(), "fifo" | "spi" | "i2c" | "spu" | "serial") {
            Self::Internal
        } else {
            Self::Unknown
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::Bluetooth => "Bluetooth",
            Self::Internal => "Built-in",
            Self::Unknown => "Unknown",
        }
    }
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
    /// Connection type, from IORegistry metadata when available.
    #[serde(default)]
    pub transport: Transport,
    /// The OS marks this collection as part of the machine itself.
    #[serde(default)]
    pub built_in: bool,
    /// Physical port/path id: the grouping key for "one physical device".
    #[serde(default)]
    pub location: Option<u32>,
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

/// Collect every HID collection visible to the OS, enriched with the IORegistry
/// metadata HIDAPI does not expose. Read-only: nothing is opened.
pub fn collect() -> Result<Vec<RawCollection>, DiscoverError> {
    let devices = crate::hid::enumerate_devices()?;
    Ok(devices
        .iter()
        .map(|info| {
            // hidapi's macOS backend always publishes a string, using the empty
            // one when the device has no `SerialNumber` property. An empty
            // serial is not a serial: treat it as absent so identity cannot
            // become a hash of nothing.
            let serial = info.serial_number().filter(|value| !value.is_empty());
            let path = info.path().to_string_lossy().into_owned();
            let meta = crate::hid::device_meta(&path);
            let bus = format!("{:?}", info.bus_type());
            RawCollection {
                vendor_id: info.vendor_id(),
                product_id: info.product_id(),
                product: info.product_string().map(str::to_owned),
                manufacturer: info.manufacturer_string().map(str::to_owned),
                release_number: info.release_number(),
                usage_page: info.usage_page(),
                usage: info.usage(),
                interface_number: info.interface_number(),
                transport: Transport::from_raw(meta.transport.as_deref(), &bus),
                built_in: meta.built_in,
                location: meta.location,
                bus,
                serial_present: serial.is_some(),
                serial_token: serial.map(|value| format!("s{}", fingerprint(value.as_bytes(), 10))),
                path,
            }
        })
        .collect())
}

/// Role of a collection on a device we have no measured model for. Vendor pages
/// are the reserved `0xff00..=0xffff` range, which is how every vendor control
/// collection (Sensei `0xffc0`, K95 `0xffc2`, …) identifies itself.
pub fn generic_role(usage_page: u16, usage: u16) -> CollectionRole {
    match (usage_page, usage) {
        (0x0001, 0x0001 | 0x0002) => CollectionRole::Pointer,
        (0x0001, 0x0006) => CollectionRole::Keyboard,
        (page, _) if page >= 0xff00 => CollectionRole::Vendor,
        _ => CollectionRole::Other,
    }
}

/// Whether a device is plausibly something the user types on or points with.
/// Housekeeping services (power sensors, ambient light, gyros, monitor
/// backlights) live on vendor pages and must not be listed as hardware.
fn is_input_device(collections: &[&RawCollection]) -> bool {
    collections
        .iter()
        .any(|collection| matches!(collection.usage_page, 0x0001 | 0x000c))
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
    /// Connection type as the OS reports it.
    #[serde(default)]
    pub transport: Transport,
    /// Part of the machine itself rather than a plugged-in peripheral.
    #[serde(default)]
    pub built_in: bool,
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
pub struct OtherDevice {
    /// `None` for devices that publish no VID/PID. The Apple internal
    /// keyboard/trackpad is one: on Apple Silicon it exposes neither.
    pub usb_id: Option<UsbId>,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    pub transport: Transport,
    pub built_in: bool,
    /// Stable local identity for selection memory and evidence. Never
    /// reversible to a serial number or a path.
    pub identity: String,
    /// This build can offer host-side key rebinding for it: it looks like a
    /// keyboard and hidutil can match it by vendor/product (and serial).
    pub can_bind_keys: bool,
    pub collections: Vec<CollectionView>,
}

impl OtherDevice {
    pub fn label(&self) -> String {
        match (&self.product, self.usb_id) {
            (Some(product), Some(usb)) => format!("{product} [{usb}]"),
            (Some(product), None) => product.clone(),
            (None, Some(usb)) => usb.to_string(),
            (None, None) => "Unknown input device".to_string(),
        }
    }

    pub fn has_role(&self, role: CollectionRole) -> bool {
        self.collections
            .iter()
            .any(|collection| collection.role == role)
    }

    pub fn is_keyboard(&self) -> bool {
        self.has_role(CollectionRole::Keyboard)
    }

    pub fn is_pointer(&self) -> bool {
        self.has_role(CollectionRole::Pointer)
    }

    /// "Keyboard · USB" style summary for the window.
    pub fn summary(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.is_keyboard() {
            parts.push("keyboard");
        }
        if self.is_pointer() {
            parts.push("pointer");
        }
        if parts.is_empty() {
            parts.push("input");
        }
        parts.push(self.transport.label());
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    pub devices: Vec<DeviceRow>,
    /// Other pointer/keyboard hardware the user has, read-only by construction:
    /// no writer in this build accepts one.
    #[serde(default)]
    pub others: Vec<OtherDevice>,
}

impl Inventory {
    pub fn device(&self, model: Model) -> Option<&DeviceRow> {
        self.devices.iter().find(|row| row.model == model)
    }

    pub fn other(&self, identity: &str) -> Option<&OtherDevice> {
        self.others.iter().find(|row| row.identity == identity)
    }
}

/// Grouping key for hardware this build has no codec for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum OtherKey {
    /// A physical port id groups every collection of one device, so a mouse's
    /// pointer and macro-keyboard collections stay one row.
    Located(Transport, u32),
    /// No port id from the OS (other platforms today): fall back to the
    /// model-level identity rather than inventing per-collection devices.
    Unlocated(u16, u16, Option<String>),
}

fn other_key(collection: &RawCollection) -> OtherKey {
    match collection.location {
        Some(location) => OtherKey::Located(collection.transport, location),
        None => OtherKey::Unlocated(
            collection.vendor_id,
            collection.product_id,
            collection.product.clone(),
        ),
    }
}

fn first_non_unknown_transport(collections: &[&RawCollection]) -> Transport {
    collections
        .iter()
        .map(|collection| collection.transport)
        .find(|transport| *transport != Transport::Unknown)
        .unwrap_or(Transport::Unknown)
}

/// Pure classification of a collected list.
///
/// Supported models keep their per-model rules: two identical units with the
/// same (or missing) serial collapse into one ambiguity the owner must resolve.
/// Every other pointer/keyboard becomes one row per physical device, keyed by
/// the OS port id so the row survives re-enumeration and can be selected.
pub fn classify(raw: &[RawCollection]) -> Inventory {
    let mut supported: BTreeMap<(u16, u16, Option<String>), Vec<&RawCollection>> = BTreeMap::new();
    let mut others: BTreeMap<OtherKey, Vec<&RawCollection>> = BTreeMap::new();

    for collection in raw {
        let usb = collection.usb_id();
        if Model::from_usb(usb).is_some() {
            let key = (usb.vendor, usb.product, collection.serial_token.clone());
            supported.entry(key).or_default().push(collection);
        } else {
            others
                .entry(other_key(collection))
                .or_default()
                .push(collection);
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
            transport: first_non_unknown_transport(&collections),
            built_in: collections.iter().any(|collection| collection.built_in),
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

    let mut other_rows: Vec<OtherDevice> = others
        .into_iter()
        .filter(|(_, collections)| is_input_device(collections))
        .map(|(_, collections)| {
            let published = collections
                .iter()
                .any(|collection| collection.vendor_id != 0 || collection.product_id != 0);
            let usb_id = published.then(|| collections[0].usb_id());
            let product = collections
                .iter()
                .find_map(|collection| collection.product.clone())
                .filter(|product| !product.is_empty());
            let manufacturer = collections
                .iter()
                .find_map(|collection| collection.manufacturer.clone())
                .filter(|name| !name.is_empty());
            let transport = first_non_unknown_transport(&collections);
            let built_in = collections.iter().any(|collection| collection.built_in);
            let mut views: Vec<CollectionView> = collections
                .iter()
                .map(|raw| CollectionView {
                    role: generic_role(raw.usage_page, raw.usage),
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
            views.dedup_by_key(|view| (view.usage_page, view.usage, view.interface_number));

            let can_bind_keys = usb_id.is_some()
                && views
                    .iter()
                    .any(|view| view.role == CollectionRole::Keyboard);
            let prefix = match usb_id {
                Some(usb) => usb.to_string(),
                None => "builtin".to_string(),
            };
            let seed = format!(
                "{prefix}|{product:?}|{manufacturer:?}|{:?}|{:?}",
                collections[0].location, collections[0].transport
            );
            let identity = format!("{prefix}#{}", fingerprint(seed.as_bytes(), 10));

            OtherDevice {
                usb_id,
                product,
                manufacturer,
                transport,
                built_in,
                identity,
                can_bind_keys,
                collections: views,
            }
        })
        .collect();

    // External hardware first, then the machine's own; alphabetical inside.
    other_rows.sort_by_key(|device| (device.built_in, device.label()));

    Inventory {
        devices,
        others: other_rows,
    }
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
        collection_on(vendor, product, usage_page, usage, serial, 0x1000)
    }

    fn collection_on(
        vendor: u16,
        product: u16,
        usage_page: u16,
        usage: u16,
        serial: Option<&str>,
        location: u32,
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
            transport: Transport::Usb,
            built_in: false,
            location: Some(location),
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
        assert_eq!(inventory.others.len(), 1);
        assert_eq!(inventory.others[0].usb_id, Some(UsbId::new(0x046d, 0xc52b)));
        assert!(inventory.others[0].can_bind_keys);
        assert_eq!(inventory.others[0].transport, Transport::Usb);
    }

    #[test]
    fn an_empty_serial_is_absence_not_presence() {
        // hidapi's macOS backend publishes "" when the device has no serial.
        // collect() must not turn that into a token, so a fixture with no token
        // identifies as unidentified rather than hashing nothing.
        let raw = sensei(None);
        let inventory = classify(&raw);
        let mouse = inventory.device(Model::Sensei310).unwrap();
        assert!(!mouse.serial_present);
        assert_eq!(mouse.identity, "sensei-310#unidentified");
    }

    #[test]
    fn a_mouse_keyboard_collection_pair_is_one_other_device() {
        // A gaming mouse exposes 1/6 as well as 1/2 on the same port.
        let raw = vec![
            collection_on(0x046d, 0xc52b, 0x0001, 0x0006, None, 0x2100),
            collection_on(0x046d, 0xc52b, 0x0001, 0x0002, None, 0x2100),
        ];
        let inventory = classify(&raw);
        assert_eq!(inventory.others.len(), 1);
        let device = &inventory.others[0];
        assert!(device.is_keyboard() && device.is_pointer());
        assert!(device.can_bind_keys, "a keyboard collection is bindable");
    }

    #[test]
    fn two_identical_keyboards_on_different_ports_stay_separate() {
        let raw = vec![
            collection_on(0x046d, 0xc52b, 0x0001, 0x0006, None, 0x2100),
            collection_on(0x046d, 0xc52b, 0x0001, 0x0006, None, 0x2200),
        ];
        let inventory = classify(&raw);
        assert_eq!(inventory.others.len(), 2);
        assert_ne!(inventory.others[0].identity, inventory.others[1].identity);
    }

    #[test]
    fn housekeeping_services_are_not_listed_as_devices() {
        let raw = vec![
            collection(0x0000, 0x0000, 0xff00, 0x0003, None),
            collection(0x05ac, 0x8104, 0xff00, 0x0009, None),
        ];
        let inventory = classify(&raw);
        assert!(inventory.others.is_empty());
    }

    #[test]
    fn a_built_in_keyboard_is_listed_without_vid_pid() {
        let mut raw = vec![
            collection(0x0000, 0x0000, 0x0001, 0x0006, None),
            collection(0x0000, 0x0000, 0x0001, 0x0002, None),
        ];
        for collection in &mut raw {
            collection.transport = Transport::Internal;
            collection.built_in = true;
        }
        let inventory = classify(&raw);
        assert_eq!(inventory.others.len(), 1);
        let device = &inventory.others[0];
        assert!(device.built_in);
        assert_eq!(device.usb_id, None);
        assert!(device.is_keyboard() && device.is_pointer());
        assert!(
            !device.can_bind_keys,
            "hidutil cannot match a device that publishes no vendor/product"
        );
    }

    #[test]
    fn transport_falls_back_to_the_hidapi_bus_name() {
        assert_eq!(Transport::from_raw(None, "Usb"), Transport::Usb);
        assert_eq!(Transport::from_raw(None, "Bluetooth"), Transport::Bluetooth);
        assert_eq!(
            Transport::from_raw(Some("BluetoothLowEnergy"), "Usb"),
            Transport::Bluetooth
        );
        assert_eq!(
            Transport::from_raw(Some("FIFO"), "Unknown"),
            Transport::Internal
        );
        assert_eq!(Transport::from_raw(Some(""), "Unknown"), Transport::Unknown);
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
    fn captured_fixture_records_serial_absence_as_absence() {
        // The captured machine really does have one device with a serial (the
        // K95) and one without (the Sensei). Recording absence as presence was
        // the bug that made every serial-less device share one identity token.
        let fixture: Fixture = serde_json::from_str(MAC_COLLECTIONS).unwrap();
        let sensei: Vec<&RawCollection> = fixture
            .collections
            .iter()
            .filter(|c| c.vendor_id == 0x1038)
            .collect();
        assert!(!sensei.is_empty());
        assert!(sensei.iter().all(|c| !c.serial_present));
        assert!(sensei.iter().all(|c| c.transport == Transport::Usb));

        let k95: Vec<&RawCollection> = fixture
            .collections
            .iter()
            .filter(|c| c.vendor_id == 0x1b1c)
            .collect();
        assert!(k95.iter().all(|c| c.serial_present));

        let internal: Vec<&RawCollection> = fixture
            .collections
            .iter()
            .filter(|c| c.product.as_deref() == Some("Apple Internal Keyboard / Trackpad"))
            .collect();
        assert!(!internal.is_empty());
        assert!(
            internal
                .iter()
                .all(|c| c.built_in && c.transport == Transport::Internal),
            "the machine's own keyboard is built in and uses the internal transport"
        );
        assert!(
            internal.iter().all(|c| !c.serial_present),
            "the internal keyboard publishes no serial"
        );
        assert!(
            fixture
                .collections
                .iter()
                .any(|c| c.vendor_id == 0 && c.built_in),
            "the Apple internal keyboard/trackpad publishes no vendor id at all"
        );
    }

    #[test]
    fn captured_fixture_never_serializes_serials_or_paths() {
        let fixture: Fixture = serde_json::from_str(MAC_COLLECTIONS).unwrap();
        let reencoded = serde_json::to_string(&fixture.collections).unwrap();
        assert!(!reencoded.contains("serial_token"));
        assert!(!reencoded.contains("path"));
        // Paths in the captured file look like macOS registry IDs; ensure they
        // are not present in the serialized form we consume on CI.
        assert!(!reencoded.contains("DevSrvsID"));
    }
}
