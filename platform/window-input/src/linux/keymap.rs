//! Translation between SDL3 physical scancodes / keycodes and Win32 virtual-key (`VK_*`) codes
//! expected by `DesktopEvent::{KeyDown, KeyUp}` and `DesktopWindow::is_foreground_key_down`.

// Win32 virtual-key constants matched by Desktop Studio, Render, and Game Runtime.
pub const VK_BACK: usize = 0x08;
pub const VK_TAB: usize = 0x09;
pub const VK_RETURN: usize = 0x0D;
pub const VK_SHIFT: usize = 0x10;
pub const VK_CONTROL: usize = 0x11;
pub const VK_MENU: usize = 0x12;
pub const VK_ESCAPE: usize = 0x1B;
pub const VK_SPACE: usize = 0x20;
pub const VK_PRIOR: usize = 0x21;
pub const VK_NEXT: usize = 0x22;
pub const VK_END: usize = 0x23;
pub const VK_HOME: usize = 0x24;
pub const VK_LEFT: usize = 0x25;
pub const VK_UP: usize = 0x26;
pub const VK_RIGHT: usize = 0x27;
pub const VK_DOWN: usize = 0x28;
pub const VK_DELETE: usize = 0x2E;
pub const VK_ADD: usize = 0x6B;
pub const VK_SUBTRACT: usize = 0x6D;
pub const VK_F1: usize = 0x70;
pub const VK_OEM_PLUS: usize = 0xBB;
pub const VK_OEM_MINUS: usize = 0xBD;
pub const VK_OEM_4: usize = 0xDB; // '['
pub const VK_OEM_6: usize = 0xDD; // ']'

// SDL3 USB HID scancodes (`SDL_Scancode`).
pub const SDL_SCANCODE_A: u32 = 4;
pub const SDL_SCANCODE_Z: u32 = 29;
pub const SDL_SCANCODE_1: u32 = 30;
pub const SDL_SCANCODE_9: u32 = 38;
pub const SDL_SCANCODE_0: u32 = 39;
pub const SDL_SCANCODE_RETURN: u32 = 40;
pub const SDL_SCANCODE_ESCAPE: u32 = 41;
pub const SDL_SCANCODE_BACKSPACE: u32 = 42;
pub const SDL_SCANCODE_TAB: u32 = 43;
pub const SDL_SCANCODE_SPACE: u32 = 44;
pub const SDL_SCANCODE_MINUS: u32 = 45;
pub const SDL_SCANCODE_EQUALS: u32 = 46;
pub const SDL_SCANCODE_LEFTBRACKET: u32 = 47;
pub const SDL_SCANCODE_RIGHTBRACKET: u32 = 48;
pub const SDL_SCANCODE_F1: u32 = 58;
pub const SDL_SCANCODE_F12: u32 = 69;
pub const SDL_SCANCODE_HOME: u32 = 74;
pub const SDL_SCANCODE_PAGEUP: u32 = 75;
pub const SDL_SCANCODE_DELETE: u32 = 76;
pub const SDL_SCANCODE_END: u32 = 77;
pub const SDL_SCANCODE_PAGEDOWN: u32 = 78;
pub const SDL_SCANCODE_RIGHT: u32 = 79;
pub const SDL_SCANCODE_LEFT: u32 = 80;
pub const SDL_SCANCODE_DOWN: u32 = 81;
pub const SDL_SCANCODE_UP: u32 = 82;
pub const SDL_SCANCODE_KP_MINUS: u32 = 86;
pub const SDL_SCANCODE_KP_PLUS: u32 = 87;
pub const SDL_SCANCODE_KP_ENTER: u32 = 88;
pub const SDL_SCANCODE_LCTRL: u32 = 224;
pub const SDL_SCANCODE_LSHIFT: u32 = 225;
pub const SDL_SCANCODE_LALT: u32 = 226;
pub const SDL_SCANCODE_RCTRL: u32 = 228;
pub const SDL_SCANCODE_RSHIFT: u32 = 229;
pub const SDL_SCANCODE_RALT: u32 = 230;

