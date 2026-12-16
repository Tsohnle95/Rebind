//! G-key actions: parse, label, persist and inject.
//!
//! A G-key action is written as a short macro expression:
//!   `b`                 single key
//!   `cmd+shift+4`       chord (modifiers + key)
//!   `text:hello world`  type text
//!   `cmd+c, cmd+v`      sequence of keys/chords, comma separated
//!
//! G1-G6 are firmware bits 120-125 in Corsair software mode; this module only
//! describes what to do when one is pressed.

use serde::{Deserialize, Serialize};

pub const MOD_CMD: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_OPT: u8 = 4;
pub const MOD_SHIFT: u8 = 8;

/// Report ID of the Corsair software-mode input report that carries G-key
/// state. HIDAPI returns it as byte 0 of the report, not as a separate framing
/// byte.
pub const GKEY_REPORT_ID: u8 = 0x03;
/// First firmware bit of G1 in that report; bits 120-125 are G1-G6.
pub const FIRST_GKEY_BIT: usize = 120;
/// G-keys on the K95.
pub const GKEY_COUNT: usize = 6;

/// HIDAPI prepends the report ID, so bit 120 lives at byte `1 + 120 / 8 = 16`.
const REPORT_ID_BYTES: usize = 1;

/// Decode G1-G6 from one HID input report.
///
/// Returns `None` when the report is not the Corsair 0x03 report, which is how
/// the scan loop tells ordinary keyboard traffic (or a wrong collection) apart
/// from G-key state. Missing bytes in a short 0x03 report decode as released
/// instead of panicking.
pub fn decode_report(report: &[u8]) -> Option<[bool; GKEY_COUNT]> {
    if report.first().copied() != Some(GKEY_REPORT_ID) {
        return None;
    }
    let mut keys = [false; GKEY_COUNT];
    for (index, key) in keys.iter_mut().enumerate() {
        let bit = FIRST_GKEY_BIT + index;
        let offset = REPORT_ID_BYTES + bit / 8;
        *key = report
            .get(offset)
            .is_some_and(|byte| byte & (1 << (bit % 8)) != 0);
    }
    Some(keys)
}

