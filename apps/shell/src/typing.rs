//! Map URL characters to Linux evdev keycodes.
//!
//! Wayland clients receive key events, not text, so navigating an external
//! browser's address bar means typing the URL with the same keycodes a
//! physical keyboard would produce.

/// Returns `(keycode, shift)` for a character that can be typed on a US layout.
pub fn key_for_char(ch: char) -> Option<(u32, bool)> {
    let lower = ch.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        let keycode = match lower {
            'a' => 30,
            'b' => 48,
            'c' => 46,
            'd' => 32,
            'e' => 18,
            'f' => 33,
            'g' => 34,
            'h' => 35,
            'i' => 23,
            'j' => 36,
            'k' => 37,
            'l' => 38,
            'm' => 50,
            'n' => 49,
            'o' => 24,
            'p' => 25,
            'q' => 16,
            'r' => 19,
            's' => 31,
            't' => 20,
            'u' => 22,
            'v' => 47,
            'w' => 17,
            'x' => 45,
            'y' => 21,
            'z' => 44,
            _ => return None,
        };
        return Some((keycode, ch.is_ascii_uppercase()));
    }
    if let Some(digit) = ch.to_digit(10) {
        let keycode = match digit {
            1 => 2,
            2 => 3,
            3 => 4,
            4 => 5,
            5 => 6,
            6 => 7,
            7 => 8,
            8 => 9,
            9 => 10,
            0 => 11,
            _ => return None,
        };
        return Some((keycode, false));
    }
    Some(match ch {
        ':' => (39, true),
        '/' => (53, false),
        '.' => (52, false),
        '-' => (12, false),
        '_' => (12, true),
        '?' => (53, true),
        '%' => (6, true),
        '&' => (8, true),
        '=' => (13, false),
        '+' => (13, true),
        '#' => (4, true),
        '@' => (3, true),
        '~' => (41, true),
        ',' => (51, false),
        ';' => (39, false),
        '!' => (2, true),
        '*' => (9, true),
        '\'' => (40, false),
        '(' => (10, true),
        ')' => (11, true),
        '[' => (26, false),
        ']' => (27, false),
        '\\' => (43, false),
        ' ' => (57, false),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_respect_shift() {
        assert_eq!(key_for_char('a'), Some((30, false)));
        assert_eq!(key_for_char('L'), Some((38, true)));
        assert_eq!(key_for_char('z'), Some((44, false)));
    }

    #[test]
    fn digits_and_url_symbols() {
        assert_eq!(key_for_char('1'), Some((2, false)));
        assert_eq!(key_for_char('0'), Some((11, false)));
        assert_eq!(key_for_char(':'), Some((39, true)));
        assert_eq!(key_for_char('/'), Some((53, false)));
        assert_eq!(key_for_char('?'), Some((53, true)));
        assert_eq!(key_for_char('%'), Some((6, true)));
    }

    #[test]
    fn non_ascii_is_rejected() {
        assert_eq!(key_for_char('日'), None);
        assert_eq!(key_for_char('é'), None);
    }
}
