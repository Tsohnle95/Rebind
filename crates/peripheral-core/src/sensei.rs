//! SteelSeries Sensei 310 (USB 1038:1722) report codecs.
//!
//! Wire facts are from rivalcfg `sensei310.py` at revision
//! `189ff05f4022d58b9bac5cf388ad4a4b4892fc7f` and from the live device's report
//! descriptor. [`Report`] payloads exclude HIDAPI's leading report-ID byte
//! (always 0 here); the golden fixtures assert both forms.
//!
//! Commands: DPI/buttons/save/firmware are OUTPUT reports on the vendor
//! collection; lighting is a FEATURE report. The firmware query is the only
//! command the device answers (on the interrupt IN pipe). Writes are otherwise
//! unacknowledged, so a silent no-op is indistinguishable from success.

use std::time::Duration;

use crate::codec::{CodecError, Rgb};
use crate::transport::{Report, ReportKind};

/// Vendor collection usage page/usage (interface 0).
pub const VENDOR_USAGE_PAGE: u16 = 0xffc0;
pub const VENDOR_USAGE: u16 = 0x0001;

/// Descriptor maxima. Short feature writes are accepted by this firmware; the
/// lighting frame is 35 payload bytes, not 262.
pub const OUTPUT_REPORT_LEN: usize = 64;
pub const FEATURE_REPORT_LEN: usize = 262;

/// rivalcfg waits 50 ms after every command before sending the next one.
pub const COMMAND_GAP: Duration = Duration::from_millis(50);
/// Timeout for the firmware reply on the interrupt IN pipe.
pub const FIRMWARE_TIMEOUT: Duration = Duration::from_millis(200);

pub const LED_LOGO: u8 = 0x00;
pub const LED_WHEEL: u8 = 0x01;

/// A lighting zone the model exposes independently.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LedZone {
    Logo,
    Wheel,
}

impl LedZone {
    pub const ALL: [LedZone; 2] = [LedZone::Logo, LedZone::Wheel];