/// Translate an SDL3 `SDL_Scancode` to its Win32 virtual-key code (`VK_*`).
pub const fn scancode_to_vk(scancode: u32) -> Option<usize> {
    match scancode {
        SDL_SCANCODE_A..=SDL_SCANCODE_Z => Some(0x41 + (scancode - SDL_SCANCODE_A) as usize),
        SDL_SCANCODE_1..=SDL_SCANCODE_9 => Some(0x31 + (scancode - SDL_SCANCODE_1) as usize),
        SDL_SCANCODE_0 => Some(0x30),
        SDL_SCANCODE_F1..=SDL_SCANCODE_F12 => Some(VK_F1 + (scancode - SDL_SCANCODE_F1) as usize),
        SDL_SCANCODE_RETURN | SDL_SCANCODE_KP_ENTER => Some(VK_RETURN),
        SDL_SCANCODE_ESCAPE => Some(VK_ESCAPE),
        SDL_SCANCODE_BACKSPACE => Some(VK_BACK),
        SDL_SCANCODE_TAB => Some(VK_TAB),
        SDL_SCANCODE_SPACE => Some(VK_SPACE),
        SDL_SCANCODE_MINUS => Some(VK_OEM_MINUS),
        SDL_SCANCODE_EQUALS => Some(VK_OEM_PLUS),
        SDL_SCANCODE_LEFTBRACKET => Some(VK_OEM_4),
        SDL_SCANCODE_RIGHTBRACKET => Some(VK_OEM_6),
        SDL_SCANCODE_HOME => Some(VK_HOME),
        SDL_SCANCODE_PAGEUP => Some(VK_PRIOR),
        SDL_SCANCODE_DELETE => Some(VK_DELETE),
        SDL_SCANCODE_END => Some(VK_END),
        SDL_SCANCODE_PAGEDOWN => Some(VK_NEXT),
        SDL_SCANCODE_RIGHT => Some(VK_RIGHT),
        SDL_SCANCODE_LEFT => Some(VK_LEFT),
        SDL_SCANCODE_DOWN => Some(VK_DOWN),
        SDL_SCANCODE_UP => Some(VK_UP),
        SDL_SCANCODE_KP_MINUS => Some(VK_SUBTRACT),
        SDL_SCANCODE_KP_PLUS => Some(VK_ADD),
        SDL_SCANCODE_LCTRL | SDL_SCANCODE_RCTRL => Some(VK_CONTROL),
        SDL_SCANCODE_LSHIFT | SDL_SCANCODE_RSHIFT => Some(VK_SHIFT),
        SDL_SCANCODE_LALT | SDL_SCANCODE_RALT => Some(VK_MENU),
        _ => None,
    }
}

/// Fallback translation from an ASCII SDL3 `SDL_Keycode` when `scancode == 0`.
pub const fn keycode_to_vk(keycode: u32) -> Option<usize> {
    match keycode {
        0x61..=0x7A => Some((keycode - 0x20) as usize), // 'a'..'z' -> 'A'..'Z'
        0x41..=0x5A => Some(keycode as usize),          // 'A'..'Z'
        0x30..=0x39 => Some(keycode as usize),          // '0'..'9'
        0x08 => Some(VK_BACK),
        0x09 => Some(VK_TAB),
        0x0D => Some(VK_RETURN),
        0x1B => Some(VK_ESCAPE),
        0x20 => Some(VK_SPACE),
        0x2D => Some(VK_OEM_MINUS),       // '-'
        0x3D | 0x2B => Some(VK_OEM_PLUS), // '=' / '+'
        0x5B => Some(VK_OEM_4),           // '['
        0x5D => Some(VK_OEM_6),           // ']'
        0x7F => Some(VK_DELETE),
        _ => None,
    }
}

/// Translate an SDL3 keyboard event `(scancode, keycode)` pair to a Win32 VK code.
pub const fn sdl_key_to_vk(scancode: u32, keycode: u32) -> Option<usize> {
    if let Some(vk) = scancode_to_vk(scancode) {
        return Some(vk);
    }
    if scancode == 0 {
        return keycode_to_vk(keycode);
    }
    None
}

