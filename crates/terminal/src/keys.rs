//! Keystroke to terminal input bytes (xterm conventions).

/// A key press as the UI reports it: `key` is the gpui key name, `text` the
/// character it types, if any.
#[derive(Debug, Clone, Copy, Default)]
pub struct Key<'a> {
    pub key: &'a str,
    pub text: Option<&'a str>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Bytes for `key`, or `None` when the terminal has no input for it.
pub fn encode(key: Key<'_>, app_cursor: bool) -> Option<Vec<u8>> {
    let modifiers = 1 + key.shift as u8 + 2 * key.alt as u8 + 4 * key.ctrl as u8;
    let modified = modifiers > 1;
    let csi = |code: &str, end: char| -> Vec<u8> {
        if modified {
            format!("\x1b[{code};{modifiers}{end}").into_bytes()
        } else {
            format!("\x1b[{code}{end}").into_bytes()
        }
    };
    let letter = |end: char, use_ss3: bool| {
        if !modified && use_ss3 {
            format!("\x1bO{end}").into_bytes()
        } else {
            csi(if modified { "1" } else { "" }, end)
        }
    };
    Some(match sequence(key, app_cursor)? {
        Sequence::Letter(end, ss3) => letter(end, ss3),
        Sequence::Tilde(code) => csi(code, '~'),
        Sequence::WithAlt(bytes) => alt(key.alt, bytes),
        Sequence::Control(byte) => alt(key.alt, &[byte]),
        Sequence::ShiftTab => b"\x1b[Z".to_vec(),
    })
}

enum Sequence<'a> {
    Letter(char, bool),
    Tilde(&'static str),
    WithAlt(&'a [u8]),
    Control(u8),
    ShiftTab,
}

/// Ghostty encodes its own bytes. Use the legacy key policy without
/// constructing, formatting or allocating a legacy escape sequence.
#[cfg(any(test, all(feature = "ghostty-vt", unix)))]
pub(super) fn accepts(key: Key<'_>) -> bool {
    sequence(key, false).is_some()
}

fn sequence(key: Key<'_>, app_cursor: bool) -> Option<Sequence<'_>> {
    Some(match key.key {
        "up" => Sequence::Letter('A', app_cursor),
        "down" => Sequence::Letter('B', app_cursor),
        "right" => Sequence::Letter('C', app_cursor),
        "left" => Sequence::Letter('D', app_cursor),
        "home" => Sequence::Letter('H', app_cursor),
        "end" => Sequence::Letter('F', app_cursor),
        "insert" => Sequence::Tilde("2"),
        "delete" => Sequence::Tilde("3"),
        "pageup" => Sequence::Tilde("5"),
        "pagedown" => Sequence::Tilde("6"),
        "f1" => Sequence::Letter('P', true),
        "f2" => Sequence::Letter('Q', true),
        "f3" => Sequence::Letter('R', true),
        "f4" => Sequence::Letter('S', true),
        "f5" => Sequence::Tilde("15"),
        "f6" => Sequence::Tilde("17"),
        "f7" => Sequence::Tilde("18"),
        "f8" => Sequence::Tilde("19"),
        "f9" => Sequence::Tilde("20"),
        "f10" => Sequence::Tilde("21"),
        "f11" => Sequence::Tilde("23"),
        "f12" => Sequence::Tilde("24"),
        "enter" => Sequence::WithAlt(b"\r"),
        "escape" => Sequence::WithAlt(b"\x1b"),
        "tab" if key.shift => Sequence::ShiftTab,
        "tab" => Sequence::WithAlt(b"\t"),
        "backspace" if key.ctrl => Sequence::WithAlt(b"\x08"),
        "backspace" => Sequence::WithAlt(b"\x7f"),
        _ if key.ctrl => Sequence::Control(control(key.key)?),
        "space" => Sequence::WithAlt(b" "),
        _ => Sequence::WithAlt(key.text?.as_bytes()),
    })
}

fn alt(alt: bool, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if alt {
        out.push(0x1b);
    }
    out.extend_from_slice(bytes);
    out
}

fn control(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return match key {
            "space" => Some(0),
            _ => None,
        };
    };
    match ch.to_ascii_lowercase() {
        ch @ 'a'..='z' => Some(ch as u8 - b'a' + 1),
        '@' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '-' | '7' | '/' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key<'_> {
        Key {
            key: name,
            ..Key::default()
        }
    }

    #[test]
    fn admission_matches_legacy_encoding_without_consulting_cursor_mode() {
        for name in ["up", "f12", "tab", "space", "a", "8", "@", "ы", "shift", ""] {
            for text in [None, Some(""), Some("ы")] {
                for flags in 0..8 {
                    let key = Key {
                        key: name,
                        text,
                        shift: flags & 1 != 0,
                        alt: flags & 2 != 0,
                        ctrl: flags & 4 != 0,
                    };
                    for app_cursor in [false, true] {
                        assert_eq!(accepts(key), encode(key, app_cursor).is_some());
                    }
                }
            }
        }
    }

    #[test]
    fn text_and_controls() {
        let typed = Key {
            text: Some("ы"),
            ..key("ы")
        };
        assert_eq!(encode(typed, false).unwrap(), "ы".as_bytes());
        let ctrl_c = Key {
            ctrl: true,
            ..key("c")
        };
        assert_eq!(encode(ctrl_c, false).unwrap(), b"\x03");
        let alt_b = Key {
            alt: true,
            text: Some("b"),
            ..key("b")
        };
        assert_eq!(encode(alt_b, false).unwrap(), b"\x1bb");
        assert_eq!(encode(key("enter"), false).unwrap(), b"\r");
        assert_eq!(encode(key("backspace"), false).unwrap(), b"\x7f");
        assert!(encode(key("shift"), false).is_none());
    }

    #[test]
    fn cursor_keys_follow_mode_and_modifiers() {
        assert_eq!(encode(key("up"), false).unwrap(), b"\x1b[A");
        assert_eq!(encode(key("up"), true).unwrap(), b"\x1bOA");
        let ctrl_left = Key {
            ctrl: true,
            ..key("left")
        };
        assert_eq!(encode(ctrl_left, true).unwrap(), b"\x1b[1;5D");
        assert_eq!(encode(key("pageup"), false).unwrap(), b"\x1b[5~");
        assert_eq!(encode(key("f5"), false).unwrap(), b"\x1b[15~");
        let shift_tab = Key {
            shift: true,
            ..key("tab")
        };
        assert_eq!(encode(shift_tab, false).unwrap(), b"\x1b[Z");
    }
}
