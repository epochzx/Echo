//! Keyboard shortcuts: how one is written in the settings file, and how key presses are
//! matched against it. A shortcut's key can be a mouse button other than the left and the
//! right (`Mouse3`, `Mouse4`, `Mouse5`), which Windows numbers among the keys.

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
/// The modifiers, in the order a tracker keeps when each went down.
const MODIFIERS: [u16; 4] = [CONTROL, ALT, SHIFT, WIN];

/// How long a modifier must have been counted as down before Windows' own word that it is
/// up is taken over what was heard (`Tracker::catch_up`). One let go a moment ago may still
/// be on its way to the recorder; one whose coming up was never heard (the lock screen,
/// Ctrl+Alt+Del) has been down far longer.
const STUCK: Duration = Duration::from_secs(2);

/// A key's code with the left and right variants of a modifier counted as the one modifier.
fn one_modifier(code: u16) -> u16 {
    match code {
        0xA0 | 0xA1 => SHIFT,
        0xA2 | 0xA3 => CONTROL,
        0xA4 | 0xA5 => ALT,
        0x5C => WIN,
        other => other,
    }
}

/// The mouse's middle button, and its two on the side: back, then forward. Windows has
/// no others: a mouse's further buttons reach it as keys of the keyboard, if at all. The
/// left and the right have no name here, so they are never a hotkey.
pub const MOUSE_BUTTONS: [u16; 3] = [0x04, 0x05, 0x06];