pub const TARGET_KEYS: &[(&str, u8)] = &[
    ("A", 4),
    ("B", 5),
    ("C", 6),
    ("D", 7),
    ("E", 8),
    ("F", 9),
    ("G", 10),
    ("H", 11),
    ("I", 12),
    ("J", 13),
    ("K", 14),
    ("L", 15),
    ("M", 16),
    ("N", 17),
    ("O", 18),
    ("P", 19),
    ("Q", 20),
    ("R", 21),
    ("S", 22),
    ("T", 23),
    ("U", 24),
    ("V", 25),
    ("W", 26),
    ("X", 27),
    ("Y", 28),
    ("Z", 29),
    ("1", 30),
    ("2", 31),
    ("3", 32),
    ("4", 33),
    ("5", 34),
    ("6", 35),
    ("7", 36),
    ("8", 37),
    ("9", 38),
    ("0", 39),
    ("Enter", 40),
    ("Esc", 41),
    ("Backspace", 42),
    ("Tab", 43),
    ("Space", 44),
    ("Minus", 45),
    ("Equal", 46),
    ("LeftBracket", 47),
    ("RightBracket", 48),
    ("Backslash", 49),
    ("Grave", 50),
    ("Semicolon", 51),
    ("Quote", 52),
    ("Comma", 54),
    ("Period", 55),
    ("Slash", 56),
    ("CapsLock", 57),
    ("F1", 58),
    ("F2", 59),
    ("F3", 60),
    ("F4", 61),
    ("F5", 62),
    ("F6", 63),
    ("F7", 64),
    ("F8", 65),
    ("F9", 66),
    ("F10", 67),
    ("F11", 68),
    ("F12", 69),
    ("Insert", 73),
    ("Home", 74),
    ("PageUp", 75),
    ("Delete", 76),
    ("End", 77),
    ("PageDown", 78),
    ("Right", 79),
    ("Left", 80),
    ("Down", 81),
    ("Up", 82),
    ("Menu", 101),
    ("LeftCtrl", 224),
    ("LeftShift", 225),
    ("LeftAlt", 226),
    ("LeftCmd", 227),
    ("RightCtrl", 228),
    ("RightShift", 229),
    ("RightAlt", 230),
    ("RightCmd", 231),
    ("NumLock", 83),
    ("KeypadSlash", 84),
    ("KeypadStar", 85),
    ("KeypadMinus", 86),
    ("KeypadPlus", 87),
    ("KeypadEnter", 88),
    ("Keypad1", 89),
    ("Keypad2", 90),
    ("Keypad3", 91),
    ("Keypad4", 92),
    ("Keypad5", 93),
    ("Keypad6", 94),
    ("Keypad7", 95),
    ("Keypad8", 96),
    ("Keypad9", 97),
    ("Keypad0", 98),
    ("KeypadPeriod", 99),
    ("KeypadEqual", 103),
    ("F13", 104),
    ("F14", 105),
    ("F15", 106),
    ("F16", 107),
    ("F17", 108),
    ("F18", 109),
    ("F19", 110),
    ("F20", 111),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub modifiers: u8,
    pub usage: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GAction {
    Key { usage: u16 },
    Chord { modifiers: u8, usage: u16 },
    Text { text: String },
    Sequence { steps: Vec<Step> },
}

impl Default for GAction {
    fn default() -> Self {
        Self::Text {
            text: String::new(),
        }
    }
}

impl GAction {
    /// A slot cleared by the UI. Empty text and an empty sequence are the two
    /// persisted no-op forms; they must not inject input or count as bound.
    pub fn is_cleared(&self) -> bool {
        matches!(self, Self::Text { text } if text.is_empty())
            || matches!(self, Self::Sequence { steps } if steps.is_empty())
    }

    // Only the macro-editor tests still parse strings: the app's binding path
    // stores structured actions, so this parser is not part of the runtime.
    #[cfg(test)]
    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("action is empty".into());
        }
        if let Some(text) = input.strip_prefix("text:") {
            return Ok(Self::Text {
                text: text.to_string(),
            });
        }
        if input.contains(',') {
            let steps = input
                .split(',')
                .map(|part| Self::parse_step(part.trim()))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Self::Sequence { steps });
        }
        if input.contains('+') {
            let step = Self::parse_step(input)?;
            return Ok(Self::Chord {
                modifiers: step.modifiers,
                usage: step.usage,
            });
        }
        if let Ok(step) = Self::parse_step(input) {
            return Ok(Self::Key { usage: step.usage });
        }
        // A bare word that is not a key name is typed as text.
        Ok(Self::Text {
            text: input.to_string(),
        })
    }

    #[cfg(test)]
    fn parse_step(input: &str) -> Result<Step, String> {
        let parts: Vec<&str> = input.split('+').map(str::trim).collect();
        let Some((key_name, modifier_names)) = parts.split_last() else {
            return Err("empty step".into());
        };
        if key_name.is_empty() {
            return Err("step ends with '+'".into());
        }
        let usage = usage_for_name(key_name).ok_or_else(|| format!("unknown key {key_name:?}"))?;
        let mut modifiers = 0u8;
        for name in modifier_names {
            modifiers |= match name.to_ascii_lowercase().as_str() {
                "cmd" | "command" => MOD_CMD,
                "ctrl" | "control" => MOD_CTRL,
                "opt" | "option" | "alt" => MOD_OPT,
                "shift" => MOD_SHIFT,
                other => return Err(format!("unknown modifier {other:?}")),
            };
        }
        Ok(Step { modifiers, usage })
    }

    pub fn expression(&self) -> String {
        match self {
            Self::Key { usage } => name_for_usage(*usage).to_string(),
            Self::Chord { modifiers, usage } => {
                let mut parts = Vec::new();
                if modifiers & MOD_CMD != 0 {
                    parts.push("cmd".to_string());
                }
                if modifiers & MOD_CTRL != 0 {
                    parts.push("ctrl".to_string());
                }
                if modifiers & MOD_OPT != 0 {
                    parts.push("opt".to_string());
                }
                if modifiers & MOD_SHIFT != 0 {
                    parts.push("shift".to_string());
                }
                parts.push(name_for_usage(*usage).to_string());
                parts.join("+")
            }
            Self::Text { text } => format!("text:{text}"),
            Self::Sequence { steps } => steps
                .iter()
                .map(|step| {
                    Self::Chord {
                        modifiers: step.modifiers,
                        usage: step.usage,
                    }
                    .expression()
                })
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    pub fn label(&self) -> String {
        if self.is_cleared() {
            return "Not bound".to_string();
        }
        match self {
            Self::Key { usage } => name_for_usage(*usage).to_string(),
            Self::Chord { modifiers, usage } => {
                let mut parts = Vec::new();
                if modifiers & MOD_CMD != 0 {
                    parts.push("Cmd".to_string());
                }
                if modifiers & MOD_CTRL != 0 {
                    parts.push("Ctrl".to_string());
                }
                if modifiers & MOD_OPT != 0 {
                    parts.push("Opt".to_string());
                }
                if modifiers & MOD_SHIFT != 0 {
                    parts.push("Shift".to_string());
                }
                parts.push(name_for_usage(*usage).to_string());
                parts.join("+")
            }
            Self::Text { text } => format!("Text \"{text}\""),
            Self::Sequence { steps } => steps
                .iter()
                .map(|step| {
                    Self::Chord {
                        modifiers: step.modifiers,
                        usage: step.usage,
                    }
                    .label()
                })
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

#[cfg(test)]
pub fn usage_for_name(name: &str) -> Option<u16> {
    let name = name.trim();
    TARGET_KEYS
        .iter()
        .find(|(label, _)| label.eq_ignore_ascii_case(name))
        .map(|(_, usage)| u16::from(*usage))
}

pub fn name_for_usage(usage: u16) -> &'static str {
    TARGET_KEYS
        .iter()
        .find(|(_, value)| u16::from(*value) == usage)
        .map(|(label, _)| *label)
        .unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_chord_text_and_sequence() {
        assert_eq!(GAction::parse("b").unwrap(), GAction::Key { usage: 5 });
        assert_eq!(
            GAction::parse("cmd+shift+4").unwrap(),
            GAction::Chord {
                modifiers: MOD_CMD | MOD_SHIFT,
                usage: 33,
            }
        );
        assert_eq!(
            GAction::parse("text:hello world").unwrap(),
            GAction::Text {
                text: "hello world".into()
            }
        );
        assert_eq!(
            GAction::parse("cmd+c, cmd+v").unwrap(),
            GAction::Sequence {
                steps: vec![
                    Step {
                        modifiers: MOD_CMD,
                        usage: 6
                    },
                    Step {
                        modifiers: MOD_CMD,
                        usage: 25
                    }
                ]
            }
        );
    }

    #[test]
    fn unknown_single_word_becomes_text_and_labels_read() {
        let action = GAction::parse("hello").unwrap();
        assert_eq!(
            action,
            GAction::Text {
                text: "hello".into()
            }
        );
        assert_eq!(action.label(), "Text \"hello\"");
        assert_eq!(
            GAction::parse("cmd+shift+4").unwrap().label(),
            "Cmd+Shift+4"
        );
    }

    #[test]
    fn every_offered_key_round_trips_between_name_and_usage() {
        for (name, usage) in TARGET_KEYS {
            let usage = u16::from(*usage);
            assert_eq!(
                usage_for_name(name),
                Some(usage),
                "{name} must parse back to usage {usage}"
            );
            assert_eq!(
                name_for_usage(usage),
                *name,
                "usage {usage} must be named {name}"
            );
        }
    }

    /// The numpad keys are the ones that bit the owner: the card said
    /// "KeypadStar" but the remap was still injecting the previous key.
    #[test]
    fn a_keypad_binding_keeps_its_identity_through_expression_and_parse() {
        for expression in ["KeypadStar", "KeypadMinus", "KeypadPlus", "KeypadSlash"] {
            let action = GAction::parse(expression).unwrap();
            assert!(matches!(action, GAction::Key { .. }));
            assert_eq!(action.expression(), expression);
            assert_eq!(action.label(), expression);
            assert_eq!(
                GAction::parse(&action.expression()).unwrap(),
                action,
                "{expression} must survive the round trip the remap uses"
            );
        }
        assert_eq!(
            GAction::parse("KeypadStar").unwrap(),
            GAction::Key { usage: 85 }
        );
    }

    #[test]
    fn bad_chord_is_an_error() {
        assert!(GAction::parse("cmd+notakey").is_err());
        assert!(GAction::parse("hyper+a").is_err());
    }

    fn gkey_report(byte: usize, value: u8) -> [u8; 64] {
        let mut report = [0u8; 64];
        report[0] = GKEY_REPORT_ID;
        if let Some(slot) = report.get_mut(byte) {
            *slot = value;
        }
        report
    }

    #[test]
    fn each_gkey_bit_decodes_to_its_own_index() {
        for index in 0..GKEY_COUNT {
            let bit = FIRST_GKEY_BIT + index;
            let keys = decode_report(&gkey_report(REPORT_ID_BYTES + bit / 8, 1 << (bit % 8)))
                .expect("a 0x03 report must decode");
            let mut expected = [false; GKEY_COUNT];
            expected[index] = true;
            assert_eq!(keys, expected, "firmware bit {bit} must be G{}", index + 1);
        }
    }

    #[test]
    fn a_zero_report_means_no_gkey_is_pressed() {
        assert_eq!(
            decode_report(&gkey_report(REPORT_ID_BYTES + FIRST_GKEY_BIT / 8, 0)),
            Some([false; GKEY_COUNT])
        );
    }

    #[test]
    fn all_six_gkeys_decode_together_from_byte_sixteen() {
        // Bits 120-125 live in the low six bits of byte 16 (after the report
        // ID). Writing the whole report this way pins the offset, not just the
        // per-bit loop above.
        let mut report = [0u8; 64];
        report[0] = GKEY_REPORT_ID;
        report[16] = 0b0011_1111;
        assert_eq!(decode_report(&report), Some([true; GKEY_COUNT]));
    }

    #[test]
    fn reports_that_are_not_the_corsair_input_report_are_filtered_out() {
        for command in [0x00u8, 0x01, 0x02, 0x04, 0x07, 0x40, 0xff] {
            let mut report = [0xffu8; 64];
            report[0] = command;
            assert_eq!(decode_report(&report), None, "command {command:#04x}");
        }
        assert_eq!(decode_report(&[]), None);
    }

    #[test]
    fn a_short_gkey_report_does_not_panic_or_fabricate_presses() {
        let report = [GKEY_REPORT_ID];
        assert_eq!(decode_report(&report), Some([false; GKEY_COUNT]));
    }
}
