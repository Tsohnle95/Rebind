//! macOS host-only key remapping (card 05), for the K95 and for any other
//! keyboard the user plugs in.
//!
//! Uses Apple's documented `UserKeyMapping` service property (TN2450) through
//! the installed `/usr/bin/hidutil`, matching the keyboard service by
//! vendor/product (and serial when the device publishes one). This is a *host*
//! mapping, not a firmware binding: it is lifetime-bound to the HID service
//! (reconnect, logout, reboot) and is recorded as such in the profile. Only
//! entries this app created are ever removed; unrelated mappings are preserved
//! and conflicts are refused.
//!
//! Ownership is recorded per device ([`OwnedDevice`]) so a mapping made for one
//! keyboard can never be removed while clearing another. The record lives in
//! the local `host-keymap.json`; it is never part of a portable profile.
//!
//! Not available on other platforms yet (cards 11/12); the module compiles to
//! a clear "unsupported" error there.

use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::store::{config_root, load_json_opt, write_json_atomic};

#[cfg(target_os = "macos")]
const HIDUTIL: &str = "/usr/bin/hidutil";

/// The K95's host-mapping target. Kept as a named constant because it is the
/// documented default device and the migration anchor for records written
/// before targets existed.
pub const K95_TARGET: HostTarget = HostTarget {
    vendor_id: 0x1b1c,
    product_id: 0x1b2d,
    serial: None,
};

/// Which HID services a host mapping applies to.
///
/// Matching is by vendor/product, and by serial when the device publishes one,
/// because a serial is what makes two identical keyboards distinguishable. A
/// device without vendor/product ids (the Mac's internal keyboard) cannot be
/// a target: hidutil would match by product string, and product strings are
/// never identity in this project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostTarget {
    pub vendor_id: u16,
    pub product_id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
}

impl HostTarget {
    pub fn new(vendor_id: u16, product_id: u16) -> Self {
        Self {
            vendor_id,
            product_id,
            serial: None,
        }
    }

    /// Add the unit serial when the device publishes one, so two identical
    /// keyboards do not share a mapping.
    pub fn with_serial(mut self, serial: Option<impl Into<String>>) -> Self {
        self.serial = serial.map(Into::into);
        self
    }

    /// The JSON `hidutil --matching` consumes.
    pub fn matching(&self) -> String {
        let mut object = serde_json::Map::new();
        object.insert("VendorID".into(), serde_json::json!(self.vendor_id));
        object.insert("ProductID".into(), serde_json::json!(self.product_id));
        if let Some(serial) = &self.serial {
            object.insert("SerialNumber".into(), serde_json::json!(serial));
        }
        serde_json::Value::Object(object).to_string()
    }

    /// Stable local key for the ownership record. Not the serial itself, so the
    /// record stays non-reversible if it is ever copied into a bug report.
    pub fn key(&self) -> String {
        let seed = format!(
            "{:04x}:{:04x}|{}",
            self.vendor_id,
            self.product_id,
            self.serial.as_deref().unwrap_or("")
        );
        format!(
            "host#{}",
            peripheral_core::util::fingerprint(seed.as_bytes(), 10)
        )
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyMapping {
    pub src: u64,
    pub dst: u64,
}

impl KeyMapping {
    pub const fn new(src_usage: u32, dst_usage: u32) -> Self {
        Self {
            src: 0x0000_0007_0000_0000 | src_usage as u64,
            dst: 0x0000_0007_0000_0000 | dst_usage as u64,
        }
    }

    pub fn src_usage(&self) -> u32 {
        (self.src & 0xffff_ffff) as u32
    }

    pub fn dst_usage(&self) -> u32 {
        (self.dst & 0xffff_ffff) as u32
    }
}

/// Mappings this app created, recorded per device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedMappings {
    #[serde(default)]
    pub schema: u32,
    #[serde(default)]
    pub devices: Vec<OwnedDevice>,
    /// Schema-1 records kept this list; read once during migration and never
    /// written again.
    #[serde(default, rename = "mappings", skip_serializing)]
    pub legacy_mappings: Vec<KeyMapping>,
}

impl OwnedMappings {
    fn empty() -> Self {
        Self {
            schema: OWNED_SCHEMA,
            devices: Vec::new(),
            legacy_mappings: Vec::new(),
        }
    }

    fn device(&self, target: &HostTarget) -> Option<&OwnedDevice> {
        self.devices
            .iter()
            .find(|device| same_target(&device.target, target))
    }

