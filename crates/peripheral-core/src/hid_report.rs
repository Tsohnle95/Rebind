//! Minimal HID report-descriptor parser.
//!
//! We need the descriptor for three things the HIDAPI wrapper does not expose:
//! the feature/output report IDs and sizes on the exact collection we intend
//! to open, a stable fingerprint for evidence, and the ability to reject a
//! collection whose descriptor is malformed. It is pure code, so every claim
//! about report framing is unit-tested without hardware.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::transport::ReportKind;

const MAX_ITEM_BIT_FIELD: u32 = 1 << 16; // 8 KiB single report: generous, still bounded
const MAX_TOTAL_BITS: u32 = 1 << 20;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportCapacity {
    pub report_id: u8,
    pub bits: u32,
}

impl ReportCapacity {
    pub const fn bytes(&self) -> usize {
        self.bits.div_ceil(8) as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorError {
    pub offset: usize,
    pub message: String,
}

impl fmt::Display for DescriptorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "malformed HID report descriptor at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl std::error::Error for DescriptorError {}

/// Report capacities grouped by direction/type.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportDescriptor {
    pub input: Vec<ReportCapacity>,
    pub output: Vec<ReportCapacity>,
    pub feature: Vec<ReportCapacity>,
}

impl ReportDescriptor {
    pub fn parse(bytes: &[u8]) -> Result<Self, DescriptorError> {
        let mut descriptor = Self::default();
        let mut state = State::default();
        let mut stack: Vec<State> = Vec::new();
        let mut pos = 0usize;

        while pos < bytes.len() {
            let item_start = pos;
            let prefix = bytes[pos];
            pos += 1;

            // Long item: 0xFE, 1 length byte, then that many data bytes.
            if prefix == 0xfe {
                let Some(&length) = bytes.get(pos) else {
                    return Err(DescriptorError {
                        offset: item_start,
                        message: "truncated long item".into(),
                    });
                };
                pos += 1;
                let end = pos + usize::from(length);
                if end > bytes.len() {
                    return Err(DescriptorError {
                        offset: item_start,
                        message: "long item runs past the descriptor".into(),
                    });
                }
                pos = end;
                continue;
            }

            let size = match prefix & 0x03 {
                0 => 0,
                1 => 1,
                2 => 2,
                _ => 4,
            };
            let end = pos + size;
            if end > bytes.len() {
                return Err(DescriptorError {
                    offset: item_start,
                    message: "item data runs past the descriptor".into(),
                });
            }
            let mut value: u32 = 0;
            for (shift, byte) in bytes[pos..end].iter().enumerate() {
                value |= u32::from(*byte) << (8 * shift);
            }
            pos = end;

            let item_type = (prefix >> 2) & 0x03;
            let tag = prefix >> 4;

            match (item_type, tag) {
                // Main: Input (0x8), Output (0x9), Feature (0xB).
                (0, 0x8) => descriptor.add(ReportKind::Input, &state, item_start)?,
                (0, 0x9) => descriptor.add(ReportKind::Output, &state, item_start)?,
                (0, 0xb) => descriptor.add(ReportKind::Feature, &state, item_start)?,
                // Global: Report Size (0x7), Report ID (0x8), Report Count (0x9).
                (1, 0x7) => state.report_size = value,
                (1, 0x8) => state.report_id = (value & 0xff) as u8,
                (1, 0x9) => state.report_count = value,
                (1, 0xa) => stack.push(state),
                (1, 0xb) => {
                    if let Some(previous) = stack.pop() {
                        state = previous;
                    }
                }
                _ => {}
            }
        }

        Ok(descriptor)
    }

    fn add(
        &mut self,
        kind: ReportKind,
        state: &State,
        offset: usize,
    ) -> Result<(), DescriptorError> {
        let bits = state
            .report_size
            .checked_mul(state.report_count)
            .ok_or_else(|| DescriptorError {
                offset,
                message: "report size × count overflows".into(),
            })?;
        if bits == 0 {
            return Ok(());
        }
        if bits > MAX_ITEM_BIT_FIELD {
            return Err(DescriptorError {
                offset,
                message: format!("single report field set is implausibly large: {bits} bits"),
            });
        }
        let list = match kind {
            ReportKind::Input => &mut self.input,
            ReportKind::Output => &mut self.output,
            ReportKind::Feature => &mut self.feature,
        };
        if let Some(existing) = list.iter_mut().find(|c| c.report_id == state.report_id) {
            existing.bits = existing.bits.saturating_add(bits);
            if existing.bits > MAX_TOTAL_BITS {
                return Err(DescriptorError {
                    offset,
                    message: "report is implausibly large".into(),
                });
            }
        } else {
            list.push(ReportCapacity {
                report_id: state.report_id,
                bits,
            });
            list.sort_by_key(|c| c.report_id);
        }
        Ok(())
    }

