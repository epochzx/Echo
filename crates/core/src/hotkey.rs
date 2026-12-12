//! Keyboard shortcuts: how one is written in the settings file, and how key presses are
//! matched against it.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A key with the modifiers that must be held, written like `F7` or `Ctrl+Shift+C`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Windows virtual-key code.
    pub key: u16,
}

const SHIFT: u16 = 0x10;
const CONTROL: u16 = 0x11;
const ALT: u16 = 0x12;
const WIN: u16 = 0x5B;

const NAMED: &[(&str, u16)] = &[
    ("Tab", 0x09),
    ("Enter", 0x0D),
    ("Pause", 0x13),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("PrintScreen", 0x2C),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("ScrollLock", 0x91),
];

fn key_code(name: &str) -> Option<u16> {
    if let Some((_, code)) = NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(*code);
    }
    let upper = name.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    match bytes {
        [c @ (b'A'..=b'Z' | b'0'..=b'9')] => Some(u16::from(*c)),
        [b'F', digits @ ..] => match std::str::from_utf8(digits).ok()?.parse::<u16>().ok()? {
            n @ 1..=24 => Some(0x70 + n - 1),
            _ => None,
        },
        _ => match upper.strip_prefix("NUMPAD")?.parse::<u16>().ok()? {
            n @ 0..=9 => Some(0x60 + n),
            _ => None,
        },
    }
}

fn key_name(code: u16) -> String {
    if let Some((name, _)) = NAMED.iter().find(|(_, c)| *c == code) {
        return (*name).to_owned();
    }
    match code {
        0x30..=0x39 | 0x41..=0x5A => char::from(code as u8).to_string(),
        0x60..=0x69 => format!("Numpad{}", code - 0x60),
        0x70..=0x87 => format!("F{}", code - 0x70 + 1),
        other => format!("key {other:#04x}"),
    }
}

impl Hotkey {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut hotkey = Hotkey {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: 0,
        };
        for part in text.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => hotkey.ctrl = true,
                "alt" => hotkey.alt = true,
                "shift" => hotkey.shift = true,
                "win" => hotkey.win = true,
                _ => {
                    let code = key_code(part)
                        .ok_or_else(|| format!("\"{part}\" in \"{text}\" is not a known key"))?;
                    if hotkey.key != 0 {
                        return Err(format!("\"{text}\" names more than one key"));
                    }
                    hotkey.key = code;
                }
            }
        }
        if hotkey.key == 0 {
            return Err(format!("\"{text}\" names no key"));
        }
        Ok(hotkey)
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Win"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&key_name(self.key))
    }
}

impl TryFrom<String> for Hotkey {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<Hotkey> for String {
    fn from(hotkey: Hotkey) -> String {
        hotkey.to_string()
    }
}

/// Follows which keys are down and says when the hotkey has just been pressed.
pub struct Tracker {
    hotkey: Hotkey,
    down: [bool; 256],
}

impl Tracker {
    pub fn new(hotkey: Hotkey) -> Self {
        Self {
            hotkey,
            down: [false; 256],
        }
    }

    /// Records one key going down or up. True when that completes the hotkey: its key has
    /// just gone down, not repeated from being held, with exactly its modifiers held.
    pub fn key(&mut self, code: u16, pressed: bool) -> bool {
        // Left and right variants count as the one modifier.
        let code = match code {
            0xA0 | 0xA1 => SHIFT,
            0xA2 | 0xA3 => CONTROL,
            0xA4 | 0xA5 => ALT,
            0x5C => WIN,
            other => other,
        };
        let Some(slot) = self.down.get_mut(usize::from(code)) else {
            return false;
        };
        let was_down = std::mem::replace(slot, pressed);
        pressed
            && !was_down
            && code == self.hotkey.key
            && self.held(CONTROL) == self.hotkey.ctrl
            && self.held(ALT) == self.hotkey.alt
            && self.held(SHIFT) == self.hotkey.shift
            && self.held(WIN) == self.hotkey.win
    }

    fn held(&self, code: u16) -> bool {
        self.down[usize::from(code)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F7: u16 = 0x76;

    #[test]
    fn parses_a_plain_key() {
        let hotkey = Hotkey::parse("F7").unwrap();
        assert_eq!(hotkey.key, F7);
        assert!(!hotkey.ctrl && !hotkey.alt && !hotkey.shift && !hotkey.win);
    }

    #[test]
    fn parses_modifiers_in_any_case_and_order() {
        let hotkey = Hotkey::parse("shift + CTRL + c").unwrap();
        assert!(hotkey.ctrl && hotkey.shift && !hotkey.alt);
        assert_eq!(hotkey.key, u16::from(b'C'));
    }

    #[test]
    fn writes_back_what_it_parsed() {
        for text in ["F7", "Ctrl+Alt+F10", "Shift+Win+PageUp", "Numpad5", "Alt+9"] {
            assert_eq!(Hotkey::parse(text).unwrap().to_string(), text);
        }
    }

    #[test]
    fn rejects_what_is_not_one_key() {
        assert!(Hotkey::parse("Ctrl+Shift").is_err());
        assert!(Hotkey::parse("A+B").is_err());
        assert!(Hotkey::parse("F25").is_err());
        assert!(Hotkey::parse("").is_err());
    }

    #[test]
    fn fires_once_per_press() {
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap());
        assert!(tracker.key(F7, true));
        assert!(!tracker.key(F7, true), "held key repeating");
        assert!(!tracker.key(F7, false));
        assert!(tracker.key(F7, true));
    }

    #[test]
    fn needs_exactly_its_modifiers() {
        let mut plain = Tracker::new(Hotkey::parse("F7").unwrap());
        plain.key(CONTROL, true);
        assert!(!plain.key(F7, true), "extra modifier held");

        let mut combo = Tracker::new(Hotkey::parse("Ctrl+F7").unwrap());
        assert!(!combo.key(F7, true), "modifier missing");
        combo.key(F7, false);
        combo.key(0xA3, true); // right control
        assert!(combo.key(F7, true));
    }

    #[test]
    fn a_key_with_a_modifier_is_not_the_same_key_without() {
        // The clip key and the record key as they are at first, each told every key.
        let mut clip = Tracker::new(Hotkey::parse("F7").unwrap());
        let mut record = Tracker::new(Hotkey::parse("Alt+F7").unwrap());
        let mut press = |code, pressed| (clip.key(code, pressed), record.key(code, pressed));
        assert_eq!(press(ALT, true), (false, false));
        assert_eq!(
            press(F7, true),
            (false, true),
            "Alt+F7 records and does not clip"
        );
        assert_eq!(press(F7, false), (false, false));
        assert_eq!(press(ALT, false), (false, false));
        assert_eq!(
            press(F7, true),
            (true, false),
            "F7 clips and does not record"
        );
    }

    #[test]
    fn other_keys_do_nothing() {
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap());
        assert!(!tracker.key(u16::from(b'W'), true));
        assert!(!tracker.key(0x1FF, true), "code outside the table");
    }
}
