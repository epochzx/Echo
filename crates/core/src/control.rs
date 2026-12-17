//! What the recorder and the viewer agree on to talk to each other: the names of the
//! Windows objects the running recorder and the open viewer own, and the note the recorder
//! keeps about itself.
//!
//! Only the names, the note's wording and which build of the other program to start live
//! here; each program does its own calls.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{Config, Games};

/// A mutex the one running recorder holds for as long as it lives.
pub const INSTANCE: &str = "Local\\Echo.Recorder";
/// Events anyone may set to ask the running recorder for something.
pub const CLIP: &str = "Local\\Echo.Recorder.Clip";
pub const STOP: &str = "Local\\Echo.Recorder.Stop";
/// Held by a recorder from when it leaves its run loop until it exits, so a viewer opened
/// straight after Exit waits for it to finish rather than taking it for a running recorder.
pub const STOPPING: &str = "Local\\Echo.Recorder.Stopping";
/// Read the settings file again and carry on with what it says.
pub const RELOAD: &str = "Local\\Echo.Recorder.Reload";
/// Start recording the whole session to a file, or stop if it is being recorded.
pub const RECORD: &str = "Local\\Echo.Recorder.Record";
/// A manual-reset event that calls off an `echo-recorder replace` still waiting for the
/// recorder it replaces to go: Exit, or the window closed with Quit on Close on.
pub const REPLACE_CALLED_OFF: &str = "Local\\Echo.Recorder.Replace.CalledOff";
/// A mutex an `echo-recorder replace` holds while it waits: only one waits at a time.
pub const REPLACING: &str = "Local\\Echo.Recorder.Replacing";
/// A block of shared memory holding the recorder's [`Status`].
pub const STATUS: &str = "Local\\Echo.Recorder.Status";

/// Bytes of shared memory behind [`STATUS`]: a change counter, a length, then the text.
pub const STATUS_SIZE: usize = 8192;
/// Where the text starts in that memory.
pub const STATUS_HEADER: usize = 8;

/// Clip another of the open games. An event carries nothing, so which game goes in
/// [`WANTED`] first.
pub const SWITCH: &str = "Local\\Echo.Recorder.Switch";
/// A block of shared memory holding one number: the process id of the game [`SWITCH`]
/// asks for, as [`Status::games`] lists it.
pub const WANTED: &str = "Local\\Echo.Recorder.Wanted";
pub const WANTED_SIZE: usize = 4;
/// The most open games the status lists, so the note always fits its memory.
pub const GAMES_LISTED: usize = 8;
/// The most clips being saved the status lists, the oldest asked for first, for the same
/// reason. One asked for past them is saved all the same, only not listed until there is room.
pub const SAVING_LISTED: usize = 4;
/// The longest path the status gives for a picture of the game, in letters, for the same
/// reason. A longer one is left out.
pub const PICTURE_PATH: usize = 260;

/// A mutex the one open viewer holds for as long as its window is open.
pub const VIEWER: &str = "Local\\Echo.Viewer";
/// Events anyone may set to ask the open viewer for something: to come to the front, and
/// to close.
pub const VIEWER_SHOW: &str = "Local\\Echo.Viewer.Show";
/// Set by the recorder each time its note changes, so the open viewer reads it at once
/// rather than at its next look.
pub const VIEWER_LOOK: &str = "Local\\Echo.Viewer.Look";
pub const VIEWER_CLOSE: &str = "Local\\Echo.Viewer.Close";

/// The file name, without `.exe`, of each program that is part of this app.
pub const RECORDER_EXE: &str = "echo-recorder";
pub const VIEWER_EXE: &str = "echo-viewer";

/// True for a program that is part of this app. A clip is never filed under one.
pub fn is_ours(app: &str) -> bool {
    app.eq_ignore_ascii_case(RECORDER_EXE) || app.eq_ignore_ascii_case(VIEWER_EXE)
}

/// The build of `program`, one of the two named above, to start from the program at
/// `from`: the one beside it, or the one in the `profile` folder (`debug`, `release`)
/// next to its own, whichever was built last. The viewer looks for a `release` recorder,
/// and the recorder for a `debug` viewer.
pub fn newer_build(from: &Path, program: &str, profile: &str) -> PathBuf {
    let file = format!("{program}.exe");
    let beside = from.with_file_name(&file);
    let other = from
        .parent()
        .and_then(Path::parent)
        .map(|builds| builds.join(profile).join(&file));
    let built = |program: &Path| fs::metadata(program).and_then(|file| file.modified()).ok();
    match other {
        Some(other) if built(&other) > built(&beside) => other,
        _ => beside,
    }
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
    /// ⚠️ Without the games excluded ([`Status::settings`]): a list of any length would
    /// not fit the note's memory.
    pub config: Config,
    /// The games that are open, the one being played first: what [`SWITCH`] can choose
    /// between. One for each title, and only those with a window to record.
    #[serde(default)]
    pub games: Vec<OpenGame>,
    /// The clips asked for and not yet in the library, the oldest asked for first: being
    /// written, or waiting behind one that is. At most [`SAVING_LISTED`].
    #[serde(default)]
    pub saving: Vec<Saving>,
}