/// The virtual-key code of a key event, for interfaces.
///
/// The keycode comes first here, so that shortcuts follow the letters printed
/// on the keyboard: Ctrl+Z is where Z is on a German keyboard. SDL has already
/// turned number pad keys into digits or arrows, and letters of other scripts
/// into Latin ones. Punctuation has the code it has on a US keyboard.
pub const fn ui_key_to_vk(scancode: u32, keycode: u32) -> Option<u32> {
    const FROM_SCANCODE: u32 = 1 << 30;
    if keycode & FROM_SCANCODE != 0 {
        return ui_scancode_to_vk(keycode & !FROM_SCANCODE);
    }
    match keycode {
        0x61..=0x7A => Some(keycode - 0x20),
        0x41..=0x5A | 0x30..=0x39 => Some(keycode),
        0x3B => Some(0xBA),        // ;
        0x3D | 0x2B => Some(0xBB), // = +
        0x2C => Some(0xBC),        // ,
        0x2D => Some(0xBD),        // -
        0x2E => Some(0xBE),        // .
        0x2F => Some(0xBF),        // /
        0x60 => Some(0xC0),        // `
        0x5B => Some(0xDB),        // [
        0x5C => Some(0xDC),        // \
        0x5D => Some(0xDD),        // ]
        0x27 => Some(0xDE),        // '
        0x2A => Some(0x6A),        // *
        _ => ui_scancode_to_vk(scancode),
    }
}

const fn ui_scancode_to_vk(scancode: u32) -> Option<u32> {
    Some(match scancode {
        49 | 50 => 0xDC,
        51 => 0xBA,
        52 => 0xDE,
        53 => 0xC0,
        54 => 0xBC,
        55 => 0xBE,
        56 => 0xBF,
        57 => 0x14, // Caps Lock
        70 => 0x2C, // Print Screen
        71 => 0x91, // Scroll Lock
        72 => 0x13, // Pause
        73 => 0x2D, // Insert
        83 => 0x90, // Num Lock
        84 => 0x6F, // number pad / * and .
        85 => 0x6A,
        99 => 0x6E,
        89..=97 => 0x61 + scancode - 89, // number pad 1 to 9
        98 => 0x60,
        100 => 0xE2,
        101 => 0x5D,                        // menu key
        104..=115 => 0x7C + scancode - 104, // F13 to F24
        227 => 0x5B,
        231 => 0x5C,
        _ => match scancode_to_vk(scancode) {
            Some(vk) => vk as u32,
            None => return None,
        },
    })
}

