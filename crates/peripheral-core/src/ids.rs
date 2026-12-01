//! USB identity and the per-model capability contract.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A USB vendor/product pair.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UsbId {
    pub vendor: u16,
    pub product: u16,
}

impl UsbId {
    pub const fn new(vendor: u16, product: u16) -> Self {
        Self { vendor, product }
    }
}

impl fmt::Display for UsbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}:{:04x}", self.vendor, self.product)
    }
}

/// SteelSeries Sensei 310 eSports Mouse.
pub const SENSEI_310: UsbId = UsbId::new(0x1038, 0x1722);
/// Corsair Gaming K95 RGB PLATINUM (original Platinum, not XT).
pub const K95_PLATINUM: UsbId = UsbId::new(0x1b1c, 0x1b2d);

/// A supported physical model.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Model {
    Sensei310,
    K95Platinum,
}

/// A named function the protocol layer can offer for a model.
///
/// This is the *protocol-supported* set, not a claim that the feature passed
/// physical acceptance. Release gating and the distinction between "fixture
/// passed", "Usb transfer completed" and "physically observed" live in the
/// release matrix and evidence files, not here.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    LogoRgb,
    WheelRgb,
    DpiPresets,
    ButtonRemap,
    StaticRgb,
    KeyLighting,
    LightEdge,
    GKeyBinding,
    OnboardSave,
    FirmwareQuery,
    HostKeyRemap,
}

impl Capability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::LogoRgb => "logo RGB",
            Self::WheelRgb => "wheel RGB",
            Self::DpiPresets => "sensor DPI presets",
            Self::ButtonRemap => "button remapping",
            Self::StaticRgb => "static keyboard RGB",
            Self::KeyLighting => "per-key lighting",
            Self::LightEdge => "LightEdge zones",
            Self::GKeyBinding => "G-key binding",
            Self::OnboardSave => "save to device memory",
            Self::FirmwareQuery => "firmware query",
            Self::HostKeyRemap => "host key remapping",
        }
    }
}

/// What role a HID collection plays for a model.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CollectionRole {
    Pointer,
    Keyboard,
    Vendor,
    Other,
}

impl CollectionRole {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
            Self::Keyboard => "keyboard",
            Self::Vendor => "vendor",
            Self::Other => "other",
        }
    }
}

/// A usage page/usage pair that identifies a collection role on a model.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CollectionHint {
    pub role: CollectionRole,
    pub usage_page: u16,
    pub usage: u16,
}

impl CollectionHint {
    pub const fn new(role: CollectionRole, usage_page: u16, usage: u16) -> Self {
        Self {
            role,
            usage_page,
            usage,
        }
    }
}

const SENSEI_310_HINTS: &[CollectionHint] = &[
    CollectionHint::new(CollectionRole::Pointer, 0x0001, 0x0002),
    CollectionHint::new(CollectionRole::Keyboard, 0x0001, 0x0006),
    CollectionHint::new(CollectionRole::Vendor, 0xffc0, 0x0001),
];

const K95_PLATINUM_HINTS: &[CollectionHint] = &[
    CollectionHint::new(CollectionRole::Keyboard, 0x0001, 0x0006),
    CollectionHint::new(CollectionRole::Vendor, 0xffc2, 0x0004),
];

const SENSEI_310_CAPABILITIES: &[Capability] = &[
    Capability::LogoRgb,
    Capability::WheelRgb,
    Capability::DpiPresets,
    Capability::ButtonRemap,
    Capability::OnboardSave,
    Capability::FirmwareQuery,
];

const K95_PLATINUM_CAPABILITIES: &[Capability] = &[
    Capability::StaticRgb,
    Capability::KeyLighting,
    Capability::LightEdge,
    Capability::GKeyBinding,
    Capability::OnboardSave,
    Capability::FirmwareQuery,
    Capability::HostKeyRemap,
];

impl Model {
    pub const ALL: [Model; 2] = [Model::Sensei310, Model::K95Platinum];

    pub fn from_usb(usb: UsbId) -> Option<Self> {
        match usb {
            SENSEI_310 => Some(Self::Sensei310),
            K95_PLATINUM => Some(Self::K95Platinum),
            _ => None,
        }
    }

    pub const fn usb_id(self) -> UsbId {
        match self {
            Self::Sensei310 => SENSEI_310,
            Self::K95Platinum => K95_PLATINUM,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Sensei310 => "SteelSeries Sensei 310",
            Self::K95Platinum => "Corsair K95 RGB Platinum",
        }
    }

    /// Stable short name used for profile directories and evidence files.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Sensei310 => "sensei-310",
            Self::K95Platinum => "k95-platinum",
        }
    }

    /// Collections the model is expected to expose, from measured macOS
    /// inventory. A collection outside this list is never used for control.
    pub const fn collections(self) -> &'static [CollectionHint] {
        match self {
            Self::Sensei310 => SENSEI_310_HINTS,
            Self::K95Platinum => K95_PLATINUM_HINTS,
        }
    }

    pub const fn capabilities(self) -> &'static [Capability] {
        match self {
            Self::Sensei310 => SENSEI_310_CAPABILITIES,
            Self::K95Platinum => K95_PLATINUM_CAPABILITIES,
        }
    }

    pub fn supports(self, capability: Capability) -> bool {
        self.capabilities().contains(&capability)
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_ids_match_the_measured_devices() {
        assert_eq!(Model::from_usb(SENSEI_310), Some(Model::Sensei310));
        assert_eq!(Model::from_usb(K95_PLATINUM), Some(Model::K95Platinum));
        assert_eq!(SENSEI_310.to_string(), "1038:1722");
        assert_eq!(K95_PLATINUM.to_string(), "1b1c:1b2d");
        assert_eq!(Model::from_usb(UsbId::new(0x1234, 0x5678)), None);
    }

    #[test]
    fn models_never_share_a_vendor_collection_usage() {
        let sensei_vendor = Model::Sensei310
            .collections()
            .iter()
            .find(|hint| hint.role == CollectionRole::Vendor)
            .copied()
            .unwrap();
        let k95_vendor = Model::K95Platinum
            .collections()
            .iter()
            .find(|hint| hint.role == CollectionRole::Vendor)
            .copied()
            .unwrap();
        assert_ne!(
            (sensei_vendor.usage_page, sensei_vendor.usage),
            (k95_vendor.usage_page, k95_vendor.usage)
        );
    }

    #[test]
    fn capability_sets_are_target_sets() {
        assert!(Model::Sensei310.supports(Capability::LogoRgb));
        assert!(!Model::Sensei310.supports(Capability::StaticRgb));
        assert!(Model::K95Platinum.supports(Capability::StaticRgb));
        assert!(!Model::K95Platinum.supports(Capability::DpiPresets));
    }
}