    pub const fn id(self) -> u8 {
        match self {
            Self::Logo => LED_LOGO,
            Self::Wheel => LED_WHEEL,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Logo => "logo",
            Self::Wheel => "wheel",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DpiPreset {
    One,
    Two,
}

impl DpiPreset {
    pub const fn id(self) -> u8 {
        match self {
            Self::One => 0x01,
            Self::Two => 0x02,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::One => "sensitivity preset 1",
            Self::Two => "sensitivity preset 2",
        }
    }
}

/// DPI -> device value: `value = (dpi - 100) / 100`, so 800 is 0x07 (not 0x08).
pub fn dpi_to_value(dpi: u16) -> Result<u8, CodecError> {
    if !(100..=12_000).contains(&dpi) {
        return Err(CodecError::OutOfRange {
            field: "dpi",
            value: i64::from(dpi),
            min: 100,
            max: 12_000,
        });
    }
    if !dpi.is_multiple_of(100) {
        return Err(CodecError::NotStepped {
            field: "dpi",
            value: u32::from(dpi),
            step: 100,
        });
    }
    Ok(((dpi - 100) / 100) as u8)
}

pub fn value_to_dpi(value: u8) -> u16 {
    100 + u16::from(value.min(0x77)) * 100
}

/// `53 00 <preset> <value> 00 42` as an OUTPUT report.
pub fn encode_dpi_preset(preset: DpiPreset, dpi: u16) -> Result<Report, CodecError> {
    let value = dpi_to_value(dpi)?;
    Ok(Report::new(
        ReportKind::Output,
        0,
        [0x53, 0x00, preset.id(), value, 0x00, 0x42],
    ))
}

/// Static single-colour lighting for one zone.
///
/// The rgbgradient header holds LED id, a 1000 ms duration, repeat/hold = 1,
/// no triggers and one colour stop. The body is the "initial" colour followed
/// by the same colour as stop 1 with a zero position delta: 3 + 4 bytes.
/// Emitting it exactly this way is what the reference implementation sends.
pub fn encode_static_lighting(zone: LedZone, color: Rgb) -> Report {
    let mut payload = Vec::with_capacity(35);
    payload.push(0x5b);
    payload.push(0x00);

    let mut header = [0u8; 26];
    header[0] = zone.id();
    header[1..3].copy_from_slice(&1000u16.to_le_bytes());
    header[17] = 0x01; // repeat/hold for a plain colour
    header[21] = 0x00; // no button triggers
    header[25] = 0x01; // one colour stop
    payload.extend_from_slice(&header);

    payload.extend_from_slice(&color.channels());
    payload.extend_from_slice(&color.channels());
    payload.push(0x00); // delta from the previous stop (0 = first stop)

    Report::new(ReportKind::Feature, 0, payload)
}

/// One of the eight physical buttons' functions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ButtonAction {
    Disabled,
    /// Another mouse button, 1..=8.
    MouseButton(u8),
    /// A keyboard HID usage (no modifier byte exists on this model).
    Keyboard {
        usage: u8,
    },
    /// A consumer-control usage.
    Multimedia {
        usage: u8,
    },
    DpiSwitch,
    ScrollUp,
    ScrollDown,
}

impl ButtonAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::MouseButton(_) => "mouse button",
            Self::Keyboard { .. } => "keyboard key",
            Self::Multimedia { .. } => "multimedia",
            Self::DpiSwitch => "DPI switch",
            Self::ScrollUp => "scroll up",
            Self::ScrollDown => "scroll down",
        }
    }

    fn encode(self) -> Result<[u8; 5], CodecError> {
        let mut field = [0u8; 5];
        match self {
            Self::Disabled => {}
            Self::MouseButton(button) => {
                if !(1..=8).contains(&button) {
                    return Err(CodecError::OutOfRange {
                        field: "mouse button",
                        value: i64::from(button),
                        min: 1,
                        max: 8,
                    });
                }
                field[0] = button;
            }
            Self::Keyboard { usage } => {
                field[0] = 0x51;
                field[1] = usage;
            }
            Self::Multimedia { usage } => {
                field[0] = 0x61;
                field[1] = usage;
            }
            Self::DpiSwitch => field[0] = 0x30,
            Self::ScrollUp => field[0] = 0x31,
            Self::ScrollDown => field[0] = 0x32,
        }
        Ok(field)
    }
}

/// Complete logical map for the eight buttons.
///
/// The firmware resets any omitted button to its default, so this type always
/// holds all eight and the encoder always emits all 40 payload bytes. Losing
/// the other seven mappings by sending a one-button diff is impossible here.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ButtonMap {
    pub buttons: [ButtonAction; 8],
}

impl ButtonMap {
    pub const fn default_map() -> Self {
        Self {
            buttons: [
                ButtonAction::MouseButton(1),
                ButtonAction::MouseButton(2),
                ButtonAction::MouseButton(3),
                ButtonAction::MouseButton(4),
                ButtonAction::MouseButton(5),
                ButtonAction::Keyboard { usage: 0x4e }, // PageDown
                ButtonAction::Keyboard { usage: 0x4b }, // PageUp
                ButtonAction::DpiSwitch,
            ],
        }
    }

    pub fn with(mut self, index: usize, action: ButtonAction) -> Result<Self, CodecError> {
        if index >= self.buttons.len() {
            return Err(CodecError::OutOfRange {
                field: "button index",
                value: index as i64,
                min: 0,
                max: 7,
            });
        }
        self.buttons[index] = action;
        Ok(self)
    }

    /// `31 00` followed by eight 5-byte fields.
    pub fn encode(&self) -> Result<Report, CodecError> {
        let mut payload = Vec::with_capacity(42);
        payload.extend_from_slice(&[0x31, 0x00]);
        for action in self.buttons {
            payload.extend_from_slice(&action.encode()?);
        }
        Ok(Report::new(ReportKind::Output, 0, payload))
    }
}

/// Global save: flushes staged lighting, DPI, polling and buttons to flash.
/// This is the only command that writes persistent state on this model.
pub fn encode_save() -> Report {
    Report::new(ReportKind::Output, 0, [0x59, 0x00])
}

