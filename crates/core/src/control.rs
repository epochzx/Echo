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
/// A block of shared memory holding the recorder's [`Status`].
pub const STATUS: &str = "Local\\Replay.Recorder.Status";

/// Bytes of shared memory behind [`STATUS`]: a change counter, a length, then the text.
pub const STATUS_SIZE: usize = 8192;
/// Where the text starts in that memory.
pub const STATUS_HEADER: usize = 8;

/// A mutex the one open viewer holds for as long as its window is open.
pub const VIEWER: &str = "Local\\Replay.Viewer";
/// Events anyone may set to ask the open viewer for something: to come to the front, and
/// to close.
pub const VIEWER_SHOW: &str = "Local\\Replay.Viewer.Show";
pub const VIEWER_CLOSE: &str = "Local\\Replay.Viewer.Close";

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
    /// The settings in use. They differ from the file's until the recorder reloads.
    pub config: Config,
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
            config: Config::default(),
        };
        let text = status.encode().unwrap();
        assert_eq!(Status::decode(&text), Some(status));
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
            config: Config::default(),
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
