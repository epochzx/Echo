//! Keyboard shortcuts: how one is written in the settings file, and how key presses are
//! matched against it.

use std::fmt;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long a key is kept down to count as held: in the settings, to be set as a key
/// that is held, and in a game, for such a key to act.
pub const HOLD: Duration = Duration::from_secs(2);

/// How a key that is held is marked, after its name.
const HELD: &str = "(Hold)";

/// A key with the modifiers that must be held, written like `F7` or `Ctrl+Shift+C`, or
/// `F7 (Hold)` for one that acts only once it has been kept down for `HOLD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Windows virtual-key code.
    pub key: u16,
    /// Whether it acts on being kept down, not on the press.
    pub hold: bool,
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
        let keys = text.trim_end();
        let held = keys
            .len()
            .checked_sub(HELD.len())
            .and_then(|at| keys.split_at_checked(at))
            .filter(|(_, mark)| mark.eq_ignore_ascii_case(HELD))
            .map(|(keys, _)| keys);
        let mut hotkey = Hotkey {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: 0,
            hold: held.is_some(),
        };
        for part in held.unwrap_or(keys).split('+').map(str::trim) {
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

    /// The keys alone, as written for one that is pressed: `F7` for `F7 (Hold)`.
    pub fn keys(self) -> Self {
        Self {
            hold: false,
            ..self
        }
    }

    /// The same keys, to be kept down.
    pub fn held(self) -> Self {
        Self { hold: true, ..self }
    }

    /// Whether the two are the same keys, pressed or held. Two such cannot be told apart
    /// as they go down, so they are never both listened for.
    pub fn same_keys(self, other: Self) -> bool {
        self.keys() == other.keys()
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
        f.write_str(&key_name(self.key))?;
        if self.hold {
            write!(f, " {HELD}")?;
        }
        Ok(())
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

/// Follows which keys are down and says when the hotkey has just been pressed, or, for
/// one that is held, when it has been kept down for `HOLD`.
pub struct Tracker {
    hotkey: Hotkey,
    down: [bool; 256],
    /// When the keys of a hotkey that is held went down. None once they are let go, a
    /// modifier is changed, or the hold has been heard.
    since: Option<Instant>,
}

impl Tracker {
    pub fn new(hotkey: Hotkey) -> Self {
        Self {
            hotkey,
            down: [false; 256],
            since: None,
        }
    }

    /// Listens for another hotkey from now on. Which keys are down is kept: a key still
    /// down from setting the hotkey is not taken for a new press of it.
    pub fn rebind(&mut self, hotkey: Hotkey) {
        self.hotkey = hotkey;
        self.since = None;
    }

    /// Records one key going down or up at `now`. True when that completes a hotkey that
    /// is pressed: its key has just gone down, not repeated from being held, with exactly
    /// its modifiers held. Never true for a hotkey that is held: its keys going down that
    /// way start the wait `due` and `held` tell of. Keys that are no part of the hotkey
    /// going down or up leave the wait alone, as a game is played all through it.
    pub fn key(&mut self, code: u16, pressed: bool, now: Instant) -> bool {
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
        let modifiers = self.down(CONTROL) == self.hotkey.ctrl
            && self.down(ALT) == self.hotkey.alt
            && self.down(SHIFT) == self.hotkey.shift
            && self.down(WIN) == self.hotkey.win;
        if code != self.hotkey.key {
            if !modifiers {
                self.since = None;
            }
            return false;
        }
        if !pressed {
            self.since = None;
            return false;
        }
        if was_down || !modifiers {
            return false;
        }
        if self.hotkey.hold {
            self.since = Some(now);
            return false;
        }
        true
    }

    /// When the keys of a hotkey that is held will have been down long enough, while
    /// they are down and that has not been heard.
    pub fn due(&self) -> Option<Instant> {
        self.since.map(|since| since + HOLD)
    }

    /// True once for each time the keys are kept down, when at `now` they have been
    /// down for `HOLD`.
    pub fn held(&mut self, now: Instant) -> bool {
        let held = self.due().is_some_and(|due| now >= due);
        if held {
            self.since = None;
        }
        held
    }

    fn down(&self, code: u16) -> bool {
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
        for text in [
            "F7",
            "Ctrl+Alt+F10",
            "Shift+Win+PageUp",
            "Numpad5",
            "Alt+9",
            "F7 (Hold)",
            "Ctrl+Alt+F10 (Hold)",
        ] {
            assert_eq!(Hotkey::parse(text).unwrap().to_string(), text);
        }
    }

    #[test]
    fn a_held_key_is_the_key_with_a_mark_after_it() {
        let held = Hotkey::parse("Alt+F7 (Hold)").unwrap();
        assert!(held.hold && held.alt);
        assert_eq!(held.key, F7);
        let pressed = Hotkey::parse("Alt+F7").unwrap();
        assert!(!pressed.hold);
        assert_ne!(held, pressed);
        assert!(held.same_keys(pressed) && pressed.same_keys(held));
        assert_eq!(held.keys(), pressed);
        assert_eq!(pressed.held(), held);
        assert!(!held.same_keys(Hotkey::parse("F7 (Hold)").unwrap()));
        // However it is spaced and cased, and only at the end.
        for text in ["alt+f7(HOLD)", " Alt + F7  (Hold) ", "Alt+F7 (hold)"] {
            assert_eq!(Hotkey::parse(text).unwrap(), held);
        }
        assert!(Hotkey::parse("(Hold)").is_err());
        assert!(Hotkey::parse("(Hold) F7").is_err());
        assert!(Hotkey::parse("F7 (held)").is_err());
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
        let now = Instant::now();
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap());
        assert!(tracker.key(F7, true, now));
        assert!(!tracker.key(F7, true, now), "held key repeating");
        assert!(!tracker.key(F7, false, now));
        assert!(tracker.key(F7, true, now));
        // One that is pressed waits for nothing, however long it is kept down.
        assert_eq!(tracker.due(), None);
        assert!(!tracker.held(now + HOLD));
    }

    #[test]
    fn needs_exactly_its_modifiers() {
        let now = Instant::now();
        let mut plain = Tracker::new(Hotkey::parse("F7").unwrap());
        plain.key(CONTROL, true, now);
        assert!(!plain.key(F7, true, now), "extra modifier held");

        let mut combo = Tracker::new(Hotkey::parse("Ctrl+F7").unwrap());
        assert!(!combo.key(F7, true, now), "modifier missing");
        combo.key(F7, false, now);
        combo.key(0xA3, true, now); // right control
        assert!(combo.key(F7, true, now));
    }

    #[test]
    fn a_held_key_fires_once_it_has_been_down_long_enough() {
        let start = Instant::now();
        let short = HOLD - Duration::from_millis(1);
        let mut tracker = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap());
        assert!(
            !tracker.key(F7, true, start),
            "the press alone does nothing"
        );
        assert_eq!(tracker.due(), Some(start + HOLD));
        // The key repeating while it is down does not start the wait again, and the
        // keys a game is played with change nothing.
        assert!(!tracker.key(F7, true, start + Duration::from_millis(500)));
        assert!(!tracker.key(u16::from(b'W'), true, start + short));
        assert!(!tracker.key(u16::from(b'W'), false, start + short));
        assert_eq!(tracker.due(), Some(start + HOLD));
        assert!(!tracker.held(start + short));
        assert!(tracker.held(start + HOLD));
        assert!(!tracker.held(start + HOLD * 2), "once for each hold");
        assert_eq!(tracker.due(), None);
        // Still down and repeating, it is not a new hold until it is let go.
        assert!(!tracker.key(F7, true, start + HOLD * 2));
        assert_eq!(tracker.due(), None);
        tracker.key(F7, false, start + HOLD * 2);
        tracker.key(F7, true, start + HOLD * 3);
        assert!(tracker.held(start + HOLD * 4));
    }

    #[test]
    fn a_held_key_let_go_early_does_nothing() {
        let start = Instant::now();
        let mut tracker = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap());
        tracker.key(F7, true, start);
        tracker.key(F7, false, start + Duration::from_millis(300));
        assert_eq!(tracker.due(), None);
        assert!(!tracker.held(start + HOLD));
        // Two short presses are not one long one.
        tracker.key(F7, true, start + Duration::from_millis(1900));
        assert!(!tracker.held(start + HOLD));
        assert!(tracker.held(start + Duration::from_millis(1900) + HOLD));
    }

    #[test]
    fn a_held_key_needs_its_modifiers_all_the_way() {
        let start = Instant::now();
        let mut plain = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap());
        plain.key(F7, true, start);
        plain.key(SHIFT, true, start + Duration::from_secs(1));
        assert_eq!(plain.due(), None, "a modifier joined");
        plain.key(SHIFT, false, start + Duration::from_secs(1));
        assert!(
            !plain.held(start + HOLD),
            "and leaving does not bring it back"
        );

        let mut combo = Tracker::new(Hotkey::parse("Alt+F7 (Hold)").unwrap());
        combo.key(F7, true, start);
        assert_eq!(combo.due(), None, "modifier missing");
        combo.key(ALT, true, start);
        assert_eq!(combo.due(), None, "the key was down first");
        combo.key(F7, false, start);
        combo.key(F7, true, start);
        assert_eq!(combo.due(), Some(start + HOLD));
        combo.key(ALT, false, start + Duration::from_secs(1));
        assert!(!combo.held(start + HOLD), "modifier let go");
    }

    #[test]
    fn a_key_still_down_when_it_is_set_is_not_a_new_press() {
        let now = Instant::now();
        let mut tracker = Tracker::new(Hotkey::parse("F9").unwrap());
        // F7 goes down in the settings, is set as the key, and repeats.
        assert!(!tracker.key(F7, true, now));
        tracker.rebind(Hotkey::parse("F7").unwrap());
        assert!(!tracker.key(F7, true, now), "repeating from before");
        tracker.key(F7, false, now);
        assert!(tracker.key(F7, true, now));
        // The same for one that is held, and a wait under way ends with the old key.
        tracker.key(F7, false, now);
        tracker.rebind(Hotkey::parse("F7 (Hold)").unwrap());
        tracker.key(F7, true, now);
        assert!(tracker.due().is_some());
        tracker.rebind(Hotkey::parse("F7 (Hold)").unwrap());
        assert_eq!(tracker.due(), None);
        assert!(!tracker.key(F7, true, now));
        assert_eq!(tracker.due(), None);
    }

    #[test]
    fn a_key_with_a_modifier_is_not_the_same_key_without() {
        let now = Instant::now();
        // The clip key and the record key as they are at first, each told every key.
        let mut clip = Tracker::new(Hotkey::parse("F7").unwrap());
        let mut record = Tracker::new(Hotkey::parse("Alt+F7").unwrap());
        let mut press =
            |code, pressed| (clip.key(code, pressed, now), record.key(code, pressed, now));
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
        let now = Instant::now();
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap());
        assert!(!tracker.key(u16::from(b'W'), true, now));
        assert!(!tracker.key(0x1FF, true, now), "code outside the table");
    }
}