/// Portable Sensei settings that can be applied in one ordered transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub logo: Rgb,
    pub wheel: Rgb,
    pub dpi_preset_1: u16,
    pub dpi_preset_2: u16,
    pub buttons: Option<ButtonMap>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            logo: Rgb::BLACK,
            wheel: Rgb::BLACK,
            dpi_preset_1: 800,
            dpi_preset_2: 1600,
            buttons: None,
        }
    }
}

impl Settings {
    /// Ordered Apply transaction: both DPI presets, both lighting zones, then
    /// the complete button map if one is managed. A Save is deliberately not
    /// included; persistence is a separate, explicit action.
    pub fn encode_apply(&self) -> Result<Vec<Report>, CodecError> {
        let mut reports = vec![
            encode_dpi_preset(DpiPreset::One, self.dpi_preset_1)?,
            encode_dpi_preset(DpiPreset::Two, self.dpi_preset_2)?,
            encode_static_lighting(LedZone::Logo, self.logo),
            encode_static_lighting(LedZone::Wheel, self.wheel),
        ];
        if let Some(buttons) = &self.buttons {
            reports.push(buttons.encode()?);
        }
        Ok(reports)
    }

    /// Preview only the lighting zones; a preview never touches DPI or buttons.
    pub fn encode_preview(&self) -> Vec<Report> {
        vec![
            encode_static_lighting(LedZone::Logo, self.logo),
            encode_static_lighting(LedZone::Wheel, self.wheel),
        ]
    }
}

/// Read-only settings query (`0x92`). The reply reports which DPI preset is
/// active and the device's stored preset values, so writes can be verified
/// without guessing or measuring motion. Documented by libratbag's
/// `steelseries_read_settings` (device protocol version 2).
pub fn encode_settings_query() -> Report {
    Report::new(ReportKind::Output, 0, [0x92]).padded(OUTPUT_REPORT_LEN)
}

/// Parsed `0x92` reply: active preset (0-based) and the DPI values the device
/// reports for its presets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsReadback {
    pub active_preset: u8,
    pub dpi_presets: [u16; 2],
    pub raw: Vec<u8>,
}

impl SettingsReadback {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        // hidapi may include a leading zero report ID; the device echoes 0x92
        // as the first payload byte.
        let data = match bytes {
            [0x00, rest @ ..] if matches!(rest.first(), Some(0x01 | 0x92)) => rest,
            other => other,
        };
        // The device answers with a 0x01 reply header; libratbag reads the
        // fields at fixed offsets and does not require a 0x92 echo.
        if data.len() < 6 || !matches!(data[0], 0x01 | 0x92) {
            return None;
        }
        let code = |offset: usize| 100 * (1 + u16::from(data[offset]));
        Some(Self {
            active_preset: data[1].saturating_sub(1),
            dpi_presets: [code(2), code(4)],
            raw: data.to_vec(),
        })
    }
}

/// Read-only firmware query.
pub fn encode_firmware_query() -> Report {
    Report::new(ReportKind::Output, 0, [0x90, 0x00])
}

/// Parsed firmware version. The reply's first two bytes are a BCD device
/// revision (`0x0124` = 1.24), which matches this unit's USB `bcdDevice`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FirmwareVersion {
    pub raw: [u8; 2],
    pub major: u8,
    pub minor: u8,
    /// False when the nibbles are not valid BCD; `raw` is still authoritative.
    pub bcd_valid: bool,
}

