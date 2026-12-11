//! Where clips live under the library root. The layout follows Medal's, so a library reads
//! the same in Explorer: `Clips\<Game>\<clip>.mp4`, with `Thumbnails\<clip>.jpg` beside.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    root: PathBuf,
}

impl Library {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder holding one game's clips.
    pub fn clips_dir(&self, game: &str) -> PathBuf {
        self.root.join("Clips").join(folder_name(game))
    }

    pub fn thumbnails_dir(&self) -> PathBuf {
        self.root.join("Thumbnails")
    }

    /// Where a clip of `game` saved at `at` goes. The name follows Medal's pattern with
    /// our own prefix: `Replay<Game><yyyyMMddHHmmssfff>.mp4`, the game without spaces.
    pub fn clip_path(&self, game: &str, at: &ClipTime) -> PathBuf {
        let game_folder = folder_name(game);
        let compact: String = game_folder.split_whitespace().collect();
        self.clips_dir(game).join(format!(
            "Replay{compact}{:04}{:02}{:02}{:02}{:02}{:02}{:03}.mp4",
            at.year, at.month, at.day, at.hour, at.minute, at.second, at.millisecond
        ))
    }
}

/// The local wall-clock moment a clip was saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub millisecond: u16,
}

/// A game's title as a folder name: the characters Windows forbids are dropped, as are the
/// trailing dots and spaces it strips silently.
fn folder_name(game: &str) -> String {
    let kept: String = game
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
        .collect();
    let name = kept.trim().trim_end_matches(['.', ' ']);
    if name.is_empty() {
        "Unknown".to_owned()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_title_is_kept() {
        assert_eq!(folder_name("Battlefield 6"), "Battlefield 6");
    }

    #[test]
    fn forbidden_characters_are_dropped() {
        assert_eq!(
            folder_name("Call of Duty: Black Ops 7"),
            "Call of Duty Black Ops 7"
        );
        assert_eq!(folder_name("What?/Why*"), "WhatWhy");
    }

    #[test]
    fn trailing_dots_and_spaces_are_dropped() {
        assert_eq!(folder_name("  S.T.A.L.K.E.R. "), "S.T.A.L.K.E.R");
    }

    #[test]
    fn nothing_left_is_unknown() {
        assert_eq!(folder_name(" ?. "), "Unknown");
    }

    #[test]
    fn clip_is_named_for_its_game_and_moment() {
        let at = ClipTime {
            year: 2026,
            month: 12,
            day: 11,
            hour: 23,
            minute: 13,
            second: 37,
            millisecond: 74,
        };
        assert_eq!(
            Library::new(r"D:\Replay").clip_path("Battlefield 6", &at),
            Path::new(r"D:\Replay\Clips\Battlefield 6\ReplayBattlefield620261211231337074.mp4")
        );
    }

    #[test]
    fn clips_sit_under_their_game() {
        let library = Library::new(r"D:\Replay");
        assert_eq!(
            library.clips_dir("Battlefield 6"),
            Path::new(r"D:\Replay\Clips\Battlefield 6")
        );
        assert_eq!(library.thumbnails_dir(), Path::new(r"D:\Replay\Thumbnails"));
    }
}