/// Reverse lookup from a Win32 VK code to the matching SDL3 scancode(s), used for
/// `DesktopWindow::is_foreground_key_down`.
pub fn vk_to_scancodes(vk: i32) -> &'static [u32] {
    if vk < 0 {
        return &[];
    }
    match vk as usize {
        0x41 => &[SDL_SCANCODE_A],
        0x42 => &[SDL_SCANCODE_A + 1],
        0x43 => &[SDL_SCANCODE_A + 2],
        0x44 => &[SDL_SCANCODE_A + 3],
        0x45 => &[SDL_SCANCODE_A + 4],
        0x46 => &[SDL_SCANCODE_A + 5],
        0x47 => &[SDL_SCANCODE_A + 6],
        0x48 => &[SDL_SCANCODE_A + 7],
        0x49 => &[SDL_SCANCODE_A + 8],
        0x4A => &[SDL_SCANCODE_A + 9],
        0x4B => &[SDL_SCANCODE_A + 10],
        0x4C => &[SDL_SCANCODE_A + 11],
        0x4D => &[SDL_SCANCODE_A + 12],
        0x4E => &[SDL_SCANCODE_A + 13],
        0x4F => &[SDL_SCANCODE_A + 14],
        0x50 => &[SDL_SCANCODE_A + 15],
        0x51 => &[SDL_SCANCODE_A + 16],
        0x52 => &[SDL_SCANCODE_A + 17],
        0x53 => &[SDL_SCANCODE_A + 18],
        0x54 => &[SDL_SCANCODE_A + 19],
        0x55 => &[SDL_SCANCODE_A + 20],
        0x56 => &[SDL_SCANCODE_A + 21],
        0x57 => &[SDL_SCANCODE_A + 22],
        0x58 => &[SDL_SCANCODE_A + 23],
        0x59 => &[SDL_SCANCODE_A + 24],
        0x5A => &[SDL_SCANCODE_A + 25],
        0x30 => &[SDL_SCANCODE_0],
        0x31 => &[SDL_SCANCODE_1],
        0x32 => &[SDL_SCANCODE_1 + 1],
        0x33 => &[SDL_SCANCODE_1 + 2],
        0x34 => &[SDL_SCANCODE_1 + 3],
        0x35 => &[SDL_SCANCODE_1 + 4],
        0x36 => &[SDL_SCANCODE_1 + 5],
        0x37 => &[SDL_SCANCODE_1 + 6],
        0x38 => &[SDL_SCANCODE_1 + 7],
        0x39 => &[SDL_SCANCODE_1 + 8],
        VK_BACK => &[SDL_SCANCODE_BACKSPACE],
        VK_TAB => &[SDL_SCANCODE_TAB],
        VK_RETURN => &[SDL_SCANCODE_RETURN, SDL_SCANCODE_KP_ENTER],
        VK_SHIFT => &[SDL_SCANCODE_LSHIFT, SDL_SCANCODE_RSHIFT],
        VK_CONTROL => &[SDL_SCANCODE_LCTRL, SDL_SCANCODE_RCTRL],
        VK_MENU => &[SDL_SCANCODE_LALT, SDL_SCANCODE_RALT],
        VK_ESCAPE => &[SDL_SCANCODE_ESCAPE],
        VK_SPACE => &[SDL_SCANCODE_SPACE],
        VK_PRIOR => &[SDL_SCANCODE_PAGEUP],
        VK_NEXT => &[SDL_SCANCODE_PAGEDOWN],
        VK_END => &[SDL_SCANCODE_END],
        VK_HOME => &[SDL_SCANCODE_HOME],
        VK_LEFT => &[SDL_SCANCODE_LEFT],
        VK_UP => &[SDL_SCANCODE_UP],
        VK_RIGHT => &[SDL_SCANCODE_RIGHT],
        VK_DOWN => &[SDL_SCANCODE_DOWN],
        VK_DELETE => &[SDL_SCANCODE_DELETE],
        VK_ADD => &[SDL_SCANCODE_KP_PLUS],
        VK_SUBTRACT => &[SDL_SCANCODE_KP_MINUS],
        0x70 => &[SDL_SCANCODE_F1],
        0x71 => &[SDL_SCANCODE_F1 + 1],
        0x72 => &[SDL_SCANCODE_F1 + 2],
        0x73 => &[SDL_SCANCODE_F1 + 3],
        0x74 => &[SDL_SCANCODE_F1 + 4],
        0x75 => &[SDL_SCANCODE_F1 + 5],
        0x76 => &[SDL_SCANCODE_F1 + 6],
        0x77 => &[SDL_SCANCODE_F1 + 7],
        0x78 => &[SDL_SCANCODE_F1 + 8],
        0x79 => &[SDL_SCANCODE_F1 + 9],
        0x7A => &[SDL_SCANCODE_F1 + 10],
        0x7B => &[SDL_SCANCODE_F1 + 11],
        VK_OEM_PLUS => &[SDL_SCANCODE_EQUALS],
        VK_OEM_MINUS => &[SDL_SCANCODE_MINUS],
        VK_OEM_4 => &[SDL_SCANCODE_LEFTBRACKET],
        VK_OEM_6 => &[SDL_SCANCODE_RIGHTBRACKET],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_and_ascii_keymap_table_exact() {
        // USB HID usages from SDL3/SDL_scancode.h (release-3.4.22) and
        // Win32 VK values. Keep both independent of the translation constants.
        let cases: &[(u32, usize, &str)] = &[
            // Letters A..Z (including every shortcut matched in win32_host.rs:373-417)
            (4, 0x41, "A"),
            (5, 0x42, "B"),
            (6, 0x43, "C"),
            (7, 0x44, "D"),
            (8, 0x45, "E"),
            (9, 0x46, "F"),
            (10, 0x47, "G"),
            (11, 0x48, "H"),
            (12, 0x49, "I"),
            (13, 0x4A, "J"),
            (14, 0x4B, "K"),
            (15, 0x4C, "L"),
            (16, 0x4D, "M"),
            (17, 0x4E, "N"),
            (18, 0x4F, "O"),
            (19, 0x50, "P"),
            (20, 0x51, "Q"),
            (21, 0x52, "R"),
            (22, 0x53, "S"),
            (23, 0x54, "T"),
            (24, 0x55, "U"),
            (25, 0x56, "V"),
            (26, 0x57, "W"),
            (27, 0x58, "X"),
            (28, 0x59, "Y"),
            (29, 0x5A, "Z"),
            // Digits 0..9 (win32_host.rs:368-372)
            (39, 0x30, "0"),
            (30, 0x31, "1"),
            (31, 0x32, "2"),
            (32, 0x33, "3"),
            (33, 0x34, "4"),
            (34, 0x35, "5"),
            (35, 0x36, "6"),
            (36, 0x37, "7"),
            (37, 0x38, "8"),
            (38, 0x39, "9"),
            // Function keys F1..F12 (win32_host.rs:130-131, 419-422)
            (58, 0x70, "F1"),
            (59, 0x71, "F2"),
            (60, 0x72, "F3"),
            (61, 0x73, "F4"),
            (62, 0x74, "F5"),
            (63, 0x75, "F6"),
            (64, 0x76, "F7"),
            (65, 0x77, "F8"),
            (66, 0x78, "F9"),
            (67, 0x79, "F10"),
            (68, 0x7A, "F11"),
            (69, 0x7B, "F12"),
            // Navigation, editing, punctuation, keypad, modifiers (win32_host.rs:126-146, 418-457)
            (42, 0x08, "Backspace"),
            (43, 0x09, "Tab"),
            (40, 0x0D, "Return"),
            (88, 0x0D, "KP_Enter"),
            (41, 0x1B, "Escape"),
            (44, 0x20, "Space"),
            (75, 0x21, "PageUp"),
            (78, 0x22, "PageDown"),
            (77, 0x23, "End"),
            (74, 0x24, "Home"),
            (80, 0x25, "Left"),
            (82, 0x26, "Up"),
            (79, 0x27, "Right"),
            (81, 0x28, "Down"),
            (76, 0x2E, "Delete"),
            (87, 0x6B, "KP_Plus"),
            (86, 0x6D, "KP_Minus"),
            (46, 0xBB, "Equals/Plus"),
            (45, 0xBD, "Minus"),
            (47, 0xDB, "["),
            (48, 0xDD, "]"),
            (225, 0x10, "LShift"),
            (229, 0x10, "RShift"),
            (224, 0x11, "LCtrl"),
            (228, 0x11, "RCtrl"),
            (226, 0x12, "LAlt"),
            (230, 0x12, "RAlt"),
        ];

        for &(scancode, expected_vk, label) in cases {
            assert_eq!(
                scancode_to_vk(scancode),
                Some(expected_vk),
                "scancode mismatch for {label} (scancode={scancode})"
            );
            assert!(
                vk_to_scancodes(expected_vk as i32).contains(&scancode),
                "reverse vk_to_scancodes missing scancode {scancode} for {label} (vk=0x{expected_vk:02X})"
            );
        }

        // Negative control: unmapped scancodes return None.
        assert_eq!(scancode_to_vk(0), None);
        assert_eq!(scancode_to_vk(512), None);
    }

    #[test]
    fn keycode_fallback_only_used_when_scancode_is_zero() {
        assert_eq!(sdl_key_to_vk(0, b'a' as u32), Some(0x41));
        assert_eq!(sdl_key_to_vk(0, b'[' as u32), Some(0xDB));
        assert_eq!(sdl_key_to_vk(4, b'z' as u32), Some(0x41));
        assert_eq!(sdl_key_to_vk(512, b'a' as u32), None);
    }
}
