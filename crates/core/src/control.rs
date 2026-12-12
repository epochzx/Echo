//! What the recorder and the viewer agree on to talk to each other: the names of the
//! Windows objects the running recorder and the open viewer own, and the note the recorder
//! keeps about itself.
//!
//! Only the names and the note's wording live here; each program does its own calls.

use serde::{Deserialize, Serialize};

use crate::config::Config;

/// A mutex the one running recorder holds for as long as it lives.
pub const INSTANCE: &str = "Local\\Replay.Recorder";
/// Events anyone may set to ask the running recorder for something.
pub const CLIP: &str = "Local\\Replay.Recorder.Clip";
pub const STOP: &str = "Local\\Replay.Recorder.Stop";
/// Read the settings file again and carry on with what it says.
pub const RELOAD: &str = "Local\\Replay.Recorder.Reload";
/// Start recording the whole session to a file, or stop if it is being recorded.
pub const RECORD: &str = "Local\\Replay.Recorder.Record";
/// A block of shared memory holding the recorder's [`Status`].
pub const STATUS: &str = "Local\\Replay.Recorder.Status";

/// Bytes of shared memory behind [`STATUS`]: a change counter, a length, then the text.
pub const STATUS_SIZE: usize = 8192;
/// Where the text starts in that memory.
pub const STATUS_HEADER: usize = 8;

/// Clip another of the open games. An event carries nothing, so which game goes in
/// [`WANTED`] first.
pub const SWITCH: &str = "Local\\Replay.Recorder.Switch";
/// A block of shared memory holding one number: the process id of the game [`SWITCH`]
/// asks for, as [`Status::games`] lists it.
pub const WANTED: &str = "Local\\Replay.Recorder.Wanted";
pub const WANTED_SIZE: usize = 4;
/// The most open games the status lists, so the note always fits its memory.
pub const GAMES_LISTED: usize = 8;
/// The longest path the status gives for a picture of the game, in letters, for the same
/// reason. A longer one is left out.
pub const PICTURE_PATH: usize = 260;

/// A mutex the one open viewer holds for as long as its window is open.
pub const VIEWER: &str = "Local\\Replay.Viewer";
/// Events anyone may set to ask the open viewer for something: to come to the front, and
/// to close.
pub const VIEWER_SHOW: &str = "Local\\Replay.Viewer.Show";
pub const VIEWER_CLOSE: &str = "Local\\Replay.Viewer.Close";
/// Set in the environment of a viewer the tray icon starts: an [`AskedAt`], which the
/// viewer writes into its note of how long opening took.
pub const VIEWER_ASKED: &str = "REPLAY_ASKED";

/// When a viewer the tray icon starts was asked for, each time in microseconds since 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AskedAt {
    /// When the mouse came over the icon, before it was clicked. None when it was not
    /// seen to: the keyboard.
    pub hovered: Option<u64>,
    /// When the recorder heard the mouse button go down on the icon, which Explorer
    /// tells it only as the button comes up. None for a choice from its menu, or with
    /// the keyboard.
    pub pressed: Option<u64>,
    /// When the recorder heard that the viewer is wanted.
    pub chosen: u64,
    /// When the recorder asked Windows to start the viewer.
    pub started: u64,
}

impl AskedAt {
    /// As it is written in the viewer's environment: the four times with commas between,
    /// 0 for one there was none of.
    pub fn written(&self) -> String {
        format!(
            "{},{},{},{}",
            self.hovered.unwrap_or(0),
            self.pressed.unwrap_or(0),
            self.chosen,
            self.started
        )
    }

    /// Reads what [`AskedAt::written`] wrote. `None` for anything else.
    pub fn read(text: &str) -> Option<Self> {
        let mut times = text.split(',').map(|time| time.parse::<u64>().ok());
        let mut next = || times.next().flatten();
        let (hovered, pressed, chosen, started) = (next()?, next()?, next()?, next()?);
        times.next().is_none().then_some(Self {
            hovered: (hovered != 0).then_some(hovered),
            pressed: (pressed != 0).then_some(pressed),
            chosen,
            started,
        })
    }
}

/// The file name, without `.exe`, of each program that is part of this app.
pub const RECORDER_EXE: &str = "replay-recorder";
pub const VIEWER_EXE: &str = "replay-viewer";

/// True for a program that is part of this app. A clip is never filed under one.
pub fn is_ours(app: &str) -> bool {
    app.eq_ignore_ascii_case(RECORDER_EXE) || app.eq_ignore_ascii_case(VIEWER_EXE)
}

/// What the running recorder says about itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// What a clip saved now would be filed under: the game's title, or "Desktop". Empty
    /// when nothing is being recorded.
    pub app: String,
    /// What is being recorded, in words: size, frame rate, quality, encoder. Empty when
    /// nothing is.
    pub recording: String,
    /// The picture is a whole display, not one game's window.
    pub whole_display: bool,
    /// The whole session is being written to a file, not only kept for clips.
    #[serde(default)]
    pub session: bool,
    /// The process id of the game being played, while there is one.
    #[serde(default)]
    pub game: Option<u32>,
    /// The files the logo of the game being played can be taken from, the best first:
    /// Steam's small picture of it (a JPEG), then its program file, for its icon. None
    /// with no game.
    #[serde(default)]
    pub logo: Vec<String>,
    /// The file holding art of the game being played, to go behind its name: Steam's wide
    /// picture of it (a JPEG). Empty with no game, and for a game Steam has no such
    /// picture of.
    #[serde(default)]
    pub art: String,
    /// The settings in use. They differ from the file's until the recorder reloads.
    pub config: Config,
    /// The games that are open, the one being played first: what [`SWITCH`] can choose
    /// between. One for each title, and only those with a window to record.
    #[serde(default)]
    pub games: Vec<OpenGame>,
}

