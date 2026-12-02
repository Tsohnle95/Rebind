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
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventPost(tap: u32, event: *const c_void);
        fn CFRelease(value: *const c_void);
    }

    const HID_EVENT_TAP: u32 = 0;

    pub fn is_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    /// Map a HID keyboard usage to a macOS virtual keycode. Only the keys the
    /// app offers as G-key targets are covered.
    pub fn keycode_for_usage(usage: u16) -> Option<u16> {
        Some(match usage {
            4 => 0,    // A
            5 => 11,   // B
            6 => 8,    // C
            7 => 2,    // D
            8 => 14,   // E
            9 => 3,    // F
            10 => 5,   // G
            11 => 4,   // H
            12 => 34,  // I
            13 => 38,  // J
            14 => 40,  // K
            15 => 37,  // L
            16 => 46,  // M
            17 => 45,  // N
            18 => 31,  // O
            19 => 35,  // P
            20 => 12,  // Q
            21 => 15,  // R
            22 => 1,   // S
            23 => 17,  // T
            24 => 32,  // U
            25 => 9,   // V
            26 => 13,  // W
            27 => 7,   // X
            28 => 16,  // Y
            29 => 6,   // Z
            30 => 18,  // 1
            31 => 19,  // 2
            32 => 20,  // 3
            33 => 21,  // 4
            34 => 23,  // 5
            35 => 22,  // 6
            36 => 26,  // 7
            37 => 28,  // 8
            38 => 25,  // 9
            39 => 29,  // 0
            40 => 36,  // Enter
            41 => 53,  // Esc
            42 => 51,  // Backspace
            43 => 48,  // Tab
            44 => 49,  // Space
            45 => 27,  // minus
            46 => 24,  // equal
            47 => 33,  // [
            48 => 30,  // ]
            49 => 42,  // backslash
            50 => 50,  // grave
            51 => 41,  // ;
            52 => 39,  // '
            54 => 43,  // ,
            55 => 47,  // .
            56 => 44,  // /
            58 => 122, // F1
            59 => 120, // F2
            60 => 99,  // F3
            61 => 118, // F4
            62 => 96,  // F5
            63 => 97,  // F6
            64 => 98,  // F7
            65 => 100, // F8
            66 => 101, // F9
            67 => 109, // F10
            68 => 103, // F11
            69 => 111, // F12
            79 => 124, // Right
            80 => 123, // Left
            81 => 125, // Down
            82 => 126, // Up
            _ => return None,
        })
    }

    pub fn key(usage: u16, down: bool) -> Result<(), String> {
        let keycode = keycode_for_usage(usage)
            .ok_or_else(|| format!("usage {usage:#04x} has no macOS keycode mapping"))?;
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down);
            if event.is_null() {
                return Err("could not create the key event".into());
            }
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub use imp::{is_trusted, key, keycode_for_usage};

#[cfg(not(target_os = "macos"))]
pub fn is_trusted() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
pub fn key(_usage: u16, _down: bool) -> Result<(), String> {
    Err("key injection is macOS-only".into())
}
