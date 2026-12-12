//! Which game is being played, worked out from the window in front.
//!
//! A program is a game if Steam installed it, if it lives where another shop installs
//! games, or if its window fills the display edge to edge. Once seen in front, a game stays
//! the game being played until its process ends, so tabbing out to something else does not
//! end it.
//!
//! More than one game can be open. Each stays known until its process ends, and the one
//! being played is the one whose window was last in front. One picked in the viewer is
//! played instead, whichever is in front, until another is picked or it ends.

use std::path::PathBuf;

use replay_core::control::is_ours;
use replay_core::games;

use crate::foreground::{self, Titles};

/// Set to a program's file name without `.exe` to have it count as a game. For testing the
/// recorder against an ordinary window.
const ALSO_A_GAME: &str = "REPLAY_GAME";

pub struct Watch {
    titles: Titles,
    /// The program in front at the last look.
    front: Option<Seen>,
    open: Open,
    also: Option<String>,
}

/// The games that are open, and which of them is being played.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Open {
    /// Every game seen in front that is still running, the one last brought to the front
    /// at the end.
    games: Vec<Game>,
    /// The process of the one being played.
    playing: Option<u32>,
    /// The process of the one picked in the viewer, which is played whichever is in front
    /// for as long as it is open.
    picked: Option<u32>,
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
            open: Open::default(),
            also: std::env::var(ALSO_A_GAME).ok(),
        }
    }

    /// The game being played.
    pub fn game(&self) -> Option<&Game> {
        self.open.game()
    }

    /// Every game that is open, the one last brought to the front at the end.
    pub fn games(&self) -> &[Game] {
        &self.open.games
    }

    /// Has the open game with this process be the one played, as picked in the viewer. It
    /// stays so, whichever game is in front, until another is picked or it ends. True if
    /// that changed which game is played.
    pub fn play(&mut self, process: u32) -> bool {
        self.open.play(process)
    }

    /// Looks at what is in front now. True if the game being played changed (one started,
    /// ended, or put up a different window) or another game opened or closed. Cheap enough
    /// for every second: a program is only looked up when a different one has come to the
    /// front.
    pub fn look(&mut self) -> bool {
        let before = self.open.clone();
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
                        self.open
                            .front(seen, window.0 as isize, foreground::window_size(window));
                    }
                }
            }
            None => self.front = None,
        }
        self.open.tidy(still_running, foreground::is_window);
        self.open != before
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

impl Open {
    fn game(&self) -> Option<&Game> {
        let playing = self.playing?;
        self.games.iter().find(|game| game.process == playing)
    }

    /// Notes that the game `seen` has `window`, of this size, in front. The game in front
    /// is the game being played, unless one was picked.
    fn front(&mut self, seen: &Seen, window: isize, size: (i32, i32)) {
        match self
            .games
            .iter()
            .position(|game| game.process == seen.process)
        {
            Some(place) => {
                // Kept in the order they were last in front.
                if place + 1 != self.games.len() {
                    let game = self.games.remove(place);
                    self.games.push(game);
                }
                let game = self.games.last_mut().expect("just put there");
                let area = |(width, height): (i32, i32)| i64::from(width) * i64::from(height);
                // A small window over the game (a dialog, a launcher's prompt) is not the game.
                if game.window == Some(window)
                    || game.window.is_none()
                    || area(size) * 2 >= area(game.size)
                {
                    game.window = Some(window);
                    game.size = size;
                }
            }
            None => self.games.push(Game {
                process: seen.process,
                title: seen.title.clone(),
                window: Some(window),
                size,
                file: seen.file.clone(),
                path: seen.path.clone(),
            }),
        }
        if self.picked.is_none() {
            self.playing = Some(seen.process);
        }
    }

    fn play(&mut self, process: u32) -> bool {
        if !self.games.iter().any(|game| game.process == process) {
            return false;
        }
        // Held even when it is the one played already: it is then kept through another
        // coming to the front.
        self.picked = Some(process);
        let changed = self.playing != Some(process);
        self.playing = Some(process);
        changed
    }

