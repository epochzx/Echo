//! Which game is being played, worked out from the window in front.
//!
//! A program is a game if Steam installed it, if it lives where another shop installs
//! games, or if its window fills the display edge to edge. Once seen in front, a game stays
//! the game being played until its process ends, so tabbing out to something else does not
//! end it.
//!
//! More than one game can be open. Each stays known until its process ends, and the one
//! being played is the one whose window was last in front. One picked in the viewer is
//! played instead, whichever is in front, until another is picked or it ends. With the
//! settings saying not to switch games, the one being played stays so until it ends, or
//! has no window left when another comes to the front.
//!
//! A game the settings exclude is no game at all: it is never the game played and never
//! among the open ones, like any other program that is not a game.

use std::cell::OnceCell;
use std::path::PathBuf;

use echo_core::control::is_ours;
use echo_core::games;

use crate::foreground::{self, Titles};

/// Set to a program's file name without `.exe` to have it count as a game. For testing the
/// recorder against an ordinary window.
const ALSO_A_GAME: &str = "ECHO_GAME";

pub struct Watch {
    titles: Titles,
    /// The program in front at the last look.
    front: Option<Seen>,
    open: Open,
    also: Option<String>,
    /// The games the settings exclude, as the settings name them.
    excluded: Vec<String>,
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
    /// The game played stays the one it is when another comes to the front, until it
    /// ends: the Automatically switch game setting, off.
    held: bool,
}

struct Seen {
    process: u32,
    file: String,
    title: String,
    /// The viewer or the recorder, which are never the game.
    ours: bool,
    /// One the settings exclude, which is never the game either, however it fills the
    /// display.
    excluded: bool,
    game: bool,
    logo: Vec<PathBuf>,
    art: Option<PathBuf>,
    wordmark: Option<PathBuf>,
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
    /// The files its logo can be taken from, the best first.
    pub logo: Vec<PathBuf>,
    /// The file holding art of it, if there is one.
    pub art: Option<PathBuf>,
    /// The file holding its wordmark, if there is one.
    pub wordmark: Option<PathBuf>,
    file: String,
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
            logo: Vec::new(),
            art: None,
            wordmark: None,
            file: title.to_owned(),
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
            excluded: Vec::new(),
        }
    }

    /// Has these games, and no others, be excluded, as the settings say. One of them that
    /// is open is let go of at once, played or not; one no longer among them is a game
    /// again when it is next looked at in front. True if that let go of a game.
    pub fn exclude(&mut self, games: &[String]) -> bool {
        if self.excluded == games {
            return false;
        }
        self.excluded = games.to_vec();
        // The program in front is looked up only when another comes to the front, and
        // what it was taken for may no longer hold.
        self.front = None;
        self.open.shut_out(games)
    }

    /// The game being played.
    pub fn game(&self) -> Option<&Game> {
        self.open.game()
    }

    /// Whether the game with this process is still open, played or not.
    pub fn is_open(&self, process: u32) -> bool {
        self.open.games.iter().any(|game| game.process == process)
    }

    /// The open games as the viewer offers them, `most` at most: see [`Open::listed`].
    pub fn listed(&self, most: usize) -> Vec<&Game> {
        self.open.listed(most)
    }

    /// Has the open game with this process be the one played, as picked in the viewer. It
    /// stays so, whichever game is in front, until another is picked or it ends. True if
    /// that changed which game is played.
    pub fn play(&mut self, process: u32) -> bool {
        self.open.play(process)
    }

    /// Whether the game played stays the one it is when another comes to the front, as
    /// the settings say. Letting go takes effect at the next look.
    pub fn hold(&mut self, held: bool) {
        self.open.held = held;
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
                    && !seen.excluded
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
        // The list of what is running is walked only for a game whose window has gone.
        let running = OnceCell::new();
        self.open.tidy(
            |game| {
                running
                    .get_or_init(foreground::running)
                    .get(&game.process)
                    .is_some_and(|file| *file == game.file)
            },
            foreground::is_window_of,
        );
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
        let excluded = games::excluded(&self.excluded, &titled.title, &file);
        Some(Seen {
            process,
            title: titled.title,
            ours,
            excluded,
            game: (titled.game || also) && !ours && !excluded,
            logo: titled.logo,
            art: titled.art,
            wordmark: titled.wordmark,
            file,
        })
    }
}

impl Open {
    fn game(&self) -> Option<&Game> {
        let playing = self.playing?;
        self.games.iter().find(|game| game.process == playing)
    }