/// A clip asked for that is not in the library yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saving {
    /// Tells it from the others for as long as the recorder runs.
    pub id: u64,
    /// What it is filed under: the game's title, or "Desktop".
    pub game: String,
    /// How long it runs, in milliseconds.
    pub length: u64,
    /// The file it will be once written, from when its save starts. Empty while it waits
    /// behind another; the name is held then, but may still move on (" (2)") if something
    /// else takes it first.
    #[serde(default)]
    pub file: String,
}

/// A game that is open, as the status lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenGame {
    pub process: u32,
    pub title: String,
}

impl Status {
    /// The settings as the note carries them: all but the list of games excluded, which
    /// has no end and which nothing reads from the note.
    pub fn settings(config: &Config) -> Config {
        Config {
            games: Games::default(),
            ..config.clone()
        }
    }

    /// The text kept in shared memory. `None` if it would not fit.
    pub fn encode(&self) -> Option<Vec<u8>> {
        let text = toml::to_string(self).ok()?.into_bytes();
        (text.len() <= STATUS_SIZE - STATUS_HEADER).then_some(text)
    }

    /// As [`Status::encode`], of a note too long to fit: without the game's pictures, then
    /// without the clips being saved, then without the games that are open, for as much of
    /// it as fits. What is recorded is said for as long as anything can be.
    pub fn encode_shortened(&self) -> Option<Vec<u8>> {
        let mut short = self.clone();
        short.logo.clear();
        short.art.clear();
        if let Some(text) = short.encode() {
            return Some(text);
        }
        short.saving.clear();
        if let Some(text) = short.encode() {
            return Some(text);
        }
        short.games.clear();
        short.encode()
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
            saving: vec![
                Saving {
                    id: 3,
                    game: "Battlefield 6".to_owned(),
                    length: 300_000,
                    file: "D:\\Echo\\Clips\\Battlefield 6\\Battlefield 6 2026-12-14 21-32-32.mp4"
                        .to_owned(),
                },
                Saving {
                    id: 4,
                    game: "Battlefield 6".to_owned(),
                    length: 30_000,
                    file: String::new(),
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
            saving: Vec::new(),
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
        assert!(status.saving.is_empty());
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
            saving: vec![
                Saving {
                    // The text's numbers stop at i64's.
                    id: i64::MAX as u64,
                    game: "x".repeat(200),
                    length: i64::MAX as u64,
                    file: "\\".repeat(PICTURE_PATH),
                };
                SAVING_LISTED
            ],
        };
        assert!(status.encode().is_some());
    }

    #[test]
    fn the_note_leaves_out_the_games_excluded() {
        let mut config = Config::default();
        config.capture.fps = 30;
        config.games.excluded = vec!["x".repeat(500); 100];
        let carried = Status::settings(&config);
        assert!(carried.games.excluded.is_empty());
        assert_eq!(carried.capture, config.capture);
        assert_eq!(carried.library_dir, config.library_dir);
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
            saving: Vec::new(),
        };
        assert_eq!(status.encode(), None);
        // Nor any part of it, when what is recorded is itself too long to say.
        assert_eq!(status.encode_shortened(), None);

        // Shortened by as little as will do: here its pictures, then the clips too.
        let status = Status {
            app: "Battlefield 6".to_owned(),
            art: "x".repeat(STATUS_SIZE),
            saving: vec![Saving {
                id: 1,
                game: "Battlefield 6".to_owned(),
                length: 30_000,
                file: String::new(),
            }],
            games: vec![OpenGame {
                process: 7,
                title: "Battlefield 6".to_owned(),
            }],
            ..status
        };
        let short = |status: &Status| Status::decode(&status.encode_shortened().unwrap()).unwrap();
        let without_pictures = Status {
            art: String::new(),
            ..status.clone()
        };
        assert_eq!(short(&status), without_pictures);
        let mut longer = status;
        longer.saving[0].file = "x".repeat(STATUS_SIZE);
        assert_eq!(
            short(&longer),
            Status {
                saving: Vec::new(),
                ..without_pictures
            }
        );
    }

    #[test]
    fn our_own_programs_are_recognised() {
        assert!(is_ours("echo-viewer"));
        assert!(is_ours("Echo-Recorder"));
        assert!(!is_ours("bf6"));
    }
}