    fn device_mut(&mut self, target: &HostTarget) -> Option<&mut OwnedDevice> {
        self.devices
            .iter_mut()
            .find(|device| same_target(&device.target, target))
    }

    /// Schema 1 recorded a flat list because only one keyboard was supported.
    /// Attribute those entries to the K95, the only key they could have come
    /// from, so restore still works after an upgrade.
    fn migrate(&mut self) {
        if self.devices.is_empty() && !self.legacy_mappings.is_empty() {
            self.devices.push(OwnedDevice {
                target: K95_TARGET,
                mappings: std::mem::take(&mut self.legacy_mappings),
            });
        } else {
            self.legacy_mappings.clear();
        }
        self.schema = OWNED_SCHEMA;
    }
}

/// One device's owned entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedDevice {
    pub target: HostTarget,
    #[serde(default)]
    pub mappings: Vec<KeyMapping>,
}

pub const OWNED_SCHEMA: u32 = 2;

/// Two targets are the same when they match the same services.
pub fn same_target(a: &HostTarget, b: &HostTarget) -> bool {
    a.vendor_id == b.vendor_id && a.product_id == b.product_id && a.serial == b.serial
}

fn owned_path() -> PathBuf {
    config_root().join("host-keymap.json")
}

pub fn load_owned() -> Result<OwnedMappings, String> {
    match load_json_opt::<OwnedMappings>(&owned_path()) {
        Ok(Some(mut owned)) => {
            owned.migrate();
            Ok(owned)
        }
        Ok(None) => Ok(OwnedMappings::empty()),
        Err(error) => Err(format!(
            "reading {}: {error}; not touching the system mapping because ownership is unknown",
            owned_path().display()
        )),
    }
}

fn save_owned(owned: &OwnedMappings) -> Result<(), String> {
    let mut owned = owned.clone();
    owned.legacy_mappings.clear();
    write_json_atomic(&owned_path(), &owned)
        .map_err(|error| format!("writing {}: {error}", owned_path().display()))
}

fn same_mapping(a: &KeyMapping, b: &KeyMapping) -> bool {
    a.src_usage() == b.src_usage() && a.dst_usage() == b.dst_usage()
}

