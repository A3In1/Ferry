//! Key codes for FSP2 (P9): keys travel as USB HID usages (keyboard page 0x07) and each OS maps
//! them to its own codes: Linux evdev (X11 keycode = evdev + 8), Windows set-1 scan codes
//! (0xE0xx = extended), macOS virtual key codes (kVK_*). `0` / `None` = no such key there.

/// (HID usage, evdev, Windows scan code, macOS kVK). Mac has no Menu key or Pause.
const KEYS: &[(u16, u16, u16, Option<u16>)] = &[
    // letters
    (0x04, 30, 0x1E, Some(0x00)),
    (0x05, 48, 0x30, Some(0x0B)),
    (0x06, 46, 0x2E, Some(0x08)),
    (0x07, 32, 0x20, Some(0x02)),
    (0x08, 18, 0x12, Some(0x0E)),
    (0x09, 33, 0x21, Some(0x03)),
    (0x0A, 34, 0x22, Some(0x05)),
    (0x0B, 35, 0x23, Some(0x04)),
    (0x0C, 23, 0x17, Some(0x22)),
    (0x0D, 36, 0x24, Some(0x26)),
    (0x0E, 37, 0x25, Some(0x28)),
    (0x0F, 38, 0x26, Some(0x25)),
    (0x10, 50, 0x32, Some(0x2E)),
    (0x11, 49, 0x31, Some(0x2D)),
    (0x12, 24, 0x18, Some(0x1F)),
    (0x13, 25, 0x19, Some(0x23)),
    (0x14, 16, 0x10, Some(0x0C)),
    (0x15, 19, 0x13, Some(0x0F)),
    (0x16, 31, 0x1F, Some(0x01)),
    (0x17, 20, 0x14, Some(0x11)),
    (0x18, 22, 0x16, Some(0x20)),
    (0x19, 47, 0x2F, Some(0x09)),
    (0x1A, 17, 0x11, Some(0x0D)),
    (0x1B, 45, 0x2D, Some(0x07)),
    (0x1C, 21, 0x15, Some(0x10)),
    (0x1D, 44, 0x2C, Some(0x06)),
    // digits 1…9, 0
    (0x1E, 2, 0x02, Some(0x12)),
    (0x1F, 3, 0x03, Some(0x13)),
    (0x20, 4, 0x04, Some(0x14)),
    (0x21, 5, 0x05, Some(0x15)),
    (0x22, 6, 0x06, Some(0x17)),
    (0x23, 7, 0x07, Some(0x16)),
    (0x24, 8, 0x08, Some(0x1A)),
    (0x25, 9, 0x09, Some(0x1C)),
    (0x26, 10, 0x0A, Some(0x19)),
    (0x27, 11, 0x0B, Some(0x1D)),
    // enter, escape, backspace, tab, space
    (0x28, 28, 0x1C, Some(0x24)),
    (0x29, 1, 0x01, Some(0x35)),
    (0x2A, 14, 0x0E, Some(0x33)),
    (0x2B, 15, 0x0F, Some(0x30)),
    (0x2C, 57, 0x39, Some(0x31)),
    // - = [ ] \ ; ' ` , . /
    (0x2D, 12, 0x0C, Some(0x1B)),
    (0x2E, 13, 0x0D, Some(0x18)),
    (0x2F, 26, 0x1A, Some(0x21)),
    (0x30, 27, 0x1B, Some(0x1E)),
    (0x31, 43, 0x2B, Some(0x2A)),
    (0x33, 39, 0x27, Some(0x29)),
    (0x34, 40, 0x28, Some(0x27)),
    (0x35, 41, 0x29, Some(0x32)),
    (0x36, 51, 0x33, Some(0x2B)),
    (0x37, 52, 0x34, Some(0x2F)),
    (0x38, 53, 0x35, Some(0x2C)),
    (0x39, 58, 0x3A, Some(0x39)), // caps lock
    // F1…F12
    (0x3A, 59, 0x3B, Some(0x7A)),
    (0x3B, 60, 0x3C, Some(0x78)),
    (0x3C, 61, 0x3D, Some(0x63)),
    (0x3D, 62, 0x3E, Some(0x76)),
    (0x3E, 63, 0x3F, Some(0x60)),
    (0x3F, 64, 0x40, Some(0x61)),
    (0x40, 65, 0x41, Some(0x62)),
    (0x41, 66, 0x42, Some(0x64)),
    (0x42, 67, 0x43, Some(0x65)),
    (0x43, 68, 0x44, Some(0x6D)),
    (0x44, 87, 0x57, Some(0x67)),
    (0x45, 88, 0x58, Some(0x6F)),
    // print screen (F13 on a Mac), scroll lock (F14), pause (F15)
    (0x46, 99, 0xE037, Some(0x69)),
    (0x47, 70, 0x46, Some(0x6B)),
    (0x48, 119, 0, Some(0x71)),
    // insert (Help), home, page up, delete, end, page down
    (0x49, 110, 0xE052, Some(0x72)),
    (0x4A, 102, 0xE047, Some(0x73)),
    (0x4B, 104, 0xE049, Some(0x74)),
    (0x4C, 111, 0xE053, Some(0x75)),
    (0x4D, 107, 0xE04F, Some(0x77)),
    (0x4E, 109, 0xE051, Some(0x79)),
    // right, left, down, up
    (0x4F, 106, 0xE04D, Some(0x7C)),
    (0x50, 105, 0xE04B, Some(0x7B)),
    (0x51, 108, 0xE050, Some(0x7D)),
    (0x52, 103, 0xE048, Some(0x7E)),
    // keypad: num lock (Clear), / * - + enter 1…9 0 .
    (0x53, 69, 0x45, Some(0x47)),
    (0x54, 98, 0xE035, Some(0x4B)),
    (0x55, 55, 0x37, Some(0x43)),
    (0x56, 74, 0x4A, Some(0x4E)),
    (0x57, 78, 0x4E, Some(0x45)),
    (0x58, 96, 0xE01C, Some(0x4C)),
    (0x59, 79, 0x4F, Some(0x53)),
    (0x5A, 80, 0x50, Some(0x54)),
    (0x5B, 81, 0x51, Some(0x55)),
    (0x5C, 75, 0x4B, Some(0x56)),
    (0x5D, 76, 0x4C, Some(0x57)),
    (0x5E, 77, 0x4D, Some(0x58)),
    (0x5F, 71, 0x47, Some(0x59)),
    (0x60, 72, 0x48, Some(0x5B)),
    (0x61, 73, 0x49, Some(0x5C)),
    (0x62, 82, 0x52, Some(0x52)),
    (0x63, 83, 0x53, Some(0x41)),
    // the ISO key next to left shift, menu, keypad =
    (0x64, 86, 0x56, Some(0x0A)),
    (0x65, 127, 0xE05D, None),
    (0x67, 117, 0x59, Some(0x51)),
    // modifiers: left ctrl, shift, alt/option, GUI/command/windows; then the right ones
    (0xE0, 29, 0x1D, Some(0x3B)),
    (0xE1, 42, 0x2A, Some(0x38)),
    (0xE2, 56, 0x38, Some(0x3A)),
    (0xE3, 125, 0xE05B, Some(0x37)),
    (0xE4, 97, 0xE01D, Some(0x3E)),
    (0xE5, 54, 0x36, Some(0x3C)),
    (0xE6, 100, 0xE038, Some(0x3D)),
    (0xE7, 126, 0xE05C, Some(0x36)),
    // media (phone as a remote): mute, volume up, volume down are on the keyboard page
    (0x7F, 113, 0xE020, Some(0x4A)),
    (0x80, 115, 0xE030, Some(0x48)),
    (0x81, 114, 0xE02E, Some(0x49)),
    // Ferry's own codes in the page's reserved range, for the consumer keys: play/pause, next,
    // previous. macOS has no key codes for these (they're system events), so none there.
    (MEDIA_PLAY_PAUSE, 164, 0xE022, None),
    (MEDIA_NEXT, 163, 0xE019, None),
    (MEDIA_PREVIOUS, 165, 0xE010, None),
];

