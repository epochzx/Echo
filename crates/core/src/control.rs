use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{Config, Games};

// mutex held by running recorder
pub const INSTANCE: &str = "Local\\Echo.Recorder";
// recorder control events
pub const CLIP: &str = "Local\\Echo.Recorder.Clip";
pub const STOP: &str = "Local\\Echo.Recorder.Stop";
// held while recorder exits so viewer waits instead of assuming running
pub const STOPPING: &str = "Local\\Echo.Recorder.Stopping";
pub const RELOAD: &str = "Local\\Echo.Recorder.Reload";
// toggle session recording
pub const RECORD: &str = "Local\\Echo.Recorder.Record";
// manual-reset event cancelling waiting replace process
pub const REPLACE_CALLED_OFF: &str = "Local\\Echo.Recorder.Replace.CalledOff";
// mutex ensuring only one replace process waits
pub const REPLACING: &str = "Local\\Echo.Recorder.Replacing";
// shared memory holding status
pub const STATUS: &str = "Local\\Echo.Recorder.Status";

// shared memory layout: u32 counter, u32 length, utf-8 toml
pub const STATUS_SIZE: usize = 8192;
pub const STATUS_HEADER: usize = 8;

// switch active game or desktop using pid written to wanted shm
pub const SWITCH: &str = "Local\\Echo.Recorder.Switch";
// shared memory holding target pid or 0 for desktop in hybrid mode
pub const WANTED: &str = "Local\\Echo.Recorder.Wanted";
pub const WANTED_SIZE: usize = 4;
// pid 0 sentinel for switching to desktop in hybrid mode
pub const SWITCH_DESKTOP: u32 = 0;
// cap so status fits shared memory
pub const GAMES_LISTED: usize = 8;
// oldest first, extra saves still run unlisted
pub const SAVING_LISTED: usize = 4;
// max chars for art path, longer omitted
pub const PICTURE_PATH: usize = 260;

// mutex held while viewer window open
pub const VIEWER: &str = "Local\\Echo.Viewer";
// viewer control events
pub const VIEWER_SHOW: &str = "Local\\Echo.Viewer.Show";
// signaled on status change to wake viewer
pub const VIEWER_LOOK: &str = "Local\\Echo.Viewer.Look";
pub const VIEWER_CLOSE: &str = "Local\\Echo.Viewer.Close";

pub const RECORDER_EXE: &str = "echo-recorder";
pub const VIEWER_EXE: &str = "echo-viewer";

pub fn is_ours(app: &str) -> bool {
    app.eq_ignore_ascii_case(RECORDER_EXE) || app.eq_ignore_ascii_case(VIEWER_EXE)
}

// picks newer binary between sibling and target profile folder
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    // active game title or desktop, empty when idle
    pub app: String,
    // human summary of active capture, empty when idle
    pub recording: String,
    pub whole_display: bool,
    // full session recording active
    #[serde(default)]
    pub session: bool,
    // active game pid
    #[serde(default)]
    pub game: Option<u32>,
    // candidate icon paths best first, steam jpeg then exe
    #[serde(default)]
    pub logo: Vec<String>,
    // steam hero art path, empty if unavailable
    #[serde(default)]
    pub art: String,
    // active config without excluded games list to bound shm size
    pub config: Config,
    // open capturable games, active first, deduplicated by title
    #[serde(default)]
    pub games: Vec<OpenGame>,
    // pending clip saves, oldest first
    #[serde(default)]
    pub saving: Vec<Saving>,
    // minimized game waiting to restore before switching
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub waiting: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saving {
    pub id: u64,
    pub game: String,
    // duration in ms
    pub length: u64,
    // output path once writing starts, empty while queued
    #[serde(default)]
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenGame {
    pub process: u32,
    pub title: String,
}

impl Status {
    // strips unbounded excluded games list for shm
    pub fn settings(config: &Config) -> Config {
        Config {
            games: Games::default(),
            ..config.clone()
        }
    }

    // toml bytes if within shm limit
    pub fn encode(&self) -> Option<Vec<u8>> {
        let text = toml::to_string(self).ok()?.into_bytes();
        (text.len() <= STATUS_SIZE - STATUS_HEADER).then_some(text)
    }

    // progressively drops art, saving, and games to fit shm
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
        short.waiting.clear();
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
            waiting: "Mini Metro".to_owned(),
        };
        assert_eq!(
            Status::decode(&status.encode().unwrap()),
            Some(status.clone())
        );
        let idle = Status {
            app: String::new(),
            session: false,
            game: None,
            logo: Vec::new(),
            art: String::new(),
            games: Vec::new(),
            saving: Vec::new(),
            waiting: String::new(),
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
        assert!(status.waiting.is_empty());
    }

    #[test]
    fn as_many_games_as_are_listed_fit_the_memory() {
        let status = Status {
            app: "x".repeat(200),
            recording: "x".repeat(200),
            whole_display: false,
            session: true,
            game: Some(u32::MAX),
            // worst-case toml backslash escaping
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
                    // toml integer max
                    id: i64::MAX as u64,
                    game: "x".repeat(200),
                    length: i64::MAX as u64,
                    file: "\\".repeat(PICTURE_PATH),
                };
                SAVING_LISTED
            ],
            waiting: "x".repeat(200),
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
            waiting: String::new(),
        };
        assert_eq!(status.encode(), None);
        assert_eq!(status.encode_shortened(), None);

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