#[cfg(target_os = "macos")]
pub fn read_for(target: &HostTarget) -> Result<Vec<KeyMapping>, String> {
    let output = Command::new(HIDUTIL)
        .args([
            "property",
            "--matching",
            &target.matching(),
            "--get",
            "UserKeyMapping",
        ])
        .output()
        .map_err(|error| format!("running hidutil: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "hidutil --get failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_hidutil_get(&text))
}

#[cfg(not(target_os = "macos"))]
pub fn read_for(_target: &HostTarget) -> Result<Vec<KeyMapping>, String> {
    Err("host key remapping is implemented for macOS only".into())
}

#[cfg(target_os = "macos")]
pub fn write_for(target: &HostTarget, mappings: &[KeyMapping]) -> Result<(), String> {
    let entries: Vec<String> = mappings
        .iter()
        .map(|mapping| {
            format!(
                r#"{{"HIDKeyboardModifierMappingSrc":{},"HIDKeyboardModifierMappingDst":{}}}"#,
                mapping.src, mapping.dst
            )
        })
        .collect();
    let json = format!(r#"{{"UserKeyMapping":[{}]}}"#, entries.join(","));
    let output = Command::new(HIDUTIL)
        .args(["property", "--matching", &target.matching(), "--set", &json])
        .output()
        .map_err(|error| format!("running hidutil: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "hidutil --set failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn write_for(_target: &HostTarget, _mappings: &[KeyMapping]) -> Result<(), String> {
    Err("host key remapping is implemented for macOS only".into())
}

/// Parse `hidutil property --get UserKeyMapping` output. The command prints a
/// table whose values may be `(null)` or a dictionary with
/// `HIDKeyboardModifierMappingSrc` / `...Dst` entries. Pairs are emitted in
/// the order printed.
pub fn parse_hidutil_get(text: &str) -> Vec<KeyMapping> {
    let mut srcs: Vec<u64> = Vec::new();
    let mut dsts: Vec<u64> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().trim_end_matches(';').trim();
        let parsed = match value.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16).ok(),
            None => value.parse::<u64>().ok(),
        };
        match key {
            "HIDKeyboardModifierMappingSrc" => {
                if let Some(value) = parsed {
                    srcs.push(value);
                }
            }
            "HIDKeyboardModifierMappingDst" => {
                if let Some(value) = parsed {
                    dsts.push(value);
                }
            }
            _ => {}
        }
    }
    srcs.into_iter()
        .zip(dsts)
        .map(|(src, dst)| KeyMapping { src, dst })
        .collect()
}

/// Merge this app's new mappings into the current set, preserving every
/// unrelated entry and refusing to shadow a conflicting one.
pub fn merge_apply(
    current: &[KeyMapping],
    owned: &[KeyMapping],
    new: &[KeyMapping],
) -> Result<Vec<KeyMapping>, String> {
    let mut remaining: Vec<KeyMapping> = current
        .iter()
        .filter(|mapping| !owned.contains(mapping))
        .copied()
        .collect();
    for mapping in new {
        if let Some(existing) = remaining
            .iter()
            .find(|existing| existing.src == mapping.src)
        {
            return Err(format!(
                "usage {:#x} is already mapped to {:#x} by something this app does not own",
                mapping.src_usage(),
                existing.dst_usage()
            ));
        }
    }
    remaining.extend_from_slice(new);
    Ok(remaining)
}

/// Remove only entries this app owns, keeping everything else.
pub fn merge_restore(current: &[KeyMapping], owned: &[KeyMapping]) -> Vec<KeyMapping> {
    current
        .iter()
        .filter(|mapping| !owned.iter().any(|owned| same_mapping(owned, mapping)))
        .copied()
        .collect()
}

/// Apply new mappings to `target` and record ownership. Returns the full set
/// now active on that device.
pub fn apply_for(target: &HostTarget, new: &[KeyMapping]) -> Result<Vec<KeyMapping>, String> {
    let mut owned = load_owned()?;
    let current = read_for(target)?;
    let previously_owned = owned
        .device(target)
        .map(|device| device.mappings.clone())
        .unwrap_or_default();
    let merged = merge_apply(&current, &previously_owned, new)?;
    write_for(target, &merged)?;

    // hidutil canonicalises keyboard-page usages (for example 0x700000004 is
    // reported back as 4), so ownership must be recorded in the form the system
    // actually reports, otherwise restore can never match it.
    let canonical = match read_for(target) {
        Ok(canonical) => canonical,
        Err(error) => {
            // Never leave a mapping behind that we cannot attribute and remove.
            let _ = write_for(target, &current);
            return Err(format!(
                "{error}; the mapping was rolled back because it could not be verified"
            ));
        }
    };
    let owned_now: Vec<KeyMapping> = new
        .iter()
        .filter_map(|wanted| {
            canonical
                .iter()
                .find(|actual| same_mapping(actual, wanted))
                .copied()
        })
        .collect();
    let entry = OwnedDevice {
        target: target.clone(),
        mappings: owned_now,
    };
    match owned.device_mut(target) {
        Some(device) => *device = entry,
        None => owned.devices.push(entry),
    }
    if let Err(error) = save_owned(&owned) {
        // Never leave a mapping behind that we cannot attribute and remove.
        let _ = write_for(target, &current);
        return Err(format!(
            "{error}; the mapping was rolled back because ownership could not be recorded"
        ));
    }
    Ok(canonical)
}

/// Current target for a source usage, if any.
#[cfg(target_os = "macos")]
pub fn mapping_for_source(
    target: &HostTarget,
    src_usage: u32,
) -> Result<Option<KeyMapping>, String> {
    Ok(read_for(target)?
        .into_iter()
        .find(|mapping| mapping.src_usage() == src_usage))
}

#[cfg(not(target_os = "macos"))]
pub fn mapping_for_source(
    _target: &HostTarget,
    _src_usage: u32,
) -> Result<Option<KeyMapping>, String> {
    Err("host key remapping is implemented for macOS only".into())
}

/// Remove only this app's mapping(s) on `target` whose source is `src_usage`.
#[cfg(target_os = "macos")]
pub fn remove_source_for(target: &HostTarget, src_usage: u32) -> Result<bool, String> {
    let mut owned = load_owned()?;
    let doomed: Vec<KeyMapping> = owned
        .device(target)
        .map(|device| {
            device
                .mappings
                .iter()
                .copied()
                .filter(|mapping| mapping.src_usage() == src_usage)
                .collect()
        })
        .unwrap_or_default();
    if doomed.is_empty() {
        return Ok(false);
    }
    let current = read_for(target)?;
    let remaining: Vec<KeyMapping> = current
        .iter()
        .filter(|mapping| !doomed.iter().any(|doomed| same_mapping(doomed, mapping)))
        .copied()
        .collect();
    write_for(target, &remaining)?;
    if let Some(device) = owned.device_mut(target) {
        device
            .mappings
            .retain(|mapping| mapping.src_usage() != src_usage);
        if device.mappings.is_empty() {
            owned
                .devices
                .retain(|entry| !same_target(&entry.target, target));
        }
    }
    save_owned(&owned)?;
    Ok(true)
}

#[cfg(not(target_os = "macos"))]
pub fn remove_source_for(_target: &HostTarget, _src_usage: u32) -> Result<bool, String> {
    Err("host key remapping is implemented for macOS only".into())
}

/// Remove every mapping this app created on `target`, leaving other devices and
/// foreign entries alone. Returns how many entries were removed.
#[cfg(target_os = "macos")]
pub fn restore_for(target: &HostTarget) -> Result<usize, String> {
    let mut owned = load_owned()?;
    let Some(device) = owned.device(target).cloned() else {
        return Ok(0);
    };
    let current = read_for(target)?;
    let remaining = merge_restore(&current, &device.mappings);
    let removed = current.len().saturating_sub(remaining.len());
    if removed > 0 {
        write_for(target, &remaining)?;
    }
    owned
        .devices
        .retain(|entry| !same_target(&entry.target, target));
    save_owned(&owned)?;
    Ok(removed)
}

#[cfg(not(target_os = "macos"))]
pub fn restore_for(_target: &HostTarget) -> Result<usize, String> {
    Err("host key remapping is implemented for macOS only".into())
}

/// Remove every mapping this app created, on every device it wrote to.
/// Returns how many were removed.
pub fn restore() -> Result<usize, String> {
    let owned = load_owned()?;
    if owned.devices.is_empty() {
        return Ok(0);
    }
    let mut removed = 0usize;
    for device in &owned.devices {
        let current = read_for(&device.target)?;
        let remaining = merge_restore(&current, &device.mappings);
        if remaining.len() != current.len() {
            write_for(&device.target, &remaining)?;
            removed += current.len() - remaining.len();
        }
    }
    save_owned(&OwnedMappings::empty())?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mapping_encodes_usage_into_the_hid_usage_space() {
        let mapping = KeyMapping::new(0x04, 0x05);
        assert_eq!(mapping.src, 0x7_0000_0004);
        assert_eq!(mapping.dst, 0x7_0000_0005);
        assert_eq!(mapping.src_usage(), 0x04);
        assert_eq!(mapping.dst_usage(), 0x05);
    }

    #[test]
    fn parses_decimal_canonical_output() {
        let text = "RegistryID  Key                   Value
                    1000b2fc9   UserKeyMapping         (\n                    {\n                    HIDKeyboardModifierMappingDst = 5;\n                    HIDKeyboardModifierMappingSrc = 4;\n                    }\n                    )\n";
        let mappings = parse_hidutil_get(text);
        assert_eq!(mappings.len(), 1);
        assert_eq!(mappings[0].src_usage(), 4);
        assert_eq!(mappings[0].dst_usage(), 5);
    }

    #[test]
    fn canonical_and_full_encodings_compare_by_usage() {
        let canonical = KeyMapping { src: 4, dst: 5 };
        let intended = KeyMapping::new(0x04, 0x05);
        assert!(same_mapping(&canonical, &intended));
        assert_eq!(
            merge_restore(&[canonical, KeyMapping { src: 9, dst: 9 }], &[intended]),
            vec![KeyMapping { src: 9, dst: 9 }]
        );
    }

    #[test]
    fn parses_null_and_populated_hidutil_output() {
        let empty =
            "RegistryID  Key                   Value\n1000b2fc9   UserKeyMapping   (null)\n";
        assert!(parse_hidutil_get(empty).is_empty());

        let text = "RegistryID  Key                   Value\n\
                    1000b2fc9   UserKeyMapping         {\n\
                    HIDKeyboardModifierMappingDst = 0x700000005;\n\
                    HIDKeyboardModifierMappingSrc = 0x700000004;\n\
                    }\n";
        let mappings = parse_hidutil_get(text);
        assert_eq!(
            mappings,
            vec![KeyMapping {
                src: 0x700000004,
                dst: 0x700000005
            }]
        );
    }

    #[test]
    fn merge_preserves_unrelated_entries_and_adds_new_ones() {
        let unrelated = KeyMapping::new(0x0d, 0x0e);
        let ours_old = KeyMapping::new(0x04, 0x05);
        let ours_new = KeyMapping::new(0x04, 0x06);
        let merged = merge_apply(&[unrelated, ours_old], &[ours_old], &[ours_new]).unwrap();
        assert!(merged.contains(&unrelated));
        assert!(merged.contains(&ours_new));
        assert!(!merged.contains(&ours_old));
    }

    #[test]
    fn merge_refuses_to_shadow_a_foreign_mapping() {
        let foreign = KeyMapping::new(0x04, 0x07);
        let new = KeyMapping::new(0x04, 0x08);
        assert!(merge_apply(&[foreign], &[], &[new]).is_err());
    }

    #[test]
    fn restore_removes_only_owned_entries() {
        let foreign = KeyMapping::new(0x0d, 0x0e);
        let ours = KeyMapping::new(0x04, 0x05);
        let remaining = merge_restore(&[foreign, ours], &[ours]);
        assert_eq!(remaining, vec![foreign]);
    }

    #[test]
    fn matching_json_names_vendor_product_and_optional_serial() {
        let plain = HostTarget::new(0x1b1c, 0x1b2d);
        let value: serde_json::Value = serde_json::from_str(&plain.matching()).unwrap();
        assert_eq!(value["VendorID"], 6940);
        assert_eq!(value["ProductID"], 6957);
        assert!(value.get("SerialNumber").is_none());

        let unit = plain.clone().with_serial(Some("ABC123"));
        let value: serde_json::Value = serde_json::from_str(&unit.matching()).unwrap();
        assert_eq!(value["SerialNumber"], "ABC123");
        assert!(
            !unit.key().contains("ABC123"),
            "the ownership key must not leak the serial"
        );
    }

    #[test]
    fn schema_one_ownership_migrates_to_the_k95() {
        let legacy = r#"{"schema":1,"mappings":[{"src":4,"dst":5}]}"#;
        let mut owned: OwnedMappings = serde_json::from_str(legacy).unwrap();
        owned.migrate();
        assert_eq!(owned.schema, OWNED_SCHEMA);
        assert_eq!(owned.devices.len(), 1);
        assert_eq!(owned.devices[0].target, K95_TARGET);
        assert_eq!(
            owned.devices[0].mappings,
            vec![KeyMapping { src: 4, dst: 5 }]
        );
        assert!(
            owned.legacy_mappings.is_empty(),
            "migration moves the list instead of copying it"
        );
    }

    #[test]
    fn a_schema_two_record_migrates_without_touching_its_devices() {
        let mut owned = OwnedMappings::empty();
        let target = HostTarget::new(0x1038, 0x1722);
        owned.devices.push(OwnedDevice {
            target: target.clone(),
            mappings: vec![KeyMapping { src: 4, dst: 5 }],
        });
        owned.migrate();
        assert_eq!(owned.devices.len(), 1);
        assert_eq!(owned.devices[0].target, target);
    }

    #[test]
    fn ownership_is_recorded_per_device() {
        let mut owned = OwnedMappings::empty();
        let mouse = HostTarget::new(0x1038, 0x1722);
        let keyboard = HostTarget::new(0x1b1c, 0x1b2d);
        owned.devices.push(OwnedDevice {
            target: mouse.clone(),
            mappings: vec![KeyMapping { src: 4, dst: 5 }],
        });
        owned.devices.push(OwnedDevice {
            target: keyboard.clone(),
            mappings: vec![KeyMapping { src: 6, dst: 7 }],
        });
        assert_eq!(owned.device(&mouse).unwrap().mappings.len(), 1);
        assert_eq!(owned.device(&keyboard).unwrap().mappings.len(), 1);
        assert!(owned.device(&HostTarget::new(0x046d, 0xc52b)).is_none());
    }

    #[test]
    fn two_units_of_one_model_are_different_targets_when_the_serial_differs() {
        let plain = HostTarget::new(0x1b1c, 0x1b2d);
        let unit = plain.clone().with_serial(Some("ABC"));
        assert!(!same_target(&plain, &unit));
        assert_ne!(plain.key(), unit.key());
        assert_eq!(plain.key(), HostTarget::new(0x1b1c, 0x1b2d).key());
    }

    #[test]
    fn owned_mappings_serialize_without_the_legacy_list() {
        let mut owned = OwnedMappings::empty();
        owned.devices.push(OwnedDevice {
            target: K95_TARGET,
            mappings: vec![KeyMapping { src: 4, dst: 5 }],
        });
        let value: serde_json::Value = serde_json::to_value(&owned).unwrap();
        assert!(value["devices"].is_array());
        assert!(
            value.get("mappings").is_none(),
            "the schema-1 flat list is never written back"
        );
    }
}