/// Ferry's codes for media keys that the HID keyboard page lacks (in its reserved range).
pub const MEDIA_PLAY_PAUSE: u16 = 0xF0;
pub const MEDIA_NEXT: u16 = 0xF1;
pub const MEDIA_PREVIOUS: u16 = 0xF2;
/// Keyboard-page media keys.
pub const MUTE: u16 = 0x7F;
pub const VOLUME_UP: u16 = 0x80;
pub const VOLUME_DOWN: u16 = 0x81;

/// Windows virtual-key codes for the media keys: SendInput turns these into the system's media
/// actions, which their scan codes alone don't do reliably.
pub fn hid_to_win_media_vk(hid: u16) -> Option<u16> {
    Some(match hid {
        MUTE => 0xAD,
        VOLUME_DOWN => 0xAE,
        VOLUME_UP => 0xAF,
        MEDIA_NEXT => 0xB0,
        MEDIA_PREVIOUS => 0xB1,
        MEDIA_PLAY_PAUSE => 0xB3,
        _ => return None,
    })
}

/// The key and modifiers that type `c` on a US layout (the phone's keyboard as a remote). Other
/// layouts get the same physical keys, so some symbols differ there; `None` = no such key.
pub fn char_to_hid(c: char) -> Option<(u16, u8)> {
    const SHIFT: u8 = MOD_LSHIFT;
    Some(match c {
        'a'..='z' => (0x04 + (c as u16 - 'a' as u16), 0),
        'A'..='Z' => (0x04 + (c as u16 - 'A' as u16), SHIFT),
        '1'..='9' => (0x1E + (c as u16 - '1' as u16), 0),
        '0' => (0x27, 0),
        '\n' => (0x28, 0),
        '\t' => (0x2B, 0),
        ' ' => (0x2C, 0),
        '-' => (0x2D, 0),
        '_' => (0x2D, SHIFT),
        '=' => (0x2E, 0),
        '+' => (0x2E, SHIFT),
        '[' => (0x2F, 0),
        '{' => (0x2F, SHIFT),
        ']' => (0x30, 0),
        '}' => (0x30, SHIFT),
        '\\' => (0x31, 0),
        '|' => (0x31, SHIFT),
        ';' => (0x33, 0),
        ':' => (0x33, SHIFT),
        '\'' => (0x34, 0),
        '"' => (0x34, SHIFT),
        '`' => (0x35, 0),
        '~' => (0x35, SHIFT),
        ',' => (0x36, 0),
        '<' => (0x36, SHIFT),
        '.' => (0x37, 0),
        '>' => (0x37, SHIFT),
        '/' => (0x38, 0),
        '?' => (0x38, SHIFT),
        '!' => (0x1E, SHIFT),
        '@' => (0x1F, SHIFT),
        '#' => (0x20, SHIFT),
        '$' => (0x21, SHIFT),
        '%' => (0x22, SHIFT),
        '^' => (0x23, SHIFT),
        '&' => (0x24, SHIFT),
        '*' => (0x25, SHIFT),
        '(' => (0x26, SHIFT),
        ')' => (0x27, SHIFT),
        _ => return None,
    })
}

