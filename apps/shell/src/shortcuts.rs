//! User-configurable keyboard shortcuts.
//!
//! Bindings are stored as text (``Ctrl+Shift+N``) in [`crate::settings::Settings`]
//! so the settings file stays readable and old files keep working: unknown
//! actions fall back to their default, and an unparseable override is ignored.

use std::collections::BTreeMap;

use eframe::egui::{Key, Modifiers};

/// One configurable action: its stable id, the label shown in settings and
/// the default binding.
pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub default: &'static str,
}

/// Every shortcut the user may rebind, in settings-dialog order.
pub const ACTIONS: &[Action] = &[
    Action {
        id: "palette.command",
        label: "Command palette",
        default: "Ctrl+K",
    },
    Action {
        id: "settings.open",
        label: "Settings",
        default: "Ctrl+Comma",
    },
    Action {
        id: "fullscreen.toggle",
        label: "Fullscreen",
        default: "F11",
    },
    Action {
        id: "tab.new",
        label: "New tab",
        default: "Ctrl+T",
    },
    Action {
        id: "tab.close",
        label: "Close tab",
        default: "Ctrl+W",
    },
    Action {
        id: "url.focus",
        label: "Focus the address bar",
        default: "Ctrl+L",
    },
    Action {
        id: "tab.next",
        label: "Next tab",
        default: "Ctrl+Tab",
    },
    Action {
        id: "tab.previous",
        label: "Previous tab",
        default: "Ctrl+Shift+Tab",
    },
    Action {
        id: "tab.reopen",
        label: "Reopen closed tab",
        default: "Ctrl+Shift+T",
    },
    Action {
        id: "tab.move_left",
        label: "Move tab left",
        default: "Ctrl+Shift+ArrowLeft",
    },
    Action {
        id: "tab.move_right",
        label: "Move tab right",
        default: "Ctrl+Shift+ArrowRight",
    },
    Action {
        id: "split.horizontal",
        label: "Split horizontally",
        default: "Ctrl+D",
    },
    Action {
        id: "split.vertical",
        label: "Split vertically",
        default: "Ctrl+Shift+D",
    },
    Action {
        id: "workspace.new",
        label: "New workspace",
        default: "Ctrl+Shift+N",
    },
    Action {
        id: "workspace.rename",
        label: "Rename workspace",
        default: "Ctrl+Shift+R",
    },
    Action {
        id: "security.toggle",
        label: "Security information",
        default: "Ctrl+Shift+S",
    },
    Action {
        id: "bookmark.toggle",
        label: "Toggle bookmark",
        default: "Ctrl+Shift+B",
    },
    Action {
        id: "session.detach",
        label: "Detach (leave windows running)",
        default: "Ctrl+Shift+Q",
    },
    Action {
        id: "app.suspend",
        label: "Suspend focused app",
        default: "Ctrl+Alt+S",
    },
    Action {
        id: "app.resume",
        label: "Resume focused app",
        default: "Ctrl+Alt+R",
    },
    Action {
        id: "app.quit",
        label: "Quit",
        default: "Ctrl+Q",
    },
];

/// A resolved binding: the modifiers plus the key that fires it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Binding {
    pub modifiers: Modifiers,
    pub key: Key,
}

/// The binding for `id`, honouring a valid override and falling back to the
/// default otherwise. Unknown ids resolve to no binding at all.
pub fn resolve(overrides: &BTreeMap<String, String>, id: &str) -> Option<Binding> {
    let action = ACTIONS.iter().find(|action| action.id == id)?;
    if let Some(binding) = overrides.get(id).and_then(|text| parse(text)) {
        return Some(binding);
    }
    parse(action.default)
}

/// Parse ``Ctrl+Shift+N`` style text. Modifiers come first, the key last;
/// names are case-insensitive and `+` separates the parts.
pub fn parse(text: &str) -> Option<Binding> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in text
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let modifier = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(Modifiers::CTRL),
            "shift" => Some(Modifiers::SHIFT),
            "alt" => Some(Modifiers::ALT),
            "meta" | "cmd" | "super" => Some(Modifiers::COMMAND),
            _ => None,
        };
        if let Some(modifier) = modifier {
            modifiers |= modifier;
            continue;
        }
        if key.is_some() {
            // Two non-modifier parts: not a binding.
            return None;
        }
        key = parse_key(part);
    }
    Some(Binding {
        modifiers,
        key: key?,
    })
}