    /// Lets go of the games that have ended and the windows that have closed. When the
    /// game being played has ended, the one last in front of those still open is played,
    /// and a pick ends with the game picked.
    fn tidy(&mut self, running: impl Fn(&Game) -> bool, is_window: impl Fn(isize) -> bool) {
        self.games.retain(running);
        for game in &mut self.games {
            if game.window.is_some_and(|window| !is_window(window)) {
                game.window = None;
            }
        }
        if self
            .picked
            .is_some_and(|picked| self.games.iter().all(|game| game.process != picked))
        {
            self.picked = None;
        }
        if self.game().is_none() {
            self.playing = self.games.last().map(|game| game.process);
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

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: (i32, i32) = (2560, 1440);

    fn seen(process: u32, title: &str) -> Seen {
        Seen {
            process,
            file: title.to_owned(),
            title: title.to_owned(),
            path: None,
            ours: false,
            game: true,
        }
    }

    /// Three games, brought to the front one after another.
    fn three() -> Open {
        let mut open = Open::default();
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(2, "Beta"), 20, WHOLE);
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        open
    }

    fn played(open: &Open) -> Option<&str> {
        open.game().map(|game| game.title.as_str())
    }

    #[test]
    fn the_game_in_front_is_played_and_the_others_stay_open() {
        let mut open = Open::default();
        assert_eq!(played(&open), None);
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Alpha"));
        open.front(&seen(2, "Beta"), 20, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.games.len(), 2);
        // Back in front, the first is the one played again, and is not listed twice.
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Alpha"));
        let order: Vec<u32> = open.games.iter().map(|game| game.process).collect();
        assert_eq!(order, [2, 1]);
    }

    #[test]
    fn a_pick_holds_until_another_is_picked_or_it_ends() {
        let mut open = three();
        assert!(open.play(1));
        assert_eq!(played(&open), Some("Alpha"));
        // Already the one played, and one that is not open, change nothing.
        assert!(!open.play(1));
        assert!(!open.play(99));
        // Another game in front does not take over, and neither does a new one opening.
        // Their windows are still followed.
        open.front(&seen(2, "Beta"), 21, WHOLE);
        open.front(&seen(4, "Delta"), 40, WHOLE);
        open.tidy(|_| true, |_| true);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.games.len(), 4);
        assert_eq!(open.games[2].window, Some(21));
        // Another pick takes its place and holds the same way.
        assert!(open.play(2));
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
        // The pick ends with its game: the one last in front is played, and the game in
        // front is the game played again.
        open.tidy(|game| game.process != 2, |_| true);
        assert_eq!(played(&open), Some("Alpha"));
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        assert_eq!(played(&open), Some("Gamma"));
    }

    #[test]
    fn picking_the_game_played_keeps_it_through_another_in_front() {
        let mut open = three();
        assert!(!open.play(3));
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Gamma"));
    }

    #[test]
    fn when_the_game_played_ends_the_one_last_in_front_is_played() {
        let mut open = three();
        open.tidy(|game| game.process != 3, |_| true);
        assert_eq!(played(&open), Some("Beta"));
        // One that ends while another is played is only let go of.
        open.tidy(|game| game.process != 1, |_| true);
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.games.len(), 1);
        open.tidy(|_| false, |_| true);
        assert_eq!(open, Open::default());
    }

    #[test]
    fn a_small_window_over_the_game_is_not_the_game() {
        let mut open = Open::default();
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(1, "Alpha"), 11, (640, 360));
        assert_eq!(open.game().unwrap().window, Some(10));
        // A window about as big takes its place, and so does any once the game has none.
        open.front(&seen(1, "Alpha"), 12, (1920, 1080));
        assert_eq!(open.game().unwrap().window, Some(12));
        open.tidy(|_| true, |window| window != 12);
        assert_eq!(open.game().unwrap().window, None);
        open.front(&seen(1, "Alpha"), 11, (640, 360));
        assert_eq!(open.game().unwrap().window, Some(11));
    }
}