/// HID modifier bits, as in the boot keyboard report.
pub const MOD_LCTRL: u8 = 0x01;
pub const MOD_LSHIFT: u8 = 0x02;
pub const MOD_LALT: u8 = 0x04;
pub const MOD_LGUI: u8 = 0x08;
pub const MOD_RCTRL: u8 = 0x10;
pub const MOD_RSHIFT: u8 = 0x20;
pub const MOD_RALT: u8 = 0x40;
pub const MOD_RGUI: u8 = 0x80;

/// The modifier bit of a modifier key's usage, else 0.
pub fn modifier_bit(hid: u16) -> u8 {
    if (0xE0..=0xE7).contains(&hid) {
        1 << (hid - 0xE0)
    } else {
        0
    }
}

fn row(
    f: impl Fn(&(u16, u16, u16, Option<u16>)) -> bool,
) -> Option<&'static (u16, u16, u16, Option<u16>)> {
    KEYS.iter().find(|r| f(r))
}

pub fn hid_to_evdev(hid: u16) -> Option<u16> {
    row(|r| r.0 == hid).map(|r| r.1)
}

pub fn evdev_to_hid(code: u16) -> Option<u16> {
    row(|r| r.1 == code).map(|r| r.0)
}

/// Set-1 scan code; extended keys carry 0xE0 in the high byte.
pub fn hid_to_win_scan(hid: u16) -> Option<u16> {
    row(|r| r.0 == hid).map(|r| r.2).filter(|&s| s != 0)
}

