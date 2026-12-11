//! Which game is being played, worked out from the window in front.
//!
//! A program is a game if Steam installed it, if it lives where another shop installs
//! games, or if its window fills the display edge to edge. Once seen in front, a game stays
//! the game being played until its process ends, so tabbing out to something else does not
//! end it.

use std::path::PathBuf;

use replay_core::control::is_ours;
use replay_core::games;
use windows::Win32::Foundation::HWND;

use crate::foreground::{self, Titles};

/// Set to a program's file name without `.exe` to have it count as a game. For testing the
/// recorder against an ordinary window.
const ALSO_A_GAME: &str = "REPLAY_GAME";

pub struct Watch {
    titles: Titles,
    /// The program in front at the last look.
    front: Option<Seen>,
    game: Option<Game>,
    also: Option<String>,
}

struct Seen {
    process: u32,
    file: String,
    title: String,
    path: Option<PathBuf>,
    /// The viewer or the recorder, which are never the game.
    ours: bool,
    game: bool,
}

/// The game being played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub process: u32,
    pub title: String,
    /// Its window, as a number, and the window's size. `None` once that window has gone
    /// and until the game shows another.
    pub window: Option<isize>,
    pub size: (i32, i32),
    file: String,
    path: Option<PathBuf>,
}

#[cfg(test)]
impl Game {
    /// A game with this title showing a 2560x1440 window, or none.
    pub fn for_test(process: u32, title: &str, window: Option<isize>) -> Self {
        Self {
            process,
            title: title.to_owned(),
            window,
            size: (2560, 1440),
            file: title.to_owned(),
            path: None,
        }
    }
}

impl Watch {
    pub fn new() -> Self {
        Self {
            titles: Titles::new(),
            front: None,
            game: None,
            also: std::env::var(ALSO_A_GAME).ok(),
        }
    }

    pub fn game(&self) -> Option<&Game> {
        self.game.as_ref()
    }

    /// Looks at what is in front now. True if the game being played changed: one started,
    /// ended, or put up a different window. Cheap enough for every second: a program is
    /// only looked up when a different one has come to the front.
    pub fn look(&mut self) -> bool {
        let before = self.game.clone();
        match foreground::window() {
            Some((window, process)) => {
                if self
                    .front
                    .as_ref()
                    .is_none_or(|seen| seen.process != process)
                {
                    self.front = self.identify(process);
                }
                if let Some(seen) = &mut self.front
                    && !seen.ours
                {
                    // A game from no shop we know is known by filling the display, which
                    // it may only do a moment after its window first appears.
                    if !seen.game
                        && games::a_game_when_full_screen(&seen.file)
                        && foreground::fills_its_display(window)
                    {
                        seen.game = true;
                    }
                    if seen.game {
                        show(&mut self.game, seen, window);
                    }
                }
            }
            None => self.front = None,
        }
        if let Some(game) = &mut self.game {
            if !still_running(game) {
                self.game = None;
            } else if game
                .window
                .is_some_and(|window| !foreground::is_window(window))
            {
                game.window = None;
            }
        }
        self.game != before
    }

    fn identify(&mut self, process: u32) -> Option<Seen> {
        let file = foreground::name_of(process)?;
        let ours = is_ours(&file);
        let titled = self.titles.of(process, &file);
        let also = self
            .also
            .as_deref()
            .is_some_and(|also| also.eq_ignore_ascii_case(&file));
        Some(Seen {
            process,
            title: titled.title,
            path: titled.path,
            ours,
            game: (titled.game || also) && !ours,
            file,
        })
    }
}

/// Notes that the game `seen` has `window` in front.
fn show(game: &mut Option<Game>, seen: &Seen, window: HWND) {
    let size = foreground::window_size(window);
    let number = window.0 as isize;
    match game {
        Some(game) if game.process == seen.process => {
            let area = |(width, height): (i32, i32)| i64::from(width) * i64::from(height);
            // A small window over the game (a dialog, a launcher's prompt) is not the game.
            if game.window == Some(number)
                || game.window.is_none()
                || area(size) * 2 >= area(game.size)
            {
                game.window = Some(number);
                game.size = size;
            }
        }
        _ => {
            *game = Some(Game {
                process: seen.process,
                title: seen.title.clone(),
                window: Some(number),
                size,
                file: seen.file.clone(),
                path: seen.path.clone(),
            });
        }
    }
}

/// Whether the game's process is still there. Asked by process id; a different program
/// that has been given the same id since is not the game.
fn still_running(game: &Game) -> bool {
    match &game.path {
        Some(path) => foreground::path_of(game.process).as_ref() == Some(path),
        None => foreground::name_of(game.process).as_deref() == Some(game.file.as_str()),
    }
}
