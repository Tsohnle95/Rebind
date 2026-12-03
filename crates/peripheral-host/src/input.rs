//! Host-side key injection for G-key remapping (macOS).
//!
//! The K95's G-keys are not ordinary HID usages; in software mode they appear
//! as bits 120..125 of the Corsair 0x03 report. Binding them therefore means
//! listening for those bits and posting the chosen macOS key event. This needs
//! Accessibility permission; callers must check `is_trusted` and tell the user
//! rather than silently doing nothing.

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            c_str: *const i8,
            encoding: u32,
        ) -> *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            count: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        static kCFBooleanTrue: *const c_void;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
    }

    /// Ask macOS to show the Accessibility consent prompt for this app. The app
    /// is added to System Settings automatically when the user accepts.
    pub fn request_trust() -> bool {
        const UTF8: u32 = 0x0800_0100;
        unsafe {
            let key = CFStringCreateWithCString(
                std::ptr::null(),
                c"AXTrustedCheckOptionPrompt".as_ptr(),
                UTF8,
            );
            if key.is_null() {
                return false;
            }
            let keys = [key];
            let values = [kCFBooleanTrue];
            let dictionary = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                1,
                std::ptr::addr_of!(kCFTypeDictionaryKeyCallBacks),
                std::ptr::addr_of!(kCFTypeDictionaryValueCallBacks),
            );
            let trusted = if dictionary.is_null() {
                false
            } else {
                let trusted = AXIsProcessTrustedWithOptions(dictionary);
                CFRelease(dictionary);
                trusted
            };
            CFRelease(key);
            trusted
        }
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventPost(tap: u32, event: *const c_void);
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventKeyboardSetUnicodeString(
            event: *mut c_void,
            length: usize,
            unicode_string: *const u16,
        );
        fn CFRelease(value: *const c_void);
    }

    const HID_EVENT_TAP: u32 = 0;

    pub fn is_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    /// Map a HID keyboard usage to a macOS virtual keycode. Only the keys the
    /// app offers as G-key targets are covered.
    /// Inverse of `keycode_for_usage`, used by the capture-a-key UI.
    pub fn usage_for_keycode(keycode: u16) -> Option<u16> {
        (0u16..=255).find(|usage| keycode_for_usage(*usage) == Some(keycode))
    }

    pub fn keycode_for_usage(usage: u16) -> Option<u16> {
        Some(match usage {
            4 => 0,     // A
            5 => 11,    // B
            6 => 8,     // C
            7 => 2,     // D
            8 => 14,    // E
            9 => 3,     // F
            10 => 5,    // G
            11 => 4,    // H
            12 => 34,   // I
            13 => 38,   // J
            14 => 40,   // K
            15 => 37,   // L
            16 => 46,   // M
            17 => 45,   // N
            18 => 31,   // O
            19 => 35,   // P
            20 => 12,   // Q
            21 => 15,   // R
            22 => 1,    // S
            23 => 17,   // T
            24 => 32,   // U
            25 => 9,    // V
            26 => 13,   // W
            27 => 7,    // X
            28 => 16,   // Y
            29 => 6,    // Z
            30 => 18,   // 1
            31 => 19,   // 2
            32 => 20,   // 3
            33 => 21,   // 4
            34 => 23,   // 5
            35 => 22,   // 6
            36 => 26,   // 7
            37 => 28,   // 8
            38 => 25,   // 9
            39 => 29,   // 0
            40 => 36,   // Enter
            41 => 53,   // Esc
            42 => 51,   // Backspace
            43 => 48,   // Tab
            44 => 49,   // Space
            45 => 27,   // minus
            46 => 24,   // equal
            47 => 33,   // [
            48 => 30,   // ]
            49 => 42,   // backslash
            50 => 50,   // grave
            51 => 41,   // ;
            52 => 39,   // '
            54 => 43,   // ,
            55 => 47,   // .
            56 => 44,   // /
            58 => 122,  // F1
            59 => 120,  // F2
            60 => 99,   // F3
            61 => 118,  // F4
            62 => 96,   // F5
            63 => 97,   // F6
            64 => 98,   // F7
            65 => 100,  // F8
            66 => 101,  // F9
            67 => 109,  // F10
            68 => 103,  // F11
            69 => 111,  // F12
            73 => 114,  // Help / Insert
            74 => 115,  // Home
            75 => 116,  // Page Up
            76 => 117,  // Forward Delete
            77 => 119,  // End
            78 => 121,  // Page Down
            79 => 124,  // Right
            80 => 123,  // Left
            81 => 125,  // Down
            82 => 126,  // Up
            83 => 71,   // Num Lock / Clear
            84 => 75,   // Keypad /
            85 => 67,   // Keypad *
            86 => 78,   // Keypad -
            87 => 69,   // Keypad +
            88 => 76,   // Keypad Enter
            89 => 83,   // Keypad 1
            90 => 84,   // Keypad 2
            91 => 85,   // Keypad 3
            92 => 86,   // Keypad 4
            93 => 87,   // Keypad 5
            94 => 88,   // Keypad 6
            95 => 89,   // Keypad 7
            96 => 91,   // Keypad 8
            97 => 92,   // Keypad 9
            98 => 82,   // Keypad 0
            99 => 65,   // Keypad .
            101 => 110, // Menu / Context
            103 => 81,  // Keypad =
            104 => 105, // F13
            105 => 107, // F14
            106 => 113, // F15
            107 => 106, // F16
            108 => 64,  // F17
            109 => 79,  // F18
            110 => 80,  // F19
            111 => 90,  // F20
            224 => 59,  // Left Control
            225 => 56,  // Left Shift
            226 => 58,  // Left Option
            227 => 55,  // Left Command
            228 => 62,  // Right Control
            229 => 60,  // Right Shift
            230 => 61,  // Right Option
            231 => 54,  // Right Command
            57 => 57,   // Caps Lock
            _ => return None,
        })
    }

    // CGEventFlags values.
    const FLAG_SHIFT: u64 = 1 << 17;
    const FLAG_CONTROL: u64 = 1 << 18;
    const FLAG_ALTERNATE: u64 = 1 << 19;
    const FLAG_COMMAND: u64 = 1 << 20;

    pub fn key(usage: u16, down: bool) -> Result<(), String> {
        key_with_flags(usage, down, 0)
    }

    /// Press/release a key with the app's modifier bits:
    /// 1 = Command, 2 = Control, 4 = Option, 8 = Shift.
    pub fn key_with_flags(usage: u16, down: bool, modifiers: u8) -> Result<(), String> {
        let keycode = keycode_for_usage(usage)
            .ok_or_else(|| format!("usage {usage:#04x} has no macOS keycode mapping"))?;
        let mut flags = 0u64;
        if modifiers & 1 != 0 {
            flags |= FLAG_COMMAND;
        }
        if modifiers & 2 != 0 {
            flags |= FLAG_CONTROL;
        }
        if modifiers & 4 != 0 {
            flags |= FLAG_ALTERNATE;
        }
        if modifiers & 8 != 0 {
            flags |= FLAG_SHIFT;
        }
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down);
            if event.is_null() {
                return Err("could not create the key event".into());
            }
            if flags != 0 {
                CGEventSetFlags(event, flags);
            }
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event);
        }
        Ok(())
    }

    /// Type a string through a single Unicode keyboard event.
    pub fn text(text: &str) -> Result<(), String> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.is_empty() {
            return Ok(());
        }
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), 0, true);
            if event.is_null() {
                return Err("could not create the text event".into());
            }
            CGEventKeyboardSetUnicodeString(event, utf16.len(), utf16.as_ptr());
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event);
            let up = CGEventCreateKeyboardEvent(std::ptr::null(), 0, false);
            if !up.is_null() {
                CGEventPost(HID_EVENT_TAP, up);
                CFRelease(up);
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    is_trusted, key, key_with_flags, keycode_for_usage, request_trust, text, usage_for_keycode,
};