/// From a Windows scan code and its extended flag (LLKHF_EXTENDED).
pub fn win_scan_to_hid(scan: u16, extended: bool) -> Option<u16> {
    let s = if extended {
        0xE000 | (scan & 0xFF)
    } else {
        scan & 0xFF
    };
    row(|r| r.2 == s && s != 0).map(|r| r.0)
}

pub fn hid_to_mac(hid: u16) -> Option<u16> {
    row(|r| r.0 == hid).and_then(|r| r.3)
}

pub fn mac_to_hid(kvk: u16) -> Option<u16> {
    row(|r| r.3 == Some(kvk)).map(|r| r.0)
}

/// Every key in the table (HID usages).
pub fn all() -> impl Iterator<Item = u16> {
    KEYS.iter().map(|r| r.0)
}

/// Android KeyEvent key codes (P10: the remote-phone server types these).
pub fn hid_to_android(hid: u16) -> Option<u16> {
    Some(match hid {
        0x04..=0x1D => 29 + (hid - 0x04), // A…Z
        0x1E..=0x26 => 8 + (hid - 0x1E),  // 1…9
        0x27 => 7,                        // 0
        0x28 => 66,                       // enter
        0x29 => 111,                      // escape
        0x2A => 67,                       // backspace (DEL)
        0x2B => 61,
        0x2C => 62,
        0x2D => 69,
        0x2E => 70,
        0x2F => 71,
        0x30 => 72,
        0x31 => 73,
        0x33 => 74,
        0x34 => 75,
        0x35 => 68,
        0x36 => 55,
        0x37 => 56,
        0x38 => 76,
        0x39 => 115,                       // caps lock
        0x3A..=0x45 => 131 + (hid - 0x3A), // F1…F12
        0x46 => 120,                       // print screen (SYSRQ)
        0x47 => 116,
        0x48 => 121,
        0x49 => 124,
        0x4A => 122, // home (MOVE_HOME)
        0x4B => 92,
        0x4C => 112, // delete (FORWARD_DEL)
        0x4D => 123,
        0x4E => 93,
        0x4F => 22,
        0x50 => 21,
        0x51 => 20,
        0x52 => 19,
        0x53 => 143,
        0x54 => 154,
        0x55 => 155,
        0x56 => 156,
        0x57 => 157,
        0x58 => 160,
        0x59..=0x61 => 145 + (hid - 0x59), // keypad 1…9
        0x62 => 144,
        0x63 => 158,
        0x65 => 82, // menu
        0x67 => 161,
        0xE0 => 113,
        0xE1 => 59,
        0xE2 => 57,
        0xE3 => 117,
        0xE4 => 114,
        0xE5 => 60,
        0xE6 => 58,
        0xE7 => 118,
        MUTE => 164,
        VOLUME_UP => 24,
        VOLUME_DOWN => 25,
        MEDIA_PLAY_PAUSE => 85,
        MEDIA_NEXT => 87,
        MEDIA_PREVIOUS => 88,
        _ => return None,
    })
}

