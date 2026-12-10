//! Corsair K95 RGB Platinum (USB 1b1c:1b2d) report codecs.
//!
//! Every packet is exactly 64 bytes (zero padded) and travels as an OUTPUT
//! report on the vendor collection (usage page 0xFFC2 usage 4). Protocol facts
//! are from ckb-next revision `e22eaf2fba7f93764b4c6d4413bb83eeca75d10a`
//! (`nxp_proto.h`, `firmware.c`, `led_keyboard.c`, `device_keyboard.c`).
//!
//! Scope: read-only firmware query, software-mode entry/exit, and a static
//! whole-keyboard colour. Key remapping and onboard save are deliberately not
//! implemented: this PID exposes no hardware key->key assignment, and the only
//! persistent write (`FIELD_KB_HWCLR`, 0x14) has no documented read-back or
//! backup, so writing it could destroy the owner's existing onboard profile.

use std::time::Duration;

use crate::codec::{CodecError, Rgb};
use crate::transport::{Report, ReportKind};

pub const VENDOR_USAGE_PAGE: u16 = 0xffc2;
pub const VENDOR_USAGE: u16 = 0x0004;
pub const MESSAGE_SIZE: usize = 64;

/// Gap between the 64-byte packets of one burst (ckb-next uses 10 ms).
///
/// This is the deliberate-apply pace: entering software mode and writing a new
/// colour. It is a safety margin, not a measured requirement; the repeated
/// brightness re-send is deliberately unpaced ([`BRIGHTNESS_RESEND_GAP`]).
pub const COMMAND_GAP: Duration = Duration::from_millis(10);
/// Gap around mode transitions (ckb-next uses 30 ms).
pub const MODE_GAP: Duration = Duration::from_millis(30);
/// Gap between packets when re-sending the already-accepted static colour for a
/// brightness-key step: deliberately zero.
///
/// The 12-packet stream is the protocol's shape and does not change here. Only
/// the pacing does: no mode transition is involved, the firmware already holds
/// this colour, and the transport measures ~1 ms per report. The device
/// accepts the reports back-to-back. A timer here was the remaining latency
/// source: macOS App Nap / timer coalescing stretched even a nominal 2 ms sleep
/// to ~40 ms once the window lost focus, turning a 12 ms burst into ~500 ms.
/// There is no pacing sleep left to throttle, and the app opts out of App Nap
/// at startup anyway (`peripheral_host::appnap`).
pub const BRIGHTNESS_RESEND_GAP: Duration = Duration::ZERO;
/// Settle sleep after the whole brightness re-send burst: deliberately zero,
/// for the same reason as [`BRIGHTNESS_RESEND_GAP`]. The burst is 12
/// back-to-back reports and no timer is needed to hand the device the stream.
pub const BRIGHTNESS_RESEND_SETTLE: Duration = Duration::ZERO;
/// The firmware reply arrives on interrupt IN; ckb-next waits up to 2 s.
pub const FIRMWARE_TIMEOUT: Duration = Duration::from_secs(2);

const CMD_SET: u8 = 0x07;
const CMD_GET: u8 = 0x0e;
const CMD_WRITE_BULK: u8 = 0x7f;

const FIELD_IDENT: u8 = 0x01;
const FIELD_SPECIAL: u8 = 0x04;
const FIELD_LIGHTING: u8 = 0x05;
const FIELD_KB_COLOR: u8 = 0x28;
const FIELD_KEYINPUT: u8 = 0x40;

const MODE_HARDWARE: u8 = 0x01;
const MODE_SOFTWARE: u8 = 0x02;

/// Routing action written for every hardware key: HID input plus Corsair
/// input, so ordinary typing continues while software lighting is active.
const IN_HID_AND_CORSAIR: u8 = 0xc0;

/// Number of physical keys whose input routing is programmed in software mode.
pub const N_KEYS_HW: usize = 152;
/// Meaningful LED scancode slots (`0x00..=0xA2`); the colour stream is 168
/// bytes (60+60+48), so five trailing slots are padding.
pub const LED_SLOTS: usize = 163;

pub const VENDOR_ID: u16 = 0x1b1c;
pub const PRODUCT_ID: u16 = 0x1b2d;

fn packet(bytes: &[u8]) -> Report {
    let mut payload = bytes.to_vec();
    payload.resize(MESSAGE_SIZE, 0);
    Report::new(ReportKind::Output, 0, payload)
}