/// Render a binding back to its canonical text.
pub fn format(binding: Binding) -> String {
    let mut text = String::new();
    if binding.modifiers.ctrl {
        text.push_str("Ctrl+");
    }
    if binding.modifiers.shift {
        text.push_str("Shift+");
    }
    if binding.modifiers.alt {
        text.push_str("Alt+");
    }
    if binding.modifiers.command {
        text.push_str("Meta+");
    }
    text.push_str(&key_name(binding.key));
    text
}

/// Keep only entries that name a known action and parse. Used when loading
/// a settings file written by another version.
pub fn sanitize(overrides: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    overrides
        .iter()
        .filter(|(id, text)| ACTIONS.iter().any(|action| action.id == *id) && parse(text).is_some())
        .map(|(id, text)| (id.clone(), text.clone()))
        .collect()
}

fn parse_key(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(number) = rest.parse::<u8>() {
            return match number {
                1 => Some(Key::F1),
                2 => Some(Key::F2),
                3 => Some(Key::F3),
                4 => Some(Key::F4),
                5 => Some(Key::F5),
                6 => Some(Key::F6),
                7 => Some(Key::F7),
                8 => Some(Key::F8),
                9 => Some(Key::F9),
                10 => Some(Key::F10),
                11 => Some(Key::F11),
                12 => Some(Key::F12),
                _ => None,
            };
        }
    }
    if lower.chars().count() == 1 {
        let character = lower.chars().next().unwrap();
        if character.is_ascii_lowercase() {
            return letter_key(character);
        }
        if character.is_ascii_digit() {
            return digit_key(character);
        }
    }
    match lower.as_str() {
        "escape" | "esc" => Some(Key::Escape),
        "tab" => Some(Key::Tab),
        "backspace" => Some(Key::Backspace),
        "enter" | "return" => Some(Key::Enter),
        "space" => Some(Key::Space),
        "insert" | "ins" => Some(Key::Insert),
        "delete" | "del" => Some(Key::Delete),
        "home" => Some(Key::Home),
        "end" => Some(Key::End),
        "pageup" | "pgup" => Some(Key::PageUp),
        "pagedown" | "pgdn" => Some(Key::PageDown),
        "arrowleft" | "left" => Some(Key::ArrowLeft),
        "arrowright" | "right" => Some(Key::ArrowRight),
        "arrowup" | "up" => Some(Key::ArrowUp),
        "arrowdown" | "down" => Some(Key::ArrowDown),
        "comma" => Some(Key::Comma),
        "period" | "dot" => Some(Key::Period),
        "slash" => Some(Key::Slash),
        "backslash" => Some(Key::Backslash),
        "semicolon" => Some(Key::Semicolon),
        "quote" => Some(Key::Quote),
        "minus" | "dash" => Some(Key::Minus),
        "equals" | "equal" => Some(Key::Equals),
        "backtick" | "grave" => Some(Key::Backtick),
        "openbracket" => Some(Key::OpenBracket),
        "closebracket" => Some(Key::CloseBracket),
        _ => None,
    }
}

fn letter_key(character: char) -> Option<Key> {
    Some(match character {
        'a' => Key::A,
        'b' => Key::B,
        'c' => Key::C,
        'd' => Key::D,
        'e' => Key::E,
        'f' => Key::F,
        'g' => Key::G,
        'h' => Key::H,
        'i' => Key::I,
        'j' => Key::J,
        'k' => Key::K,
        'l' => Key::L,
        'm' => Key::M,
        'n' => Key::N,
        'o' => Key::O,
        'p' => Key::P,
        'q' => Key::Q,
        'r' => Key::R,
        's' => Key::S,
        't' => Key::T,
        'u' => Key::U,
        'v' => Key::V,
        'w' => Key::W,
        'x' => Key::X,
        'y' => Key::Y,
        'z' => Key::Z,
        _ => return None,
    })
}

fn digit_key(character: char) -> Option<Key> {
    Some(match character {
        '0' => Key::Num0,
        '1' => Key::Num1,
        '2' => Key::Num2,
        '3' => Key::Num3,
        '4' => Key::Num4,
        '5' => Key::Num5,
        '6' => Key::Num6,
        '7' => Key::Num7,
        '8' => Key::Num8,
        '9' => Key::Num9,
        _ => return None,
    })
}

