//! RFB input messages: the one-way translation an agent performs.
//!
//! The viewer speaks VDSP; the VNC server behind the agent still speaks
//! RFB 3.8. Input arrives as semantic key/pointer events and leaves as the
//! fixed-size RFB messages, so the mapping lives here where a test can assert
//! the exact bytes without a network.

use crate::frame::modifiers;

/// RFB `KeyEvent`.
pub const MSG_KEY_EVENT: u8 = 4;
/// RFB `PointerEvent`.
pub const MSG_POINTER_EVENT: u8 = 5;

/// `KeyEvent`: type, down flag, 2 bytes padding, keysym (big-endian).
pub fn key_event(keysym: u32, down: bool) -> [u8; 8] {
    let mut message = [0u8; 8];
    message[0] = MSG_KEY_EVENT;
    message[1] = u8::from(down);
    message[4..8].copy_from_slice(&keysym.to_be_bytes());
    message
}

/// `PointerEvent`: type, button mask, x, y.
pub fn pointer_event(mask: u8, x: u16, y: u16) -> [u8; 6] {
    let mut message = [0u8; 6];
    message[0] = MSG_POINTER_EVENT;
    message[1] = mask;
    message[2..4].copy_from_slice(&x.to_be_bytes());
    message[4..6].copy_from_slice(&y.to_be_bytes());
    message
}

/// Mouse buttons in RFB's button-mask bits.
pub const BUTTON_LEFT: u8 = 1 << 0;
pub const BUTTON_MIDDLE: u8 = 1 << 1;
pub const BUTTON_RIGHT: u8 = 1 << 2;
pub const WHEEL_UP: u8 = 1 << 3;
pub const WHEEL_DOWN: u8 = 1 << 4;
pub const WHEEL_LEFT: u8 = 1 << 5;
pub const WHEEL_RIGHT: u8 = 1 << 6;

/// Map a semantic VDSP key to an X keysym on a US layout.
///
/// `key` is the W3C `KeyboardEvent.key` value and `code` the physical key.
/// `text` already reflects shift state, so a printable character comes from
/// it; named keys and physical codes cover the rest. `None` means this client
/// cannot express the key and the agent should drop it rather than guess.
pub fn keysym(key: &str, code: &str, modifiers: u8, text: Option<&str>) -> Option<u32> {
    let shift = modifiers & modifiers::SHIFT != 0;

    if let Some(named) = named_keysym(key) {
        return Some(named);
    }
    // `text` carries the shifted character, so it wins over the physical code.
    if let Some(text) = text {
        let mut chars = text.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            if !ch.is_control() {
                return Some(ch as u32);
            }
        }
    }
    if let Some(ch) = single_char(key) {
        if !ch.is_control() {
            return Some(ch as u32);
        }
    }
    physical_keysym(code, shift)
}