    /// The open games as the viewer offers them: the one played first, then the others
    /// from the one last in front, `most` at most. A game with no window to record is
    /// left out, and so is a second program of the same title (a game's launcher beside
    /// the game), which nothing on a list would tell apart.
    fn listed(&self, most: usize) -> Vec<&Game> {
        let mut listed: Vec<&Game> = Vec::new();
        for game in self.game().into_iter().chain(self.games.iter().rev()) {
            let offered = game.window.is_some() || Some(game.process) == self.playing;
            if listed.len() < most
                && offered
                && listed.iter().all(|known| known.title != game.title)
            {
                listed.push(game);
            }
        }
        listed
    }

    /// Notes that the game `seen` has `window`, of this size, in front. The game in front
    /// is the game being played, unless one was picked, or the one played is held: then
    /// only another program of the same title takes over, which is a game's launcher
    /// giving way to the game. One held with no window left holds nothing: its process may
    /// never end, and every game after it would go unplayed.
    fn front(&mut self, seen: &Seen, window: isize, size: (i32, i32)) {
        let stays = self.picked.is_some()
            || (self.held
                && self
                    .game()
                    .is_some_and(|played| played.window.is_some() && played.title != seen.title));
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
                logo: seen.logo.clone(),
                art: seen.art.clone(),
                wordmark: seen.wordmark.clone(),
                file: seen.file.clone(),
            }),
        }
        if !stays {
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

    /// Lets go of the windows that have closed and the games that have ended. When the
    /// game being played has ended, the one last in front of those still open is played,
    /// and a pick ends with the game picked.
    ///
    /// A game that still has its window is running, so `running` is asked only of one
    /// whose window has gone. `is_window` is given a window and the process it was.
    fn tidy(&mut self, running: impl Fn(&Game) -> bool, is_window: impl Fn(isize, u32) -> bool) {
        for game in &mut self.games {
            if game
                .window
                .is_some_and(|window| !is_window(window, game.process))
            {
                game.window = None;
            }
        }
        self.games
            .retain(|game| game.window.is_some() || running(game));
        self.settle();
    }

    /// Lets go of the open games the settings exclude, as [`Self::tidy`] does of ones
    /// that have ended. True if there was one.
    fn shut_out(&mut self, excluded: &[String]) -> bool {
        let open = self.games.len();
        self.games
            .retain(|game| !games::excluded(excluded, &game.title, &game.file));
        self.settle();
        self.games.len() != open
    }

    /// With games let go of: a pick ends with the game picked, and when the game played
    /// has gone the one last in front of those left is played, one with a window to
    /// record before one without.
    fn settle(&mut self) {
        if self
            .picked
            .is_some_and(|picked| self.games.iter().all(|game| game.process != picked))
        {
            self.picked = None;
        }
        if self.game().is_none() {
            self.playing = self
                .games
                .iter()
                .rev()
                .find(|game| game.window.is_some())
                .or(self.games.last())
                .map(|game| game.process);
        }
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
            ours: false,
            excluded: false,
            game: true,
            logo: Vec::new(),
            art: None,
            wordmark: None,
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
        open.tidy(|_| true, |_, _| true);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.games.len(), 4);
        assert_eq!(open.games[2].window, Some(21));
        // Another pick takes its place and holds the same way.
        assert!(open.play(2));
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
        // The pick ends with its game: the one last in front is played, and the game in
        // front is the game played again.
        open.tidy(|_| false, |_, process| process != 2);
        assert_eq!(played(&open), Some("Alpha"));
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        assert_eq!(played(&open), Some("Gamma"));
    }

    #[test]
    fn a_game_held_is_played_until_it_ends() {
        let mut open = Open {
            held: true,
            ..Open::default()
        };
        // The first game is played, and stays so through others opening and coming to
        // the front, which are still kept and followed.
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(2, "Beta"), 20, WHOLE);
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        open.front(&seen(2, "Beta"), 21, WHOLE);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.games.len(), 3);
        assert_eq!(open.games[2].window, Some(21));
        // A pick in the viewer is still taken.
        assert!(open.play(3));
        assert_eq!(played(&open), Some("Gamma"));
        // It ends: the one last in front is played, and held in its turn.
        open.tidy(|_| false, |_, process| process != 3);
        assert_eq!(played(&open), Some("Beta"));
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
        // Let go of, the game in front is the game played again.
        open.held = false;
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Alpha"));
    }

    #[test]
    fn a_game_held_with_no_window_gives_way() {
        let mut open = Open {
            held: true,
            ..Open::default()
        };
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        // Its window goes and its process stays, which may be for good. With nothing else
        // open it is still the game played.
        open.tidy(|_| true, |_, _| false);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.game().unwrap().window, None);
        // It holds nothing: a game that comes to the front is played, and held in its turn.
        open.front(&seen(2, "Beta"), 20, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
    }

    #[test]
    fn a_game_with_a_window_is_played_before_one_without() {
        let mut open = Open::default();
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(2, "Beta"), 20, WHOLE);
        // The one played ends. The one last in front before it has no window and is still
        // running: the one that has a window is played.
        open.tidy(|game| game.process == 1, |_, process| process == 3);
        assert_eq!(played(&open), Some("Gamma"));
        // With only the one without a window left, that one is.
        open.tidy(|game| game.process == 1, |_, _| false);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.games.len(), 1);
    }

    #[test]
    fn a_launcher_held_gives_way_to_its_game() {
        let mut open = Open {
            held: true,
            ..Open::default()
        };
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(2, "Alpha"), 20, WHOLE);
        assert_eq!(open.game().map(|game| game.process), Some(2));
        open.front(&seen(3, "Beta"), 30, WHOLE);
        assert_eq!(open.game().map(|game| game.process), Some(2));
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
        open.tidy(|_| false, |_, process| process != 3);
        assert_eq!(played(&open), Some("Beta"));
        // One that ends while another is played is only let go of.
        open.tidy(|_| false, |_, process| process != 1);
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.games.len(), 1);
        open.tidy(|_| false, |_, _| false);
        assert_eq!(open, Open::default());
    }

    #[test]
    fn a_game_excluded_while_open_is_let_go_of() {
        let named = |games: &[&str]| -> Vec<String> {
            games.iter().map(|game| (*game).to_owned()).collect()
        };
        // The one played: the one last in front of those left is played in its place.
        let mut open = three();
        assert!(open.shut_out(&named(&["gamma"])));
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.games.len(), 2);
        // One that is not played is only let go of, and one that is not open changes
        // nothing.
        assert!(open.shut_out(&named(&["Alpha", "Delta"])));
        assert_eq!(played(&open), Some("Beta"));
        assert!(!open.shut_out(&named(&["Alpha", "Delta"])));
        // A pick ends with the game picked, and the last game leaves none played.
        open.play(2);
        assert_eq!(open.picked, Some(2));
        assert!(open.shut_out(&named(&["Beta"])));
        assert_eq!(open, Open::default());
    }

    #[test]
    fn a_game_with_its_window_is_running_whatever_else_says() {
        // Only a game whose window has gone is asked after, and one still running with no
        // window is kept.
        let mut open = three();
        open.tidy(|_| false, |_, _| true);
        assert_eq!(open.games.len(), 3);
        open.tidy(|game| game.process == 3, |_, process| process == 1);
        let left: Vec<(u32, Option<isize>)> = open
            .games
            .iter()
            .map(|game| (game.process, game.window))
            .collect();
        assert_eq!(left, [(1, Some(10)), (3, None)]);
        assert_eq!(played(&open), Some("Gamma"));
    }

    #[test]
    fn the_games_offered_have_a_window_and_a_title_of_their_own() {
        let titles = |open: &Open, most| -> Vec<(u32, String)> {
            open.listed(most)
                .into_iter()
                .map(|game| (game.process, game.title.clone()))
                .collect()
        };
        let named = |listed: &[(u32, &str)]| -> Vec<(u32, String)> {
            listed
                .iter()
                .map(|(process, title)| (*process, (*title).to_owned()))
                .collect()
        };
        // The one played first, then from the one last in front.
        let mut open = three();
        open.play(2);
        assert_eq!(
            titles(&open, 8),
            named(&[(2, "Beta"), (3, "Gamma"), (1, "Alpha")])
        );
        assert_eq!(titles(&open, 2), named(&[(2, "Beta"), (3, "Gamma")]));
        // A launcher beside its game is the same title: the one played is the one listed,
        // and with neither played the one last in front.
        open.front(&seen(4, "Beta"), 40, WHOLE);
        assert_eq!(
            titles(&open, 8),
            named(&[(2, "Beta"), (3, "Gamma"), (1, "Alpha")])
        );
        open.play(1);
        assert_eq!(
            titles(&open, 8),
            named(&[(1, "Alpha"), (4, "Beta"), (3, "Gamma")])
        );
        // One with no window is not offered, unless it is the one played.
        open.tidy(|_| true, |_, process| process == 4);
        assert_eq!(titles(&open, 8), named(&[(1, "Alpha"), (4, "Beta")]));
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
        open.tidy(|_| true, |window, _| window != 12);
        assert_eq!(open.game().unwrap().window, None);
        open.front(&seen(1, "Alpha"), 11, (640, 360));
        assert_eq!(open.game().unwrap().window, Some(11));
    }
}
