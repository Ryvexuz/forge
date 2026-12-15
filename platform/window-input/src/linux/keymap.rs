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
        let cases: &[(u32, usize, &str)] = &[
            // Letters A..Z (including every shortcut matched in win32_host.rs:373-417)
            (SDL_SCANCODE_A, 0x41, "A"),
            (SDL_SCANCODE_A + 1, 0x42, "B"),
            (SDL_SCANCODE_A + 2, 0x43, "C"),
            (SDL_SCANCODE_A + 3, 0x44, "D"),
            (SDL_SCANCODE_A + 4, 0x45, "E"),
            (SDL_SCANCODE_A + 5, 0x46, "F"),
            (SDL_SCANCODE_A + 6, 0x47, "G"),
            (SDL_SCANCODE_A + 7, 0x48, "H"),
            (SDL_SCANCODE_A + 8, 0x49, "I"),
            (SDL_SCANCODE_A + 9, 0x4A, "J"),
            (SDL_SCANCODE_A + 10, 0x4B, "K"),
            (SDL_SCANCODE_A + 11, 0x4C, "L"),
            (SDL_SCANCODE_A + 12, 0x4D, "M"),
            (SDL_SCANCODE_A + 13, 0x4E, "N"),
            (SDL_SCANCODE_A + 14, 0x4F, "O"),
            (SDL_SCANCODE_A + 15, 0x50, "P"),
            (SDL_SCANCODE_A + 16, 0x51, "Q"),
            (SDL_SCANCODE_A + 17, 0x52, "R"),
            (SDL_SCANCODE_A + 18, 0x53, "S"),
            (SDL_SCANCODE_A + 19, 0x54, "T"),
            (SDL_SCANCODE_A + 20, 0x55, "U"),
            (SDL_SCANCODE_A + 21, 0x56, "V"),
            (SDL_SCANCODE_A + 22, 0x57, "W"),
            (SDL_SCANCODE_A + 23, 0x58, "X"),
            (SDL_SCANCODE_A + 24, 0x59, "Y"),
            (SDL_SCANCODE_Z, 0x5A, "Z"),
            // Digits 0..9 (win32_host.rs:368-372)
            (SDL_SCANCODE_0, 0x30, "0"),
            (SDL_SCANCODE_1, 0x31, "1"),
            (SDL_SCANCODE_1 + 1, 0x32, "2"),
            (SDL_SCANCODE_1 + 2, 0x33, "3"),
            (SDL_SCANCODE_1 + 3, 0x34, "4"),
            (SDL_SCANCODE_1 + 4, 0x35, "5"),
            (SDL_SCANCODE_1 + 5, 0x36, "6"),
            (SDL_SCANCODE_1 + 6, 0x37, "7"),
            (SDL_SCANCODE_1 + 7, 0x38, "8"),
            (SDL_SCANCODE_9, 0x39, "9"),
            // Function keys F1..F12 (win32_host.rs:130-131, 419-422)
            (SDL_SCANCODE_F1, 0x70, "F1"),
            (SDL_SCANCODE_F1 + 1, 0x71, "F2"),
            (SDL_SCANCODE_F1 + 2, 0x72, "F3"),
            (SDL_SCANCODE_F1 + 3, 0x73, "F4"),
            (SDL_SCANCODE_F1 + 4, 0x74, "F5"),
            (SDL_SCANCODE_F1 + 5, 0x75, "F6"),
            (SDL_SCANCODE_F1 + 6, 0x76, "F7"),
            (SDL_SCANCODE_F1 + 7, 0x77, "F8"),
            (SDL_SCANCODE_F1 + 8, 0x78, "F9"),
            (SDL_SCANCODE_F1 + 9, 0x79, "F10"),
            (SDL_SCANCODE_F1 + 10, 0x7A, "F11"),
            (SDL_SCANCODE_F12, 0x7B, "F12"),
            // Navigation, editing, punctuation, keypad, modifiers (win32_host.rs:126-146, 418-457)
            (SDL_SCANCODE_BACKSPACE, VK_BACK, "Backspace"),
            (SDL_SCANCODE_TAB, VK_TAB, "Tab"),
            (SDL_SCANCODE_RETURN, VK_RETURN, "Return"),
            (SDL_SCANCODE_KP_ENTER, VK_RETURN, "KP_Enter"),
            (SDL_SCANCODE_ESCAPE, VK_ESCAPE, "Escape"),
            (SDL_SCANCODE_SPACE, VK_SPACE, "Space"),
            (SDL_SCANCODE_PAGEUP, VK_PRIOR, "PageUp"),
            (SDL_SCANCODE_PAGEDOWN, VK_NEXT, "PageDown"),
            (SDL_SCANCODE_END, VK_END, "End"),
            (SDL_SCANCODE_HOME, VK_HOME, "Home"),
            (SDL_SCANCODE_LEFT, VK_LEFT, "Left"),
            (SDL_SCANCODE_UP, VK_UP, "Up"),
            (SDL_SCANCODE_RIGHT, VK_RIGHT, "Right"),
            (SDL_SCANCODE_DOWN, VK_DOWN, "Down"),
            (SDL_SCANCODE_DELETE, VK_DELETE, "Delete"),
            (SDL_SCANCODE_KP_PLUS, VK_ADD, "KP_Plus"),
            (SDL_SCANCODE_KP_MINUS, VK_SUBTRACT, "KP_Minus"),
            (SDL_SCANCODE_EQUALS, VK_OEM_PLUS, "Equals/Plus"),
            (SDL_SCANCODE_MINUS, VK_OEM_MINUS, "Minus"),
            (SDL_SCANCODE_LEFTBRACKET, VK_OEM_4, "["),
            (SDL_SCANCODE_RIGHTBRACKET, VK_OEM_6, "]"),
            (SDL_SCANCODE_LSHIFT, VK_SHIFT, "LShift"),
            (SDL_SCANCODE_RSHIFT, VK_SHIFT, "RShift"),
            (SDL_SCANCODE_LCTRL, VK_CONTROL, "LCtrl"),
            (SDL_SCANCODE_RCTRL, VK_CONTROL, "RCtrl"),
            (SDL_SCANCODE_LALT, VK_MENU, "LAlt"),
            (SDL_SCANCODE_RALT, VK_MENU, "RAlt"),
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
        assert_eq!(sdl_key_to_vk(0, b'[' as u32), Some(VK_OEM_4));
        assert_eq!(sdl_key_to_vk(SDL_SCANCODE_A, b'z' as u32), Some(0x41));
        assert_eq!(sdl_key_to_vk(512, b'a' as u32), None);
    }
}