/// Android meta state for HID modifier bits.
pub fn android_meta(modifiers: u8) -> u32 {
    let mut m = 0;
    if modifiers & MOD_LSHIFT != 0 {
        m |= 0x1 | 0x40;
    }
    if modifiers & MOD_RSHIFT != 0 {
        m |= 0x1 | 0x80;
    }
    if modifiers & MOD_LALT != 0 {
        m |= 0x2 | 0x10;
    }
    if modifiers & MOD_RALT != 0 {
        m |= 0x2 | 0x20;
    }
    if modifiers & MOD_LCTRL != 0 {
        m |= 0x1000 | 0x2000;
    }
    if modifiers & MOD_RCTRL != 0 {
        m |= 0x1000 | 0x4000;
    }
    if modifiers & MOD_LGUI != 0 {
        m |= 0x10000 | 0x20000;
    }
    if modifiers & MOD_RGUI != 0 {
        m |= 0x10000 | 0x40000;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_code_is_unique_and_round_trips() {
        let (mut hid, mut ev, mut win, mut mac) = (
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
            HashSet::new(),
        );
        for &(h, e, w, m) in KEYS {
            assert!(hid.insert(h), "hid {h:#x} twice");
            assert!(ev.insert(e), "evdev {e} twice");
            if w != 0 {
                assert!(win.insert(w), "scan {w:#x} twice");
                assert_eq!(win_scan_to_hid(w & 0xFF, w & 0xE000 != 0), Some(h));
            }
            if let Some(m) = m {
                assert!(mac.insert(m), "kVK {m:#x} twice");
                assert_eq!(mac_to_hid(m), Some(h));
            }
            assert_eq!(evdev_to_hid(e), Some(h));
            assert_eq!(hid_to_evdev(h), Some(e));
        }
    }

    #[test]
    fn typed_characters() {
        assert_eq!(char_to_hid('a'), Some((0x04, 0)));
        assert_eq!(char_to_hid('Z'), Some((0x1D, MOD_LSHIFT)));
        assert_eq!(char_to_hid('0'), Some((0x27, 0)));
        assert_eq!(char_to_hid('@'), Some((0x1F, MOD_LSHIFT)));
        assert_eq!(char_to_hid('\n'), Some((0x28, 0)));
        assert_eq!(char_to_hid('é'), None);
        // every printable ASCII character has a key that every desktop knows
        for c in ' '..='~' {
            let (hid, _) = char_to_hid(c).unwrap_or_else(|| panic!("{c:?}"));
            assert!(
                hid_to_evdev(hid).is_some() && hid_to_win_scan(hid).is_some(),
                "{c:?}"
            );
        }
        // media keys map on Linux and Windows; volume on the Mac too
        for k in [
            MUTE,
            VOLUME_UP,
            VOLUME_DOWN,
            MEDIA_PLAY_PAUSE,
            MEDIA_NEXT,
            MEDIA_PREVIOUS,
        ] {
            assert!(
                hid_to_evdev(k).is_some() && hid_to_win_scan(k).is_some(),
                "{k:#x}"
            );
        }
        assert_eq!(hid_to_mac(VOLUME_UP), Some(0x48));
        assert_eq!(hid_to_mac(MEDIA_PLAY_PAUSE), None);
    }

    #[test]
    fn known_keys() {
        // A: evdev 30, scan 0x1E, kVK_ANSI_A 0
        assert_eq!(
            (hid_to_evdev(0x04), hid_to_win_scan(0x04), hid_to_mac(0x04)),
            (Some(30), Some(0x1E), Some(0))
        );
        // left arrow is extended on Windows
        assert_eq!(win_scan_to_hid(0x4B, true), Some(0x50));
        assert_eq!(win_scan_to_hid(0x4B, false), Some(0x5C), "keypad 4");
        assert_eq!(hid_to_mac(0xE3), Some(0x37), "left GUI = command");
        assert_eq!(hid_to_win_scan(0x48), None, "pause has no plain scan code");
        assert_eq!(modifier_bit(0xE1), MOD_LSHIFT);
        assert_eq!(modifier_bit(0xE7), MOD_RGUI);
        assert_eq!(modifier_bit(0x04), 0);
        assert!(all().count() > 100);
        assert_eq!(hid_to_android(0x04), Some(29), "KEYCODE_A");
        assert_eq!(hid_to_android(0x1D), Some(54), "KEYCODE_Z");
        assert_eq!(hid_to_android(0x27), Some(7), "KEYCODE_0");
        assert_eq!(hid_to_android(0x45), Some(142), "KEYCODE_F12");
        assert_eq!(hid_to_android(0x61), Some(153), "KEYCODE_NUMPAD_9");
        assert_eq!(
            android_meta(MOD_LSHIFT | MOD_RCTRL),
            0x1 | 0x40 | 0x1000 | 0x4000
        );
        // every key with a desktop code has an Android one, apart from the ISO key and pause
        for h in all() {
            assert!(hid_to_android(h).is_some() || h == 0x64, "{h:#x}");
        }
    }
}
