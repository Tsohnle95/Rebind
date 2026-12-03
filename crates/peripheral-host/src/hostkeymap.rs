//! macOS host-only key remapping for the K95's ordinary keys (card 05).
//!
//! Uses Apple's documented `UserKeyMapping` service property (TN2450) through
//! the installed `/usr/bin/hidutil`, matching the exact keyboard service by
//! vendor/product ID. This is a *host* mapping, not a firmware binding: it is
//! lifetime-bound to the HID service (reconnect, logout, reboot) and is
//! recorded as such in the profile. Only entries this app created are ever
//! removed; unrelated mappings are preserved and conflicts are refused.
//!
//! Not available on other platforms yet (cards 11/12); the module compiles to
//! a clear "unsupported" error there.

use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::store::{config_root, load_json_opt, write_json_atomic};

#[cfg(target_os = "macos")]
pub const MATCHING: &str = r#"{"VendorID":0x1b1c,"ProductID":0x1b2d}"#;
#[cfg(target_os = "macos")]
const HIDUTIL: &str = "/usr/bin/hidutil";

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedMappings {
    #[serde(default)]
    pub schema: u32,
    #[serde(default)]
    pub mappings: Vec<KeyMapping>,
}

fn owned_path() -> PathBuf {
    config_root().join("host-keymap.json")
}

pub fn load_owned() -> Result<OwnedMappings, String> {
    match load_json_opt::<OwnedMappings>(&owned_path()) {
        Ok(Some(mut owned)) => {
            owned.schema = 1;
            Ok(owned)
        }
        Ok(None) => Ok(OwnedMappings {
            schema: 1,
            mappings: Vec::new(),
        }),
        Err(error) => Err(format!(
            "reading {}: {error}; not touching the system mapping because ownership is unknown",
            owned_path().display()
        )),
    }
}

fn save_owned(owned: &OwnedMappings) -> Result<(), String> {
    write_json_atomic(&owned_path(), owned)
        .map_err(|error| format!("writing {}: {error}", owned_path().display()))
}

fn same_mapping(a: &KeyMapping, b: &KeyMapping) -> bool {
    a.src_usage() == b.src_usage() && a.dst_usage() == b.dst_usage()
}

#[cfg(target_os = "macos")]
pub fn read_mappings() -> Result<Vec<KeyMapping>, String> {
    let output = Command::new(HIDUTIL)
        .args([
            "property",
            "--matching",
            MATCHING,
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
pub fn read_mappings() -> Result<Vec<KeyMapping>, String> {
    Err("host key remapping is implemented for macOS only".into())
}

#[cfg(target_os = "macos")]
pub fn write_mappings(mappings: &[KeyMapping]) -> Result<(), String> {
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
        .args(["property", "--matching", MATCHING, "--set", &json])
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
pub fn write_mappings(_mappings: &[KeyMapping]) -> Result<(), String> {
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

/// Apply new mappings and record ownership. Returns the full set now active.
pub fn apply(new: &[KeyMapping]) -> Result<Vec<KeyMapping>, String> {
    let owned = load_owned()?;
    let current = read_mappings()?;
    let merged = merge_apply(&current, &owned.mappings, new)?;
    write_mappings(&merged)?;

    // hidutil canonicalises keyboard-page usages (for example 0x700000004 is
    // reported back as 4), so ownership must be recorded in the form the system
    // actually reports, otherwise restore can never match it.
    let canonical = read_mappings()?;
    let owned_now: Vec<KeyMapping> = new
        .iter()
        .filter_map(|wanted| {
            canonical
                .iter()
                .find(|actual| same_mapping(actual, wanted))
                .copied()
        })
        .collect();
    if let Err(error) = save_owned(&OwnedMappings {
        schema: 1,
        mappings: owned_now,
    }) {
        // Never leave a mapping behind that we cannot attribute and remove.
        let _ = write_mappings(&current);
        return Err(format!(
            "{error}; the mapping was rolled back because ownership could not be recorded"
        ));
    }
    Ok(canonical)
}

/// Current target for a source usage, if any.
#[cfg(target_os = "macos")]
pub fn mapping_for_source(src_usage: u32) -> Result<Option<KeyMapping>, String> {
    Ok(read_mappings()?
        .into_iter()
        .find(|mapping| mapping.src_usage() == src_usage))
}

#[cfg(not(target_os = "macos"))]
pub fn mapping_for_source(_src_usage: u32) -> Result<Option<KeyMapping>, String> {
    Err("host key remapping is implemented for macOS only".into())
}

/// Remove only this app's mapping(s) whose source is `src_usage`.
#[cfg(target_os = "macos")]
pub fn remove_source(src_usage: u32) -> Result<bool, String> {
    let mut owned = load_owned()?;
    let current = read_mappings()?;
    let doomed: Vec<KeyMapping> = owned
        .mappings
        .iter()
        .copied()
        .filter(|mapping| mapping.src_usage() == src_usage)
        .collect();
    if doomed.is_empty() {
        return Ok(false);
    }
    let remaining: Vec<KeyMapping> = current
        .iter()
        .filter(|mapping| !doomed.iter().any(|doomed| same_mapping(doomed, mapping)))
        .copied()
        .collect();
    write_mappings(&remaining)?;
    owned
        .mappings
        .retain(|mapping| mapping.src_usage() != src_usage);
    save_owned(&owned)?;
    Ok(true)
}

#[cfg(not(target_os = "macos"))]
pub fn remove_source(_src_usage: u32) -> Result<bool, String> {
    Err("host key remapping is implemented for macOS only".into())
}

/// Remove every mapping this app created. Returns how many were removed.
pub fn restore() -> Result<usize, String> {
    let owned = load_owned()?;
    if owned.mappings.is_empty() {
        return Ok(0);
    }
    let current = read_mappings()?;
    let remaining = merge_restore(&current, &owned.mappings);
    write_mappings(&remaining)?;
    save_owned(&OwnedMappings {
        schema: 1,
        mappings: Vec::new(),
    })?;
    Ok(owned.mappings.len())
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
}