/// A game that is open, as the status lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenGame {
    pub process: u32,
    pub title: String,
}

impl Status {
    /// The text kept in shared memory. `None` if it would not fit.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let text = toml::to_string(self).ok()?.into_bytes();
        (text.len() <= STATUS_SIZE - STATUS_HEADER).then_some(text)
    }

    pub fn decode(text: &[u8]) -> Option<Self> {
        toml::from_str(std::str::from_utf8(text).ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_reads_back_as_written() {
        let status = Status {
            app: "bf6".to_owned(),
            recording: "2560x1440 at 60 fps, 50 Mbps H.265 on \"an encoder\"".to_owned(),
            whole_display: true,
            session: true,
            game: Some(4120),
            logo: vec![
                "C:\\Games\\Steam\\appcache\\librarycache\\2807960\\3059e94f.jpg".to_owned(),
                "C:\\Games\\Steam\\steamapps\\common\\Battlefield 6\\bf6.exe".to_owned(),
            ],
            art: "C:\\Games\\Steam\\appcache\\librarycache\\2807960\\library_hero.jpg".to_owned(),
            config: Config::default(),
            games: vec![
                OpenGame {
                    process: 4120,
                    title: "Battlefield 6".to_owned(),
                },
                OpenGame {
                    process: 977,
                    title: "Mini Metro".to_owned(),
                },
            ],
        };
        let text = status.encode().unwrap();
        assert_eq!(Status::decode(&text), Some(status.clone()));
        // With no game open there is none to name and none to list.
        let idle = Status {
            app: String::new(),
            session: false,
            game: None,
            logo: Vec::new(),
            art: String::new(),
            games: Vec::new(),
            ..status
        };
        assert_eq!(Status::decode(&idle.encode().unwrap()), Some(idle));
    }

    #[test]
    fn a_status_from_before_games_were_listed_still_reads() {
        let old = "app = \"bf6\"\nrecording = \"\"\nwhole_display = false\n[config]\n";
        let status = Status::decode(old.as_bytes()).unwrap();
        assert_eq!((status.game, status.games.len()), (None, 0));
        assert!(!status.session);
        assert!(status.logo.is_empty() && status.art.is_empty());
    }

    #[test]
    fn as_many_games_as_are_listed_fit_the_memory() {
        let status = Status {
            app: "x".repeat(200),
            recording: "x".repeat(200),
            whole_display: false,
            session: true,
            game: Some(u32::MAX),
            // Backslashes, which the text may write twice over.
            logo: vec!["\\".repeat(PICTURE_PATH); 2],
            art: "\\".repeat(PICTURE_PATH),
            config: Config {
                library_dir: "x".repeat(260).into(),
                ..Config::default()
            },
            games: vec![
                OpenGame {
                    process: u32::MAX,
                    title: "x".repeat(200),
                };
                GAMES_LISTED
            ],
        };
        assert!(status.encode().is_some());
    }

    #[test]
    fn when_a_viewer_was_asked_for_reads_back_as_written() {
        let clicked = AskedAt {
            hovered: Some(1_780_999_999_400_000),
            pressed: Some(1_781_000_000_000_000),
            chosen: 1_781_000_000_090_000,
            started: 1_781_000_000_091_000,
        };
        assert_eq!(AskedAt::read(&clicked.written()), Some(clicked));
        let from_the_menu = AskedAt {
            pressed: None,
            ..clicked
        };
        assert_eq!(from_the_menu.written().split(',').nth(1), Some("0"));
        assert_eq!(AskedAt::read(&from_the_menu.written()), Some(from_the_menu));
        let with_the_keyboard = AskedAt {
            hovered: None,
            ..from_the_menu
        };
        assert_eq!(
            AskedAt::read(&with_the_keyboard.written()),
            Some(with_the_keyboard)
        );
        for rubbish in ["", "1,2,3", "1,2,3,4,5", "1,two,3,4", "-1,2,3,4"] {
            assert_eq!(AskedAt::read(rubbish), None, "{rubbish}");
        }
    }

    #[test]
    fn rubbish_is_no_status() {
        assert_eq!(Status::decode(b""), None);
        assert_eq!(Status::decode(&[0xFF, 0xFE, 0x00]), None);
        assert_eq!(Status::decode(b"app = 3"), None);
    }

    #[test]
    fn a_status_too_long_for_the_memory_is_not_written() {
        let status = Status {
            app: "x".repeat(STATUS_SIZE),
            recording: String::new(),
            whole_display: false,
            session: false,
            game: None,
            logo: Vec::new(),
            art: String::new(),
            config: Config::default(),
            games: Vec::new(),
        };
        assert_eq!(status.encode(), None);
    }

    #[test]
    fn our_own_programs_are_recognised() {
        assert!(is_ours("replay-viewer"));
        assert!(is_ours("Replay-Recorder"));
        assert!(!is_ours("bf6"));
    }
}