impl FirmwareVersion {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 2 {
            return None;
        }
        let raw = [bytes[0], bytes[1]];
        let bcd = u16::from_le_bytes(raw);
        let major = (bcd >> 8) as u8;
        let low = (bcd & 0xff) as u8;
        let bcd_valid = (low >> 4) <= 9 && (low & 0x0f) <= 9;
        let minor = (low >> 4) * 10 + (low & 0x0f);
        Some(Self {
            raw,
            major,
            minor,
            bcd_valid,
        })
    }

    pub fn display(&self) -> String {
        if self.bcd_valid {
            format!("{}.{:02}", self.major, self.minor)
        } else {
            format!("raw {:02x} {:02x} (not BCD)", self.raw[0], self.raw[1])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::from_hex;

    #[test]
    fn dpi_mapping_is_offset_by_one_hundred() {
        assert_eq!(dpi_to_value(100).unwrap(), 0x00);
        assert_eq!(dpi_to_value(800).unwrap(), 0x07);
        assert_eq!(dpi_to_value(1600).unwrap(), 0x0f);
        assert_eq!(dpi_to_value(12_000).unwrap(), 0x77);
        assert!(dpi_to_value(50).is_err());
        assert!(dpi_to_value(850).is_err());
        assert_eq!(value_to_dpi(0x07), 800);
    }

    #[test]
    fn dpi_frames_match_the_reference_bytes() {
        let p1 = encode_dpi_preset(DpiPreset::One, 800).unwrap();
        assert_eq!(p1.framed(), from_hex("00 53 00 01 07 00 42").unwrap());
        let p2 = encode_dpi_preset(DpiPreset::Two, 1600).unwrap();
        assert_eq!(p2.framed(), from_hex("00 53 00 02 0F 00 42").unwrap());
        assert_eq!(p1.payload.len(), 6);
    }

    /// The two real on-device presets can be set to 900 and 2500; the mouse's
    /// CPI button then cycles exactly those two values.
    #[test]
    fn the_two_on_device_presets_encode_900_and_2500() {
        let settings = Settings {
            dpi_preset_1: 900,
            dpi_preset_2: 2500,
            ..Settings::default()
        };
        let apply = settings.encode_apply().unwrap();
        assert_eq!(apply[0].payload, [0x53, 0x00, 0x01, 0x08, 0x00, 0x42]);
        assert_eq!(apply[1].payload, [0x53, 0x00, 0x02, 0x18, 0x00, 0x42]);
    }

    #[test]
    fn static_logo_and_wheel_lighting_match_verified_frames() {
        let logo = encode_static_lighting(LedZone::Logo, Rgb::RED);
        assert_eq!(
            logo.framed(),
            from_hex(
                "00 5B 00 00 E8 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 \
                 00 00 00 00 00 00 00 01 FF 00 00 FF 00 00 00"
            )
            .unwrap()
        );
        let wheel = encode_static_lighting(LedZone::Wheel, Rgb::BLUE);
        assert_eq!(
            wheel.framed(),
            from_hex(
                "00 5B 00 01 E8 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 \
                 00 00 00 00 00 00 00 01 00 00 FF 00 00 FF 00"
            )
            .unwrap()
        );
        assert_eq!(logo.payload.len(), 35);
        assert_eq!(logo.kind, ReportKind::Feature);
    }

    /// The "lights off" state is not a new packet: black goes through the
    /// ordinary static-lighting encoder. Pin the zero colour stops so a future
    /// refactor cannot change the bytes the mouse receives when lighting is
    /// disabled.
    #[test]
    fn black_lighting_frames_are_the_zero_colour_stops() {
        let logo = encode_static_lighting(LedZone::Logo, Rgb::BLACK);
        assert_eq!(
            logo.framed(),
            from_hex(
                "00 5B 00 00 E8 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 \
                 00 00 00 00 00 00 00 01 00 00 00 00 00 00 00"
            )
            .unwrap()
        );
        let wheel = encode_static_lighting(LedZone::Wheel, Rgb::BLACK);
        assert_eq!(
            wheel.framed(),
            from_hex(
                "00 5B 00 01 E8 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 \
                 00 00 00 00 00 00 00 01 00 00 00 00 00 00 00"
            )
            .unwrap()
        );
    }

    #[test]
    fn default_button_map_matches_the_reference_frame() {
        let map = ButtonMap::default_map();
        assert_eq!(
            map.encode().unwrap().framed(),
            from_hex(
                "00 31 00 01 00 00 00 00 02 00 00 00 00 03 00 00 00 00 \
                 04 00 00 00 00 05 00 00 00 00 51 4E 00 00 00 51 4B 00 00 00 \
                 30 00 00 00 00"
            )
            .unwrap()
        );
    }

    #[test]
    fn remapping_one_button_keeps_the_other_seven() {
        let map = ButtonMap::default_map()
            .with(4, ButtonAction::Keyboard { usage: 0x68 })
            .unwrap();
        let report = map.encode().unwrap();
        assert_eq!(
            report.framed(),
            from_hex(
                "00 31 00 01 00 00 00 00 02 00 00 00 00 03 00 00 00 00 \
                 04 00 00 00 00 51 68 00 00 00 51 4E 00 00 00 51 4B 00 00 00 \
                 30 00 00 00 00"
            )
            .unwrap()
        );
        assert_eq!(report.payload.len(), 42);
        assert_eq!(report.payload[2 + 0x14], 0x51);
    }

    #[test]
    fn save_and_firmware_queries_have_their_documented_bytes() {
        assert_eq!(encode_save().framed(), [0x00, 0x59, 0x00]);
        assert_eq!(encode_firmware_query().framed(), [0x00, 0x90, 0x00]);
    }

    #[test]
    fn settings_reply_matches_libratbag_layout() {
        let raw = crate::from_hex("01 02 07 00 0f 00 25 0d 4f 2c 09 40 00 00 00 00").unwrap();
        let settings = SettingsReadback::parse(&raw).unwrap();
        assert_eq!(settings.active_preset, 1, "0-based active preset");
        assert_eq!(settings.dpi_presets, [800, 1600]);

        let mut with_report_id = vec![0x00];
        with_report_id.extend_from_slice(&raw);
        let settings = SettingsReadback::parse(&with_report_id).unwrap();
        assert_eq!(settings.dpi_presets, [800, 1600]);

        assert!(SettingsReadback::parse(&[0x01, 0x02]).is_none());
    }

    #[test]
    fn firmware_reply_parses_as_bcd_matching_bcd_device() {
        let version = FirmwareVersion::parse(&[0x24, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(version.raw, [0x24, 0x01]);
        assert!(version.bcd_valid);
        assert_eq!(version.display(), "1.24");
        assert_eq!(FirmwareVersion::parse(&[0x24]), None);
    }

    #[test]
    fn apply_plan_is_ordered_and_preview_is_lighting_only() {
        let settings = Settings {
            logo: Rgb::RED,
            wheel: Rgb::BLUE,
            dpi_preset_1: 800,
            dpi_preset_2: 1600,
            buttons: None,
        };
        let apply = settings.encode_apply().unwrap();
        assert_eq!(apply.len(), 4);
        assert_eq!(apply[0].payload, [0x53, 0x00, 0x01, 0x07, 0x00, 0x42]);
        assert_eq!(apply[1].payload, [0x53, 0x00, 0x02, 0x0f, 0x00, 0x42]);
        assert_eq!(apply[2].payload[..3], [0x5b, 0x00, 0x00]);
        assert_eq!(apply[3].payload[..3], [0x5b, 0x00, 0x01]);

        let preview = settings.encode_preview();
        assert_eq!(preview.len(), 2);
        assert!(preview.iter().all(|r| r.kind == ReportKind::Feature));

        let with_buttons = Settings {
            buttons: Some(ButtonMap::default_map()),
            ..settings.clone()
        };
        assert_eq!(with_buttons.encode_apply().unwrap().len(), 5);
    }

    #[test]
    fn apply_plan_rejects_invalid_dpi_before_sending_anything() {
        let settings = Settings {
            dpi_preset_1: 850,
            ..Settings::default()
        };
        assert!(settings.encode_apply().is_err());
    }

    #[test]
    fn out_of_range_mouse_button_is_rejected() {
        assert!(
            ButtonMap::default_map()
                .with(0, ButtonAction::MouseButton(0))
                .unwrap()
                .encode()
                .is_err()
        );
        assert!(
            ButtonMap::default_map()
                .with(8, ButtonAction::Disabled)
                .is_err()
        );
    }
}