#[cfg(not(target_os = "macos"))]
pub fn is_trusted() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn request_trust() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn key(_usage: u16, _down: bool) -> Result<(), String> {
    Err("key injection is macOS-only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn key_with_flags(_usage: u16, _down: bool, _modifiers: u8) -> Result<(), String> {
    Err("key injection is macOS-only".into())
}

#[cfg(not(target_os = "macos"))]
pub fn usage_for_keycode(_keycode: u16) -> Option<u16> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn text(_text: &str) -> Result<(), String> {
    Err("text injection is macOS-only".into())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn navigation_keys_map_to_hid_usages() {
        assert_eq!(usage_for_keycode(116), Some(75)); // Page Up
        assert_eq!(usage_for_keycode(121), Some(78)); // Page Down
        assert_eq!(usage_for_keycode(115), Some(74)); // Home
        assert_eq!(usage_for_keycode(119), Some(77)); // End
        assert_eq!(usage_for_keycode(114), Some(73)); // Insert/Help
        assert_eq!(usage_for_keycode(117), Some(76)); // Forward Delete
        assert_eq!(usage_for_keycode(123), Some(80)); // Left
        assert_eq!(usage_for_keycode(124), Some(79)); // Right
        assert_eq!(usage_for_keycode(125), Some(81)); // Down
        assert_eq!(usage_for_keycode(126), Some(82)); // Up
    }

    #[test]
    fn numpad_and_modifier_keys_map() {
        assert_eq!(usage_for_keycode(76), Some(88)); // Keypad Enter
        assert_eq!(usage_for_keycode(82), Some(98)); // Keypad 0
        assert_eq!(usage_for_keycode(65), Some(99)); // Keypad .
        assert_eq!(usage_for_keycode(56), Some(225)); // Left Shift
        assert_eq!(usage_for_keycode(59), Some(224)); // Left Control
        assert_eq!(usage_for_keycode(58), Some(226)); // Left Option
        assert_eq!(usage_for_keycode(55), Some(227)); // Left Command
        assert_eq!(usage_for_keycode(57), Some(57)); // Caps Lock
    }
}