fn key_name(key: Key) -> String {
    match key {
        Key::F1 => "F1".to_owned(),
        Key::F2 => "F2".to_owned(),
        Key::F3 => "F3".to_owned(),
        Key::F4 => "F4".to_owned(),
        Key::F5 => "F5".to_owned(),
        Key::F6 => "F6".to_owned(),
        Key::F7 => "F7".to_owned(),
        Key::F8 => "F8".to_owned(),
        Key::F9 => "F9".to_owned(),
        Key::F10 => "F10".to_owned(),
        Key::F11 => "F11".to_owned(),
        Key::F12 => "F12".to_owned(),
        Key::Escape => "Escape".to_owned(),
        Key::Tab => "Tab".to_owned(),
        Key::Backspace => "Backspace".to_owned(),
        Key::Enter => "Enter".to_owned(),
        Key::Space => "Space".to_owned(),
        Key::Insert => "Insert".to_owned(),
        Key::Delete => "Delete".to_owned(),
        Key::Home => "Home".to_owned(),
        Key::End => "End".to_owned(),
        Key::PageUp => "PageUp".to_owned(),
        Key::PageDown => "PageDown".to_owned(),
        Key::ArrowLeft => "ArrowLeft".to_owned(),
        Key::ArrowRight => "ArrowRight".to_owned(),
        Key::ArrowUp => "ArrowUp".to_owned(),
        Key::ArrowDown => "ArrowDown".to_owned(),
        Key::Comma => "Comma".to_owned(),
        Key::Period => "Period".to_owned(),
        Key::Slash => "Slash".to_owned(),
        Key::Backslash => "Backslash".to_owned(),
        Key::Semicolon => "Semicolon".to_owned(),
        Key::Quote => "Quote".to_owned(),
        Key::Minus => "Minus".to_owned(),
        Key::Equals => "Equals".to_owned(),
        Key::Backtick => "Backtick".to_owned(),
        Key::OpenBracket => "OpenBracket".to_owned(),
        Key::CloseBracket => "CloseBracket".to_owned(),
        other => {
            // Letters and digits are the common case.
            let name = format!("{other:?}");
            name.to_ascii_uppercase()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_keys() {
        let binding = parse("Ctrl+Shift+N").unwrap();
        assert_eq!(binding.modifiers, Modifiers::CTRL | Modifiers::SHIFT);
        assert_eq!(binding.key, Key::N);

        let binding = parse("ctrl+comma").unwrap();
        assert_eq!(binding.modifiers, Modifiers::CTRL);
        assert_eq!(binding.key, Key::Comma);

        let binding = parse("F11").unwrap();
        assert_eq!(binding.modifiers, Modifiers::NONE);
        assert_eq!(binding.key, Key::F11);
    }

    #[test]
    fn rejects_ambiguous_or_unknown_text() {
        assert!(parse("").is_none());
        assert!(parse("Ctrl+").is_none());
        assert!(parse("A+B").is_none());
        assert!(parse("Ctrl+NotAKey").is_none());
    }

    #[test]
    fn round_trips_through_format() {
        for action in ACTIONS {
            let binding = parse(action.default).unwrap();
            assert_eq!(format(binding), action.default, "{}", action.id);
            assert_eq!(parse(&format(binding)).unwrap(), binding);
        }
    }

    #[test]
    fn overrides_win_and_bad_values_fall_back() {
        let mut overrides = BTreeMap::new();
        overrides.insert("tab.new".to_owned(), "Ctrl+J".to_owned());
        overrides.insert("tab.close".to_owned(), "nonsense".to_owned());
        overrides.insert("unknown.action".to_owned(), "Ctrl+J".to_owned());
        assert_eq!(resolve(&overrides, "tab.new").unwrap().key, Key::J);
        assert_eq!(
            resolve(&overrides, "tab.close").unwrap().key,
            parse("Ctrl+W").unwrap().key
        );
        assert!(resolve(&overrides, "unknown.action").is_none());
        assert!(resolve(&BTreeMap::new(), "missing").is_none());
    }

    #[test]
    fn sanitize_drops_unknown_actions_and_bad_text() {
        let mut overrides = BTreeMap::new();
        overrides.insert("tab.new".to_owned(), "Ctrl+J".to_owned());
        overrides.insert("tab.close".to_owned(), "nonsense".to_owned());
        overrides.insert("ghost".to_owned(), "Ctrl+J".to_owned());
        let clean = sanitize(&overrides);
        assert_eq!(clean.len(), 1);
        assert_eq!(clean["tab.new"], "Ctrl+J");
    }

    #[test]
    fn every_default_is_unique() {
        let mut seen = std::collections::HashSet::new();
        for action in ACTIONS {
            assert!(
                seen.insert(action.default.to_owned()),
                "duplicate default {}",
                action.default
            );
        }
    }
}