fn single_char(value: &str) -> Option<char> {
    let mut chars = value.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

fn named_keysym(key: &str) -> Option<u32> {
    if let Some(number) = key
        .strip_prefix('F')
        .and_then(|rest| rest.parse::<u32>().ok())
    {
        if (1..=12).contains(&number) {
            // F1..F12 are consecutive: 0xffbe .. 0xffc9.
            return Some(0xffbe + (number - 1));
        }
    }
    Some(match key {
        "Enter" => 0xff0d,
        "Tab" => 0xff09,
        "Backspace" => 0xff08,
        "Escape" => 0xff1b,
        "Delete" => 0xffff,
        "Insert" => 0xff63,
        "Home" => 0xff50,
        "End" => 0xff57,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        "ArrowLeft" => 0xff51,
        "ArrowUp" => 0xff52,
        "ArrowRight" => 0xff53,
        "ArrowDown" => 0xff54,
        " " => 0x0020,
        "Shift" => 0xffe1,
        "Control" => 0xffe3,
        "Alt" => 0xffe9,
        "Meta" => 0xffeb,
        "CapsLock" => 0xffe5,
        "ContextMenu" => 0xff67,
        _ => return None,
    })
}

/// US layout for the physical key, used when no character was produced.
fn physical_keysym(code: &str, shift: bool) -> Option<u32> {
    if let Some(rest) = code.strip_prefix("Key") {
        if rest.len() == 1 && rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            let letter = rest.chars().next().expect("length checked");
            return Some(if shift {
                letter.to_ascii_uppercase() as u32
            } else {
                letter.to_ascii_lowercase() as u32
            });
        }
    }
    if let Some(rest) = code.strip_prefix("Digit") {
        if rest.len() == 1 && rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let digit = rest.chars().next().expect("length checked") as u8 - b'0';
            // Shifted number row on a US keyboard: )!@#$%^&*(
            let shifted = b")!@#$%^&*(";
            return Some(if shift {
                shifted[digit as usize] as u32
            } else {
                digit as u32
            });
        }
    }
    const PUNCTUATION: &[(&str, char, char)] = &[
        ("Minus", '-', '_'),
        ("Equal", '=', '+'),
        ("BracketLeft", '[', '{'),
        ("BracketRight", ']', '}'),
        ("Backslash", '\\', '|'),
        ("Semicolon", ';', ':'),
        ("Quote", '\'', '"'),
        ("Backquote", '`', '~'),
        ("Comma", ',', '<'),
        ("Period", '.', '>'),
        ("Slash", '/', '?'),
    ];
    PUNCTUATION
        .iter()
        .find(|(name, _, _)| *name == code)
        .map(|(_, plain, shifted)| if shift { *shifted } else { *plain } as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_and_pointer_messages_have_the_rfb_shape() {
        assert_eq!(key_event(0xff0d, true), [4, 1, 0, 0, 0, 0, 0xff, 0x0d]);
        assert_eq!(key_event(0x61, false), [4, 0, 0, 0, 0, 0, 0, 0x61]);
        assert_eq!(
            pointer_event(BUTTON_LEFT, 0x0102, 0x0304),
            [5, BUTTON_LEFT, 0x01, 0x02, 0x03, 0x04]
        );
    }

    #[test]
    fn printable_characters_come_from_the_text_field() {
        assert_eq!(keysym("a", "KeyA", 0, Some("a")), Some(0x61));
        assert_eq!(keysym("A", "KeyA", modifiers::SHIFT, Some("A")), Some(0x41));
        assert_eq!(
            keysym("!", "Digit1", modifiers::SHIFT, Some("!")),
            Some(0x21)
        );
        assert_eq!(keysym("é", "Digit2", 0, Some("é")), Some(0xe9));
    }

    #[test]
    fn named_keys_map_to_their_keysyms() {
        assert_eq!(keysym("Enter", "Enter", 0, None), Some(0xff0d));
        assert_eq!(keysym("Tab", "Tab", 0, None), Some(0xff09));
        assert_eq!(keysym("Escape", "Escape", 0, None), Some(0xff1b));
        assert_eq!(keysym("ArrowLeft", "ArrowLeft", 0, None), Some(0xff51));
        assert_eq!(keysym("PageDown", "PageDown", 0, None), Some(0xff56));
        assert_eq!(keysym("F1", "F1", 0, None), Some(0xffbe));
        assert_eq!(keysym("F12", "F12", 0, None), Some(0xffc9));
        assert_eq!(keysym(" ", "Space", 0, None), Some(0x20));
        assert_eq!(keysym("Shift", "ShiftLeft", 0, None), Some(0xffe1));
    }

    #[test]
    fn control_chords_fall_back_to_the_physical_key() {
        // Ctrl+A produces no text, so the physical code decides: the keysym is
        // still 'a' and the modifier is carried in the RFB state, not the keysym.
        assert_eq!(keysym("a", "KeyA", modifiers::CONTROL, None), Some(0x61));
        assert_eq!(
            keysym("A", "KeyA", modifiers::CONTROL | modifiers::SHIFT, None),
            Some(0x41)
        );
        assert_eq!(keysym("1", "Digit1", modifiers::CONTROL, None), Some(0x31));
    }

    #[test]
    fn the_number_row_and_punctuation_follow_the_us_layout() {
        assert_eq!(keysym("0", "Digit0", 0, None), Some(0x30));
        assert_eq!(keysym(")", "Digit0", modifiers::SHIFT, None), Some(0x29));
        assert_eq!(keysym("-", "Minus", 0, None), Some(0x2d));
        assert_eq!(keysym("_", "Minus", modifiers::SHIFT, None), Some(0x5f));
        assert_eq!(keysym(":", "Semicolon", modifiers::SHIFT, None), Some(0x3a));
        assert_eq!(keysym("?", "Slash", modifiers::SHIFT, None), Some(0x3f));
    }

    #[test]
    fn an_unknown_key_is_dropped_rather_than_guessed() {
        // A key the mapping does not know must not become a random keysym.
        assert_eq!(keysym("Unidentified", "MediaPlayPause", 0, None), None);
        // Multi-character text is not a single key, so the physical code wins.
        assert_eq!(keysym("ab", "KeyA", 0, Some("ab")), Some(0x61));
    }
}