const NAMED: &[(&str, u16)] = &[
    ("Mouse3", 0x04),
    ("Mouse4", 0x05),
    ("Mouse5", 0x06),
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

    /// Whether its key is a button of the mouse.
    pub fn is_mouse(self) -> bool {
        MOUSE_BUTTONS.contains(&self.key)
    }

    /// Whether the two are the same keys, pressed or held.
    pub fn same_keys(self, other: Self) -> bool {
        self.keys() == other.keys()
    }

    /// Whether this one, pressed, has to wait for its key to come up before it acts:
    /// its keys are also `other`'s, which is held, and the two cannot be told apart as
    /// they go down. Let go within `HOLD` it is this one, and kept down it is the other.
    pub fn waits_for(self, other: Self) -> bool {
        !self.hold && other.hold && self.same_keys(other)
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
    /// Whether the hotkey, pressed, acts only as its key comes up (`Hotkey::waits_for`).
    waits: bool,
    down: [bool; 256],
    /// When each modifier went down, in `MODIFIERS`' order, while it is counted as down.
    went_down: [Option<Instant>; 4],
    /// When the keys of a hotkey that is held went down. None once they are let go, a
    /// modifier is changed, or the hold has been heard.
    since: Option<Instant>,
    /// When the keys of a hotkey that waits went down, until one of them comes up.
    armed: Option<Instant>,
}

impl Tracker {
    /// `waits` is whether the hotkey, pressed, acts only as its key comes up, for one
    /// whose keys are another's that is held (`Hotkey::waits_for`).
    pub fn new(hotkey: Hotkey, waits: bool) -> Self {
        Self {
            hotkey,
            waits,
            down: [false; 256],
            went_down: [None; 4],
            since: None,
            armed: None,
        }
    }

    /// Listens for another hotkey from now on. Which keys are down is kept: a key still
    /// down from setting the hotkey is not taken for a new press of it.
    pub fn rebind(&mut self, hotkey: Hotkey, waits: bool) {
        self.hotkey = hotkey;
        self.waits = waits;
        self.since = None;
        self.armed = None;
    }

    /// Records one key going down or up at `now`, and is true when the hotkey acts.
    ///
    /// One that is pressed acts as its key goes down, not repeated from being held, with
    /// exactly its modifiers held. One that waits acts instead as that key, or one of its
    /// own modifiers, comes up within `HOLD` of that: a press kept down longer is the
    /// other hotkey's, and other modifiers going down meanwhile change nothing.
    ///
    /// One that is held starts the wait `due` and `held` tell of as its keys go down
    /// that way. It is true here only when a key is heard after that wait is over and
    /// before `held` was asked: the clock decides, not whoever asks first. Keys that are
    /// no part of the hotkey leave the wait alone, as a game is played all through it.
    pub fn key(&mut self, code: u16, pressed: bool, now: Instant) -> bool {
        // Kept down long enough before this key was heard, whatever this key is.
        let held = self.held(now);
        // Left and right variants count as the one modifier.
        let code = one_modifier(code);
        let Some(slot) = self.down.get_mut(usize::from(code)) else {
            return held;
        };
        let was_down = std::mem::replace(slot, pressed);
        if let Some(modifier) = MODIFIERS.iter().position(|&modifier| modifier == code) {
            let went_down = &mut self.went_down[modifier];
            if !pressed {
                *went_down = None;
            } else if !was_down {
                *went_down = Some(now);
            }
        }
        let modifiers = self.down(CONTROL) == self.hotkey.ctrl
            && self.down(ALT) == self.hotkey.alt
            && self.down(SHIFT) == self.hotkey.shift
            && self.down(WIN) == self.hotkey.win;
        if code != self.hotkey.key {
            if !modifiers {
                self.since = None;
            }
            let own = match code {
                CONTROL => self.hotkey.ctrl,
                ALT => self.hotkey.alt,
                SHIFT => self.hotkey.shift,
                WIN => self.hotkey.win,
                _ => false,
            };
            return held || (own && !pressed && self.let_go(now));
        }
        if !pressed {
            self.since = None;
            return held || self.let_go(now);
        }
        if was_down || !modifiers {
            return held;
        }
        if self.hotkey.hold {
            self.since = Some(now);
        } else if self.waits {
            self.armed = Some(now);
        } else {
            return true;
        }
        held
    }

    /// Lets go of each modifier counted as down that Windows says is up, as the hotkey's
    /// own key goes down at `now`, before `key` is told of it. A modifier whose coming up
    /// was never heard (Win+L, Ctrl+Alt+Del: the lock screen takes it) would otherwise keep
    /// the hotkey from matching until that modifier was pressed again. `down_now` is
    /// Windows' own word on whether a key is down, read as this runs.
    ///
    /// It is taken only when it says the hotkey's own key is down, which it has just been
    /// heard to be: a reading that says otherwise is no reading. And only for a modifier
    /// counted as down for `STUCK`: one let go a moment ago, while this key's going down
    /// was on its way, was down with it. A modifier is never counted as down by it.
    pub fn catch_up(
        &mut self,
        code: u16,
        pressed: bool,
        now: Instant,
        down_now: impl Fn(u16) -> bool,
    ) {
        let code = one_modifier(code);
        if !pressed || code != self.hotkey.key || self.down(code) || !down_now(code) {
            return;
        }
        for (modifier, went_down) in MODIFIERS.into_iter().zip(&mut self.went_down) {
            let stuck = went_down.is_some_and(|at| now.saturating_duration_since(at) >= STUCK);
            if stuck && !down_now(modifier) {
                self.down[usize::from(modifier)] = false;
                *went_down = None;
            }
        }
    }

    /// Ends the press of a hotkey that waits. True when it was let go soon enough to be
    /// that hotkey, and not the one held.
    fn let_go(&mut self, now: Instant) -> bool {
        self.armed.take().is_some_and(|armed| now < armed + HOLD)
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
    fn a_mouse_button_but_the_left_and_right_is_a_key() {
        for (text, code) in [("Mouse3", 0x04), ("Mouse4", 0x05), ("Mouse5", 0x06)] {
            let hotkey = Hotkey::parse(text).unwrap();
            assert_eq!(hotkey.key, code);
            assert!(hotkey.is_mouse());
        }
        for text in [
            "Mouse4",
            "Ctrl+Mouse5",
            "Mouse3 (Hold)",
            "Alt+Shift+Mouse4 (Hold)",
        ] {
            assert_eq!(Hotkey::parse(text).unwrap().to_string(), text);
        }
        assert_eq!(
            Hotkey::parse("ctrl+mouse4").unwrap(),
            Hotkey::parse("Ctrl+Mouse4").unwrap()
        );
        assert!(!Hotkey::parse("F7").unwrap().is_mouse());
        for text in ["Mouse1", "Mouse2", "Mouse6", "Mouse0"] {
            assert!(Hotkey::parse(text).is_err(), "{text}");
        }
        // No name at all is the left button's code or the right's.
        assert!(NAMED.iter().all(|(_, code)| *code > 0x02));
    }

    #[test]
    fn a_mouse_button_is_heard_like_a_key() {
        let now = Instant::now();
        let mut tracker = Tracker::new(Hotkey::parse("Ctrl+Mouse4").unwrap(), false);
        assert!(!tracker.key(0x05, true, now), "modifier missing");
        tracker.key(0x05, false, now);
        tracker.key(0xA2, true, now);
        assert!(tracker.key(0x05, true, now));
        assert!(!tracker.key(0x06, true, now), "the other side button");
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
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap(), false);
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
        let mut plain = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        plain.key(CONTROL, true, now);
        assert!(!plain.key(F7, true, now), "extra modifier held");

        let mut combo = Tracker::new(Hotkey::parse("Ctrl+F7").unwrap(), false);
        assert!(!combo.key(F7, true, now), "modifier missing");
        combo.key(F7, false, now);
        combo.key(0xA3, true, now); // right control
        assert!(combo.key(F7, true, now));
    }

    #[test]
    fn a_held_key_fires_once_it_has_been_down_long_enough() {
        let start = Instant::now();
        let short = HOLD - Duration::from_millis(1);
        let mut tracker = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap(), false);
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
        let mut tracker = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap(), false);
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
        let mut plain = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap(), false);
        plain.key(F7, true, start);
        plain.key(SHIFT, true, start + Duration::from_secs(1));
        assert_eq!(plain.due(), None, "a modifier joined");
        plain.key(SHIFT, false, start + Duration::from_secs(1));
        assert!(
            !plain.held(start + HOLD),
            "and leaving does not bring it back"
        );

        let mut combo = Tracker::new(Hotkey::parse("Alt+F7 (Hold)").unwrap(), false);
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
        let mut tracker = Tracker::new(Hotkey::parse("F9").unwrap(), false);
        // F7 goes down in the settings, is set as the key, and repeats.
        assert!(!tracker.key(F7, true, now));
        tracker.rebind(Hotkey::parse("F7").unwrap(), false);
        assert!(!tracker.key(F7, true, now), "repeating from before");
        tracker.key(F7, false, now);
        assert!(tracker.key(F7, true, now));
        // The same for one that is held, and a wait under way ends with the old key.
        tracker.key(F7, false, now);
        tracker.rebind(Hotkey::parse("F7 (Hold)").unwrap(), false);
        tracker.key(F7, true, now);
        assert!(tracker.due().is_some());
        tracker.rebind(Hotkey::parse("F7 (Hold)").unwrap(), false);
        assert_eq!(tracker.due(), None);
        assert!(!tracker.key(F7, true, now));
        assert_eq!(tracker.due(), None);
    }

    #[test]
    fn a_held_key_let_go_late_is_still_held_though_nothing_asked_in_time() {
        // The timer that asks runs late when the recorder is busy: the clock decides.
        let start = Instant::now();
        let mut tracker = Tracker::new(Hotkey::parse("F7 (Hold)").unwrap(), false);
        tracker.key(F7, true, start);
        assert!(tracker.key(F7, false, start + HOLD), "let go as it ended");
        assert!(!tracker.held(start + HOLD * 2), "once");
        // Another key heard after the wait and before the timer says so too.
        tracker.key(F7, true, start + HOLD * 2);
        assert!(tracker.key(u16::from(b'W'), true, start + HOLD * 3));
        assert!(!tracker.key(F7, false, start + HOLD * 4), "once");
        // Even a code that is no key.
        tracker.key(F7, true, start + HOLD * 4);
        assert!(tracker.key(0x1FF, true, start + HOLD * 5));
    }

    #[test]
    fn only_a_pressed_key_whose_keys_are_also_held_waits() {
        let f7 = Hotkey::parse("F7").unwrap();
        assert!(f7.waits_for(f7.held()));
        assert!(!f7.held().waits_for(f7), "the one held never waits");
        assert!(!f7.waits_for(f7), "the same key twice is one key");
        assert!(!f7.held().waits_for(f7.held()));
        let alt_f7 = Hotkey::parse("Alt+F7").unwrap();
        assert!(!f7.waits_for(alt_f7.held()), "other keys");
        assert!(!f7.waits_for(alt_f7));
    }

    /// The clip key pressed and the record key the same key held, each told every key
    /// at the same moments, as the recorder tells them: (clips, records).
    fn pair(clip: &str, record: &str) -> impl FnMut(u16, bool, Instant) -> (bool, bool) {
        let clip = Hotkey::parse(clip).unwrap();
        let record = Hotkey::parse(record).unwrap();
        let mut clips = Tracker::new(clip, clip.waits_for(record));
        let mut records = Tracker::new(record, record.waits_for(clip));
        move |code, pressed, now| {
            (
                clips.key(code, pressed, now),
                records.key(code, pressed, now),
            )
        }
    }

    #[test]
    fn one_key_pressed_for_one_and_held_for_the_other_is_told_as_it_comes_up() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut key = pair("F7", "F7 (Hold)");
        // Let go soon: a clip, as the key comes up and not before.
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(key(F7, true, start + ms(500)), (false, false), "repeating");
        assert_eq!(key(F7, false, start + ms(1999)), (true, false));
        // Kept down: a recording, and nothing as it then comes up.
        let start = start + HOLD * 2;
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(key(F7, false, start + HOLD), (false, true));
        // The same with the game's keys going down and up through both.
        let start = start + HOLD * 2;
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(key(u16::from(b'W'), true, start + ms(100)), (false, false));
        assert_eq!(key(u16::from(b'W'), false, start + ms(200)), (false, false));
        assert_eq!(key(F7, false, start + ms(300)), (true, false));
        assert_eq!(key(F7, true, start + ms(400)), (false, false));
        assert_eq!(key(u16::from(b'W'), true, start + ms(500)), (false, false));
        assert_eq!(key(F7, false, start + ms(400) + HOLD * 2), (false, true));
    }

    #[test]
    fn the_pair_works_whichever_of_the_two_is_held() {
        let start = Instant::now();
        let mut key = pair("Alt+F7 (Hold)", "Alt+F7");
        key(ALT, true, start);
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(
            key(F7, false, start + Duration::from_secs(1)),
            (false, true)
        );
        assert_eq!(key(F7, true, start + HOLD), (false, false));
        assert_eq!(key(F7, false, start + HOLD * 2), (true, false));
    }

    #[test]
    fn a_key_that_waits_ends_its_press_as_any_of_its_keys_comes_up() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut key = pair("Alt+F7", "Alt+F7 (Hold)");
        // Alt let go first, as it often is: that is the press ending, and the key
        // coming up after it is nothing more.
        key(ALT, true, start);
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(key(ALT, false, start + second), (true, false));
        assert_eq!(key(F7, false, start + second), (false, false));
        // Let go late, it is neither: the hold ended with Alt, before it was done.
        let start = start + HOLD * 2;
        key(ALT, true, start);
        key(F7, true, start);
        assert_eq!(key(ALT, false, start + second), (true, false));
        assert_eq!(key(F7, false, start + HOLD * 2), (false, false));
        // Another modifier going down ends the hold and leaves the press a press.
        let start = start + HOLD * 3;
        let mut key = pair("F7", "F7 (Hold)");
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(key(SHIFT, true, start + second), (false, false));
        assert_eq!(key(F7, false, start + second), (true, false));
        key(SHIFT, false, start + second);
        // And kept down past the wait after that, it is nothing.
        let start = start + HOLD;
        assert_eq!(key(F7, true, start), (false, false));
        assert_eq!(key(SHIFT, true, start + second), (false, false));
        assert_eq!(key(F7, false, start + HOLD), (false, false));
        // Gone down with a modifier too many, it is no press at all.
        assert_eq!(key(F7, true, start + HOLD), (false, false));
        assert_eq!(key(F7, false, start + HOLD), (false, false));
    }

    #[test]
    fn a_key_that_waits_no_longer_does_once_the_other_is_another_key() {
        let now = Instant::now();
        let f7 = Hotkey::parse("F7").unwrap();
        let mut tracker = Tracker::new(f7, true);
        assert!(!tracker.key(F7, true, now));
        // Set again while its key is down, the press under way is dropped.
        tracker.rebind(f7, false);
        assert!(!tracker.key(F7, false, now));
        assert!(tracker.key(F7, true, now), "on the press again");
    }

    #[test]
    fn a_key_with_a_modifier_is_not_the_same_key_without() {
        let now = Instant::now();
        // The clip key and the record key as they are at first, each told every key.
        let mut clip = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        let mut record = Tracker::new(Hotkey::parse("Alt+F7").unwrap(), false);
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
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        assert!(!tracker.key(u16::from(b'W'), true, now));
        assert!(!tracker.key(0x1FF, true, now), "code outside the table");
    }

    /// Windows' word on which keys are down: these, and no others.
    fn windows_says(down: &[u16]) -> impl Fn(u16) -> bool {
        move |code| down.contains(&code)
    }

    #[test]
    fn a_modifier_whose_coming_up_was_never_heard_is_let_go() {
        let start = Instant::now();
        let later = start + Duration::from_secs(30);
        // Win+L: Win and L go down, and the lock screen takes both coming up.
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        tracker.key(0x5C, true, start);
        tracker.key(u16::from(b'L'), true, start);
        let mut unheard = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        unheard.key(0x5C, true, start);
        assert!(!unheard.key(F7, true, later), "stuck without Windows' word");
        // Back from the lock screen, F7 is pressed: Windows says only F7 is down.
        tracker.catch_up(F7, true, later, windows_says(&[F7]));
        assert!(tracker.key(F7, true, later));
        // And a hotkey with that modifier no longer matches without it.
        let mut with_win = Tracker::new(Hotkey::parse("Win+F7").unwrap(), false);
        with_win.key(WIN, true, start);
        with_win.catch_up(F7, true, later, windows_says(&[F7]));
        assert!(!with_win.key(F7, true, later));
    }

    #[test]
    fn windows_is_not_taken_at_its_word_where_it_could_be_wrong() {
        let start = Instant::now();
        let later = start + Duration::from_secs(30);
        // A reading that says the key just heard going down is up is no reading.
        let mut tracker = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        tracker.key(ALT, true, start);
        tracker.catch_up(F7, true, later, windows_says(&[]));
        assert!(!tracker.key(F7, true, later));
        // Alt+F7 pressed and Alt let go before the recorder heard F7: Alt was down with it.
        let soon = start + Duration::from_millis(300);
        let (mut clip, mut record) = (
            Tracker::new(Hotkey::parse("F7").unwrap(), false),
            Tracker::new(Hotkey::parse("Alt+F7").unwrap(), false),
        );
        for tracker in [&mut clip, &mut record] {
            tracker.key(ALT, true, start);
            tracker.catch_up(F7, true, soon, windows_says(&[F7]));
        }
        assert_eq!(
            (clip.key(F7, true, soon), record.key(F7, true, soon)),
            (false, true)
        );
        // Only the hotkey's own key going down asks, and never to add a modifier.
        let mut combo = Tracker::new(Hotkey::parse("Ctrl+F7").unwrap(), false);
        combo.catch_up(F7, true, later, windows_says(&[CONTROL, F7]));
        assert!(!combo.key(F7, true, later), "Ctrl was never heard");
        let mut other = Tracker::new(Hotkey::parse("F7").unwrap(), false);
        other.key(SHIFT, true, start);
        other.catch_up(
            u16::from(b'W'),
            true,
            later,
            windows_says(&[u16::from(b'W')]),
        );
        other.catch_up(F7, false, later, windows_says(&[]));
        assert!(!other.key(F7, true, later), "Shift is still counted");
    }
}
