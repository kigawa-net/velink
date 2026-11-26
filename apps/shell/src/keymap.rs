//! egui keys to Linux evdev keycodes.
//!
//! XKB keycodes are evdev codes plus 8; the compositor adds the offset.
//! Shift-dependent symbols (":", "+", "?") map to their physical key and rely
//! on the modifier state that is forwarded separately.

use eframe::egui::Key;

pub fn evdev(key: Key) -> Option<u32> {
    use Key::*;
    Some(match key {
        Escape => 1,
        Num1 => 2,
        Num2 => 3,
        Num3 => 4,
        Num4 => 5,
        Num5 => 6,
        Num6 => 7,
        Num7 => 8,
        Num8 => 9,
        Num9 => 10,
        Num0 => 11,
        Minus => 12,
        Equals | Plus => 13,
        Backspace => 14,
        Tab => 15,
        Q => 16,
        W => 17,
        E => 18,
        R => 19,
        T => 20,
        Y => 21,
        U => 22,
        I => 23,
        O => 24,
        P => 25,
        OpenBracket | OpenCurlyBracket => 26,
        CloseBracket | CloseCurlyBracket => 27,
        Enter => 28,
        A => 30,
        S => 31,
        D => 32,
        F => 33,
        G => 34,
        H => 35,
        J => 36,
        K => 37,
        L => 38,
        Semicolon | Colon => 39,
        Quote => 40,
        Backtick => 41,
        Backslash | Pipe => 43,
        Z => 44,
        X => 45,
        C => 46,
        V => 47,
        B => 48,
        N => 49,
        M => 50,
        Comma => 51,
        Period => 52,
        Slash | Questionmark => 53,
        Space => 57,
        F1 => 59,
        F2 => 60,
        F3 => 61,
        F4 => 62,
        F5 => 63,
        F6 => 64,
        F7 => 65,
        F8 => 66,
        F9 => 67,
        F10 => 68,
        F11 => 87,
        F12 => 88,
        Home => 102,
        ArrowUp => 103,
        PageUp => 104,
        ArrowLeft => 105,
        ArrowRight => 106,
        End => 107,
        ArrowDown => 108,
        PageDown => 109,
        Insert => 110,
        Delete => 111,
        Exclamationmark => 2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_keys() {
        assert_eq!(evdev(Key::A), Some(30));
        assert_eq!(evdev(Key::Num1), Some(2));
        assert_eq!(evdev(Key::Enter), Some(28));
        assert_eq!(evdev(Key::ArrowUp), Some(103));
        assert_eq!(evdev(Key::Space), Some(57));
    }

    #[test]
    fn shift_symbols_map_to_their_physical_key() {
        assert_eq!(evdev(Key::Colon), Some(39));
        assert_eq!(evdev(Key::Questionmark), Some(53));
        assert_eq!(evdev(Key::Plus), Some(13));
    }

    #[test]
    fn unknown_keys_are_ignored() {
        assert_eq!(evdev(Key::F13), None);
        assert_eq!(evdev(Key::Copy), None);
    }
}