fn bulk_packet(sequence: u8, data: &[u8]) -> Report {
    let mut payload = Vec::with_capacity(4 + data.len());
    payload.push(CMD_WRITE_BULK);
    payload.push(sequence);
    payload.push(data.len() as u8);
    payload.push(0x00);
    payload.extend_from_slice(data);
    packet(&payload)
}

/// Read-only identity/firmware query; also the protocol handshake.
pub fn encode_firmware_query() -> Report {
    packet(&[CMD_GET, FIELD_IDENT, 0x00, 0x00])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareInfo {
    /// Firmware version as the firmware reports it (0x0308 here).
    pub version: u16,
    pub bootloader: u16,
    pub vendor: u16,
    pub product: u16,
    pub poll_rate_code: u8,
    pub layout: u8,
}

impl FirmwareInfo {
    pub const fn display_version(&self) -> (u16, u16) {
        (self.version >> 8, self.version & 0x00ff)
    }

    /// Parse an identity reply. The device may return it as an input report or
    /// latch it in the 64-byte feature report, where HIDAPI prepends the report
    /// ID (0). Both forms are accepted.
    pub fn parse(reply: &[u8]) -> Result<Self, CodecError> {
        let reply = match reply {
            [0x00, rest @ ..] if rest.first() == Some(&CMD_GET) => rest,
            other => other,
        };
        if reply.len() < 24 {
            return Err(CodecError::Invalid(format!(
                "firmware reply is {} bytes, need at least 24",
                reply.len()
            )));
        }
        if reply[0] != CMD_GET || (reply[1] != FIELD_IDENT && reply[1] != 0x00) {
            return Err(CodecError::Invalid(format!(
                "unexpected firmware reply header {:02x} {:02x}",
                reply[0], reply[1]
            )));
        }
        let read_u16 = |offset: usize| u16::from_le_bytes([reply[offset], reply[offset + 1]]);
        let vendor = read_u16(12);
        let product = read_u16(14);
        if vendor != VENDOR_ID || product != PRODUCT_ID {
            return Err(CodecError::Invalid(format!(
                "firmware reply identifies {vendor:04x}:{product:04x}, expected {VENDOR_ID:04x}:{PRODUCT_ID:04x}"
            )));
        }
        Ok(Self {
            version: read_u16(8),
            bootloader: read_u16(10),
            vendor,
            product,
            poll_rate_code: reply[16],
            layout: reply[23],
        })
    }
}

/// Enter software input mode: disable hardware top-row control and program the
/// HID routing table for all 152 keys.
///
/// The routing table is what keeps ordinary typing working while the host owns
/// key routing. This model needs it; skipping it risks the keyboard ignoring
/// keys.
///
/// Lighting is deliberately left with the keyboard. The G-key scan and remap
/// only need software input, and claiming lighting here is what broke the
/// keyboard's own brightness/lighting key. Use [`encode_enter_software_mode`]
/// when the host really is about to write LEDs.
pub fn encode_enter_software_input() -> Vec<Report> {
    let mut packets = Vec::with_capacity(7);
    packets.push(packet(&[CMD_SET, FIELD_SPECIAL, MODE_SOFTWARE]));

    let mut key = 0usize;
    while key < N_KEYS_HW {
        let count = (N_KEYS_HW - key).min(30);
        let mut payload = Vec::with_capacity(4 + count * 2);
        payload.push(CMD_SET);
        payload.push(FIELD_KEYINPUT);
        payload.push(count as u8);
        payload.push(0x00);
        for offset in 0..count {
            payload.push((key + offset) as u8);
            payload.push(IN_HID_AND_CORSAIR);
        }
        packets.push(packet(&payload));
        key += count;
    }

    packets
}

/// Enter software lighting mode: software input entry followed by the packet
/// that hands the LEDs to the host. Only the colour/lighting features use this;
/// always pair it with [`encode_leave_software_mode`].
pub fn encode_enter_software_mode() -> Vec<Report> {
    let mut packets = encode_enter_software_input();
    packets.push(packet(&[
        CMD_SET,
        FIELD_LIGHTING,
        MODE_SOFTWARE,
        0x00,
        0x03,
        0x00,
    ]));
    packets
}

/// Hand lighting back to the keyboard's own hardware control. This mirrors the
/// software packet byte for byte apart from the mode.
pub fn encode_restore_hardware_lighting() -> Report {
    packet(&[CMD_SET, FIELD_LIGHTING, MODE_HARDWARE, 0x00, 0x03, 0x00])
}

/// Leave software mode so the keyboard returns to its onboard lighting.
///
/// Order matters: hardware lighting is restored first, then the two
/// consecutive `07 04 01` packets ckb-next sends on exit return key routing to
/// hardware. Leaving lighting latched in software mode is what made the
/// keyboard's own lighting key do nothing.
pub fn encode_leave_software_mode() -> Vec<Report> {
    vec![
        encode_restore_hardware_lighting(),
        packet(&[CMD_SET, FIELD_SPECIAL, MODE_HARDWARE]),
        packet(&[CMD_SET, FIELD_SPECIAL, MODE_HARDWARE]),
    ]
}

/// Leave software input mode without touching lighting.
///
/// The G-key scan/remap enters with [`encode_enter_software_input`], so it must
/// leave with the two `07 04 01` routing packets only. Sending the full
/// [`encode_leave_software_mode`] would also write `07 05 01` and hand the LEDs
/// back to the keyboard, killing a colour session that is still live.
pub fn encode_leave_software_input() -> Vec<Report> {
    vec![
        packet(&[CMD_SET, FIELD_SPECIAL, MODE_HARDWARE]),
        packet(&[CMD_SET, FIELD_SPECIAL, MODE_HARDWARE]),
    ]
}

/// Index of the `07 05 02` lighting commit inside [`encode_static_color_plan`].
///
/// The worker uses this to decide whether a failed apply latched software
/// lighting, and which packets need [`MODE_GAP`] around the mode transition.
pub const STATIC_COLOR_COMMIT_INDEX: usize = 7;

/// Indexes inside [`encode_static_color_plan`] that follow a mode transition:
/// after the `07 04 02` routing entry (index 0) and after the `07 05 02`
/// lighting commit. [`MODE_GAP`] applies after these; [`COMMAND_GAP`] elsewhere.
pub const STATIC_COLOR_MODE_GAP_AFTER: &[usize] = &[0, STATIC_COLOR_COMMIT_INDEX];

/// Twelve packets for a static whole-keyboard colour.
///
/// Per channel (R, G, B) three `7f` bulk packets carry 168 bytes of that
/// channel's value (60 + 60 + 48), followed by a `07 28` marker. The marker's
/// final byte is 0x01 for R and G and 0x02 for B ("finished").
pub fn encode_static_color(color: Rgb) -> Vec<Report> {
    let mut packets = Vec::with_capacity(12);
    for (channel, value, finish) in [
        (0x01u8, color.r, 0x01u8),
        (0x02, color.g, 0x01),
        (0x03, color.b, 0x02),
    ] {
        let stream = [value; 168];
        packets.push(bulk_packet(1, &stream[0..60]));
        packets.push(bulk_packet(2, &stream[60..120]));
        packets.push(bulk_packet(3, &stream[120..168]));
        packets.push(packet(&[CMD_SET, FIELD_KB_COLOR, channel, 0x03, finish]));
    }
    packets
}

/// Complete ordered sequence for a static colour: software-mode entry followed
/// by the colour burst. Callers must insert [`COMMAND_GAP`]/[`MODE_GAP`]
/// between packets and always pair this with [`encode_leave_software_mode`] to
/// restore onboard lighting.
pub fn encode_static_color_plan(color: Rgb) -> Vec<Report> {
    let mut packets = encode_enter_software_mode();
    packets.extend(encode_static_color(color));
    packets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_query_is_a_64_byte_get_ident() {
        let report = encode_firmware_query();
        assert_eq!(report.kind, ReportKind::Output);
        assert_eq!(report.payload.len(), MESSAGE_SIZE);
        assert_eq!(&report.payload[..4], &[0x0e, 0x01, 0x00, 0x00]);
        assert!(report.payload[4..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn firmware_reply_is_accepted_with_a_feature_report_id_prefix() {
        let mut prefixed = vec![0x00];
        prefixed.extend_from_slice(&[
            0x0e, 0x01, 0x00, 0x00, 0x01, 0x01, 0x00, 0x01, 0x29, 0x03, 0x03, 0x03, 0x1c, 0x1b,
            0x2d, 0x1b, 0x01, 0x01, 0x00, 0x01, 0xc0, 0xff, 0x40, 0x00,
        ]);
        let info = FirmwareInfo::parse(&prefixed).unwrap();
        assert_eq!(info.version, 0x0329);
        assert_eq!(info.display_version(), (3, 0x29));
        assert_eq!(info.vendor, 0x1b1c);
        assert_eq!(info.layout, 0);
    }

    #[test]
    fn firmware_reply_parses_identity_and_layout() {
        let mut reply = [0u8; 64];
        reply[..24].copy_from_slice(&[
            0x0e, 0x01, 0x00, 0x00, 0x01, 0x01, 0x00, 0x01, 0x08, 0x03, 0x04, 0x00, 0x1c, 0x1b,
            0x2d, 0x1b, 0x01, 0x01, 0x00, 0x00, 0xc0, 0xff, 0x40, 0x00,
        ]);
        let info = FirmwareInfo::parse(&reply).unwrap();
        assert_eq!(info.version, 0x0308);
        assert_eq!(info.bootloader, 0x0004);
        assert_eq!(info.display_version(), (3, 8));
        assert_eq!(info.poll_rate_code, 1);
        assert_eq!(info.layout, 0);

        reply[12] = 0x34;
        assert!(FirmwareInfo::parse(&reply).is_err());
        assert!(FirmwareInfo::parse(&reply[..10]).is_err());
    }

    #[test]
    fn software_mode_entry_has_the_routing_commit() {
        let packets = encode_enter_software_mode();
        assert_eq!(packets.len(), 8);
        assert_eq!(packets[0].payload[..3], [0x07, 0x04, 0x02]);

        let routing = &packets[1..7];
        let counts: Vec<u8> = routing.iter().map(|p| p.payload[2]).collect();
        assert_eq!(counts, vec![30, 30, 30, 30, 30, 2]);
        for (index, packet) in routing.iter().enumerate() {
            let count = usize::from(packet.payload[2]);
            for pair in 0..count {
                let key = index * 30 + pair;
                assert_eq!(packet.payload[4 + pair * 2], key as u8);
                assert_eq!(packet.payload[5 + pair * 2], 0xc0);
            }
        }
        assert_eq!(
            packets[7].payload[..6],
            [0x07, 0x05, 0x02, 0x00, 0x03, 0x00]
        );
    }

    #[test]
    fn the_remap_entry_does_not_touch_lighting() {
        let packets = encode_enter_software_input();
        assert_eq!(packets.len(), 7);
        assert_eq!(packets[0].payload[..3], [0x07, 0x04, 0x02]);
        let counts: Vec<u8> = packets[1..].iter().map(|p| p.payload[2]).collect();
        assert_eq!(counts, vec![30, 30, 30, 30, 30, 2]);
        for packet in &packets {
            assert!(
                !packet.payload.starts_with(&[0x07, 0x05]),
                "the remap entry must not claim lighting: {}",
                packet.hex()
            );
        }
        assert!(packets.iter().all(|p| p.payload.len() == MESSAGE_SIZE));
    }

    #[test]
    fn the_lighting_entry_still_switches_lighting() {
        let packets = encode_enter_software_mode();
        assert_eq!(packets.len(), 8);
        assert_eq!(
            packets[7].payload[..6],
            [0x07, 0x05, 0x02, 0x00, 0x03, 0x00],
            "the colour path must still hand lighting to the host"
        );
        assert_eq!(packets[..7], encode_enter_software_input()[..]);
        assert!(packets.iter().all(|p| p.payload.len() == MESSAGE_SIZE));
    }

    #[test]
    fn leaving_software_mode_restores_lighting_first() {
        let leave = encode_leave_software_mode();
        assert_eq!(leave.len(), 3);
        assert_eq!(leave[0].payload[..6], [0x07, 0x05, 0x01, 0x00, 0x03, 0x00]);
        assert_eq!(leave[1].payload[..3], [0x07, 0x04, 0x01]);
        assert_eq!(leave[2].payload[..3], [0x07, 0x04, 0x01]);
        assert!(leave.iter().all(|p| p.payload.len() == MESSAGE_SIZE));
    }

    #[test]
    fn leaving_software_input_never_touches_lighting() {
        let leave = encode_leave_software_input();
        assert_eq!(leave.len(), 2);
        for packet in &leave {
            assert_eq!(packet.payload[..3], [0x07, 0x04, 0x01]);
            assert_eq!(packet.payload.len(), MESSAGE_SIZE);
            assert!(
                !packet.payload.starts_with(&[0x07, 0x05]),
                "the scan exit must not restore hardware lighting: {}",
                packet.hex()
            );
        }
    }

    #[test]
    fn the_static_colour_plan_marks_its_commit_and_mode_gaps() {
        let plan = encode_static_color_plan(Rgb::WHITE);
        assert_eq!(plan.len(), 20);
        assert_eq!(
            plan[STATIC_COLOR_COMMIT_INDEX].payload[..3],
            [0x07, 0x05, 0x02]
        );
        assert_eq!(STATIC_COLOR_MODE_GAP_AFTER, &[0, STATIC_COLOR_COMMIT_INDEX]);
        assert_eq!(
            encode_static_color_plan(Rgb::WHITE),
            {
                let mut expected = encode_enter_software_mode();
                expected.extend(encode_static_color(Rgb::WHITE));
                expected
            },
            "the plan helper must stay the single definition"
        );
    }

    #[test]
    fn restore_lighting_mirrors_the_software_packet() {
        let restore = encode_restore_hardware_lighting();
        let software = encode_enter_software_mode().pop().unwrap();
        assert_eq!(restore.payload.len(), MESSAGE_SIZE);
        assert_eq!(restore.payload[..3], [0x07, 0x05, 0x01]);
        // Only the mode byte differs; the trailing arguments are identical.
        assert_eq!(restore.payload[3..], software.payload[3..]);
        assert_eq!(restore.payload, encode_leave_software_mode()[0].payload);
    }

    #[test]
    fn exit_restores_lighting_then_sends_two_hardware_mode_packets() {
        let packets = encode_leave_software_mode();
        assert_eq!(packets.len(), 3);
        assert_eq!(
            packets[0].payload[..6],
            [0x07, 0x05, 0x01, 0x00, 0x03, 0x00]
        );
        for packet in &packets[1..] {
            assert_eq!(packet.payload[..3], [0x07, 0x04, 0x01]);
            assert_eq!(packet.payload.len(), MESSAGE_SIZE);
        }
    }

    #[test]
    fn static_red_matches_the_reference_twelve_packets() {
        let packets = encode_static_color(Rgb::RED);
        assert_eq!(packets.len(), 12);
        assert_eq!(packets[0].payload[..4], [0x7f, 0x01, 0x3c, 0x00]);
        assert!(packets[0].payload[4..].iter().all(|b| *b == 0xff));
        assert_eq!(packets[1].payload[..4], [0x7f, 0x02, 0x3c, 0x00]);
        assert_eq!(packets[2].payload[..4], [0x7f, 0x03, 0x30, 0x00]);
        assert_eq!(&packets[2].payload[4..52], &[0xff; 48]);
        assert!(packets[2].payload[52..].iter().all(|b| *b == 0x00));

        assert_eq!(packets[3].payload[..5], [0x07, 0x28, 0x01, 0x03, 0x01]);
        assert_eq!(packets[7].payload[..5], [0x07, 0x28, 0x02, 0x03, 0x01]);
        assert_eq!(packets[11].payload[..5], [0x07, 0x28, 0x03, 0x03, 0x02]);

        // Green and blue channels are zero for pure red.
        for index in [4, 5, 6, 8, 9, 10] {
            assert!(packets[index].payload[4..].iter().all(|b| *b == 0x00));
        }
    }

    #[test]
    fn static_green_and_blue_put_their_channel_first() {
        let green = encode_static_color(Rgb::GREEN);
        assert_eq!(green[4].payload[..4], [0x7f, 0x01, 0x3c, 0x00]);
        assert!(green[4].payload[4..].iter().all(|b| *b == 0xff));
        assert!(green[0].payload[4..].iter().all(|b| *b == 0x00));

        let blue = encode_static_color(Rgb::BLUE);
        assert!(blue[8].payload[4..].iter().all(|b| *b == 0xff));
        assert_eq!(blue[11].payload[..5], [0x07, 0x28, 0x03, 0x03, 0x02]);
    }

    #[test]
    fn full_plan_enters_mode_before_colour() {
        let plan = encode_static_color_plan(Rgb::WHITE);
        assert_eq!(plan.len(), 20);
        assert_eq!(plan[0].payload[..3], [0x07, 0x04, 0x02]);
        assert_eq!(plan[7].payload[..6], [0x07, 0x05, 0x02, 0x00, 0x03, 0x00]);
        assert_eq!(plan[8].payload[..4], [0x7f, 0x01, 0x3c, 0x00]);
        assert!(plan.iter().all(|p| p.payload.len() == MESSAGE_SIZE));
    }
}