    pub fn capacities(&self, kind: ReportKind) -> &[ReportCapacity] {
        match kind {
            ReportKind::Input => &self.input,
            ReportKind::Output => &self.output,
            ReportKind::Feature => &self.feature,
        }
    }

    pub fn max_bytes(&self, kind: ReportKind) -> Option<usize> {
        self.capacities(kind)
            .iter()
            .map(ReportCapacity::bytes)
            .max()
    }

    pub fn report_ids(&self, kind: ReportKind) -> Vec<u8> {
        self.capacities(kind)
            .iter()
            .map(|capacity| capacity.report_id)
            .collect()
    }

    pub fn has_report(&self, kind: ReportKind, report_id: u8) -> bool {
        self.capacities(kind)
            .iter()
            .any(|capacity| capacity.report_id == report_id)
    }

    /// Compact table used by the diagnostics pane and evidence files.
    pub fn summary(&self) -> String {
        fn part(label: &str, list: &[ReportCapacity]) -> String {
            let entries: Vec<String> = list
                .iter()
                .map(|capacity| format!("id {}→{}B", capacity.report_id, capacity.bytes()))
                .collect();
            format!("{label}: [{}]", entries.join(", "))
        }
        [
            part("in", &self.input),
            part("out", &self.output),
            part("feat", &self.feature),
        ]
        .join(" ")
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct State {
    report_size: u32,
    report_count: u32,
    report_id: u8,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A standard 6KRO boot-keyboard style descriptor: 8 modifier bits plus
    /// one reserved byte, unnumbered.
    const BOOT_KEYBOARD: &[u8] = &[
        0x05, 0x01, // usage page (generic desktop)
        0x09, 0x06, // usage (keyboard)
        0xa1, 0x01, // collection (application)
        0x05, 0x07, // usage page (keyboard)
        0x19, 0xe0, // usage min
        0x29, 0xe7, // usage max
        0x15, 0x00, // logical min
        0x25, 0x01, // logical max
        0x75, 0x01, // report size 1
        0x95, 0x08, // report count 8
        0x81, 0x02, // input (data, var, abs)
        0x95, 0x01, // report count 1
        0x75, 0x08, // report size 8
        0x81, 0x01, // input (const)
        0xc0, // end collection
    ];

    /// A vendor collection with numbered 64-byte input/output/feature reports.
    const VENDOR_NUMBERED: &[u8] = &[
        0x06, 0x00, 0xff, // usage page (vendor)
        0x09, 0x01, // usage
        0xa1, 0x01, // collection (application)
        0x85, 0x05, // report id 5
        0x75, 0x08, // report size 8
        0x95, 0x40, // report count 64
        0x09, 0x02, // usage
        0x81, 0x02, // input
        0x09, 0x03, // usage
        0x91, 0x02, // output
        0x09, 0x04, // usage
        0xb1, 0x02, // feature
        0xc0, // end collection
    ];

    #[test]
    fn parses_unnumbered_input_reports() {
        let descriptor = ReportDescriptor::parse(BOOT_KEYBOARD).unwrap();
        assert_eq!(
            descriptor.input,
            vec![ReportCapacity {
                report_id: 0,
                bits: 16
            }]
        );
        assert_eq!(descriptor.max_bytes(ReportKind::Input), Some(2));
        assert!(descriptor.output.is_empty());
        assert_eq!(descriptor.report_ids(ReportKind::Input), vec![0]);
    }

    #[test]
    fn parses_numbered_vendor_reports() {
        let descriptor = ReportDescriptor::parse(VENDOR_NUMBERED).unwrap();
        assert_eq!(descriptor.max_bytes(ReportKind::Input), Some(64));
        assert_eq!(descriptor.max_bytes(ReportKind::Output), Some(64));
        assert_eq!(descriptor.max_bytes(ReportKind::Feature), Some(64));
        assert!(descriptor.has_report(ReportKind::Output, 5));
        assert!(!descriptor.has_report(ReportKind::Output, 1));
        assert_eq!(
            descriptor.summary(),
            "in: [id 5→64B] out: [id 5→64B] feat: [id 5→64B]"
        );
    }

    #[test]
    fn accumulates_fields_that_share_a_report_id() {
        let bytes = &[
            0x06, 0x00, 0xff, 0xa1, 0x01, 0x85, 0x01, 0x75, 0x08, 0x95, 0x03, 0x91, 0x02, 0x75,
            0x08, 0x95, 0x05, 0x91, 0x02, 0xc0,
        ];
        let descriptor = ReportDescriptor::parse(bytes).unwrap();
        assert_eq!(
            descriptor.output,
            vec![ReportCapacity {
                report_id: 1,
                bits: 64
            }]
        );
        assert_eq!(descriptor.max_bytes(ReportKind::Output), Some(8));
    }

    #[test]
    fn push_and_pop_restore_report_state() {
        let bytes = &[
            0x75, 0x08, 0x95, 0x02, 0x91, 0x02, // output 2 bytes, no id
            0xa4, // push
            0x85, 0x02, 0x95, 0x01, 0x91, 0x02, // output id 2, 1 byte
            0xb4, // pop
            0x95, 0x04, 0x91, 0x02, // output no id, 4 bytes
        ];
        let descriptor = ReportDescriptor::parse(bytes).unwrap();
        assert_eq!(
            descriptor.output,
            vec![
                ReportCapacity {
                    report_id: 0,
                    bits: 48
                },
                ReportCapacity {
                    report_id: 2,
                    bits: 8
                }
            ]
        );
    }

    #[test]
    fn rejects_truncated_and_oversized_items() {
        assert!(ReportDescriptor::parse(&[0x06, 0x00]).is_err());
        assert!(
            ReportDescriptor::parse(&[0x75, 0x10, 0x96, 0xff, 0xff, 0x91, 0x02]).is_err(),
            "a 128 KiB single report is implausible"
        );
        assert!(ReportDescriptor::parse(&[0xfe]).is_err());
        assert!(ReportDescriptor::parse(&[0xfe, 0x05, 0x00]).is_err());
    }

    #[test]
    fn skips_long_items() {
        let bytes = &[
            0xfe, 0x02, 0xaa, 0xbb, // long item with 2 data bytes
            0x75, 0x08, 0x95, 0x01, 0x91, 0x02,
        ];
        let descriptor = ReportDescriptor::parse(bytes).unwrap();
        assert_eq!(descriptor.max_bytes(ReportKind::Output), Some(1));
    }

    #[test]
    fn zero_count_items_create_no_capacity() {
        let bytes = &[0x75, 0x08, 0x95, 0x00, 0x91, 0x02];
        let descriptor = ReportDescriptor::parse(bytes).unwrap();
        assert!(descriptor.output.is_empty());
    }
}

#[cfg(test)]
mod captured_fixtures {
    use super::*;

    // Report descriptors captured read-only from the physically attached
    // devices on macOS 27.0.1 (26A434), arm64, via
    // `periferal inventory --probe`. These are static hardware facts, so the
    // same assertions run on every OS runner.

    /// K95 RGB Platinum vendor collection, usage page 0xFFC2 usage 4.
    const K95_VENDOR: &str = include_str!(
        "../../../evidence/inventory/descriptors/macos-aarch64/k95-platinum-vendor-ffc2-0004.hex"
    );
    /// Sensei 310 vendor collection, usage page 0xFFC0 usage 1.
    const SENSEI_VENDOR: &str = include_str!(
        "../../../evidence/inventory/descriptors/macos-aarch64/sensei-310-vendor-ffc0-0001.hex"
    );

    #[test]
    fn captured_k95_vendor_collection_declares_unnumbered_64_byte_reports() {
        let bytes = crate::from_hex(K95_VENDOR).unwrap();
        let descriptor = ReportDescriptor::parse(&bytes).unwrap();
        for kind in [ReportKind::Input, ReportKind::Output, ReportKind::Feature] {
            assert_eq!(
                descriptor.report_ids(kind),
                vec![0],
                "{kind:?} report id must be unnumbered"
            );
            assert_eq!(descriptor.max_bytes(kind), Some(64), "{kind:?} size");
        }
    }

    #[test]
    fn captured_sensei_vendor_collection_has_a_large_feature_report() {
        let bytes = crate::from_hex(SENSEI_VENDOR).unwrap();
        let descriptor = ReportDescriptor::parse(&bytes).unwrap();
        assert_eq!(descriptor.max_bytes(ReportKind::Input), Some(64));
        assert_eq!(descriptor.max_bytes(ReportKind::Output), Some(64));
        // The lighting path is a feature report and the descriptor says 262
        // payload bytes; the codec must pad to that, not to 64.
        assert_eq!(descriptor.max_bytes(ReportKind::Feature), Some(262));
        assert_eq!(descriptor.report_ids(ReportKind::Feature), vec![0]);
    }
}
