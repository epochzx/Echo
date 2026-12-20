use std::cell::OnceCell;
use std::path::PathBuf;

use echo_core::control::is_ours;
use echo_core::games;
use windows::Win32::Foundation::HWND;

use crate::foreground::{self, Titles};

// env var naming exe stem to treat as game for testing
const ALSO_A_GAME: &str = "ECHO_GAME";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    // active capture target changed
    Capture,
    // capture continues, status note changed
    Status,
    None,
}

#[derive(Clone)]
pub struct Snapshot(Open);

pub struct Watch {
    titles: Titles,
    front: Option<Seen>,
    open: Open,
    also: Option<String>,
    excluded: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    Game(u32),
    Desktop,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Open {
    // live games ordered by most recently focused last
    games: Vec<Game>,
    playing: Option<u32>,
    // user-pinned target, overrides focus until closed or changed
    picked: Option<Pick>,
    // minimized game waiting to restore before switching
    waiting: Option<u32>,
    // disables auto-switching on focus change
    held: bool,
    // allows picking desktop over open games in hybrid mode
    allow_desktop: bool,
}

struct Seen {
    process: u32,
    file: String,
    title: String,
    ours: bool,
    excluded: bool,
    game: bool,
    logo: Vec<PathBuf>,
    art: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Game {
    pub process: u32,
    pub title: String,
    // hwnd as isize, none if closed while process still runs
    pub window: Option<isize>,
    pub minimized: bool,
    pub size: (i32, i32),
    // candidate logo paths, best first
    pub logo: Vec<PathBuf>,
    pub art: Option<PathBuf>,
    file: String,
}

#[cfg(test)]
impl Game {
    pub fn for_test(process: u32, title: &str, window: Option<isize>) -> Self {
        Self {
            process,
            title: title.to_owned(),
            window,
            minimized: false,
            size: (2560, 1440),
            logo: Vec::new(),
            art: None,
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

    // returns true if any open game was dropped
    pub fn exclude(&mut self, games: &[String]) -> bool {
        if self.excluded == games {
            return false;
        }
        self.excluded = games.to_vec();
        // clear foreground cache so current window re-evaluates exclusion
        self.front = None;
        self.open.shut_out(games)
    }

    pub fn game(&self) -> Option<&Game> {
        self.open.game()
    }

    pub fn is_open(&self, process: u32) -> bool {
        self.open.games.iter().any(|game| game.process == process)
    }

    pub fn listed(&self, most: usize) -> Vec<&Game> {
        self.open.listed(most)
    }

    pub fn waiting(&self) -> Option<&Game> {
        self.open.waiting()
    }

    pub fn clear_waiting(&mut self) {
        self.open.waiting = None;
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot(self.open.clone())
    }

    pub fn restore(&mut self, snapshot: Snapshot) {
        self.open = snapshot.0;
    }

    // pin open game pid as active, or wait if minimized
    pub fn play(&mut self, process: u32) -> Switch {
        self.open.play(process)
    }

    // pin desktop over open games in hybrid mode
    pub fn play_desktop(&mut self) -> Switch {
        self.open.play_desktop()
    }

    // refreshes window validity, minimized state, and restored sizes
    pub fn refresh_windows(&mut self) {
        let running = OnceCell::new();
        self.open.tidy(
            |game| {
                running
                    .get_or_init(foreground::running)
                    .get(&game.process)
                    .is_some_and(|file| *file == game.file)
            },
            foreground::is_window_of,
            foreground::is_minimized,
            |window| foreground::window_size(HWND(window as _)),
        );
    }

    // turning off clears active desktop pick
    pub fn allow_desktop(&mut self, allow: bool) {
        self.open.allow_desktop(allow);
    }

    pub fn hold(&mut self, held: bool) {
        self.open.held = held;
    }

    // polls foreground window, returns true if open games or active game changed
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
                    // re-check fullscreen detection since window may resize after initial focus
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
        self.refresh_windows();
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
            file,
        })
    }
}

impl Open {
    fn game(&self) -> Option<&Game> {
        let playing = self.playing?;
        self.games.iter().find(|game| game.process == playing)
    }

    fn waiting(&self) -> Option<&Game> {
        let waiting = self.waiting?;
        self.games.iter().find(|game| game.process == waiting)
    }

    // active game first then recency order, deduplicated by title and skipping windowless games
    fn listed(&self, most: usize) -> Vec<&Game> {
        let mut listed: Vec<&Game> = Vec::new();
        for game in self.game().into_iter().chain(self.games.iter().rev()) {
            let offered = game.window.is_some()
                || (!self.allow_desktop && Some(game.process) == self.playing);
            if listed.len() < most
                && offered
                && listed.iter().all(|known| known.title != game.title)
            {
                listed.push(game);
            }
        }
        listed
    }

    // update focus order and active game unless pinned or held by windowed game of another title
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
                // move to end as most recently focused
                if place + 1 != self.games.len() {
                    let game = self.games.remove(place);
                    self.games.push(game);
                }
                let game = self.games.last_mut().expect("just put there");
                let area = |(width, height): (i32, i32)| i64::from(width) * i64::from(height);
                // ignore small transient dialogs over main game window
                if game.window == Some(window)
                    || game.window.is_none()
                    || area(size) * 2 >= area(game.size)
                {
                    game.window = Some(window);
                    game.minimized = false;
                    game.size = size;
                }
            }
            None => self.games.push(Game {
                process: seen.process,
                title: seen.title.clone(),
                window: Some(window),
                minimized: false,
                size,
                logo: seen.logo.clone(),
                art: seen.art.clone(),
                file: seen.file.clone(),
            }),
        }
        if !stays {
            self.playing = Some(seen.process);
        }
    }

    fn allow_desktop(&mut self, allow: bool) {
        self.allow_desktop = allow;
        if !allow && self.picked == Some(Pick::Desktop) {
            self.picked = None;
            self.settle();
        }
    }

    fn play(&mut self, process: u32) -> Switch {
        let Some(game) = self
            .games
            .iter()
            .find(|game| game.process == process && (!self.allow_desktop || game.window.is_some()))
        else {
            return Switch::None;
        };
        if self.playing == Some(process) {
            // pin even if already active to block focus switching
            self.picked = Some(Pick::Game(process));
            return if self.waiting.take().is_some() {
                Switch::Status
            } else {
                Switch::None
            };
        }
        if game.minimized {
            self.waiting = Some(process);
            return Switch::Status;
        }
        self.waiting = None;
        self.picked = Some(Pick::Game(process));
        self.playing = Some(process);
        Switch::Capture
    }

    fn play_desktop(&mut self) -> Switch {
        if !self.allow_desktop || !self.games.iter().any(|game| game.window.is_some()) {
            return Switch::None;
        }
        let had_waiting = self.waiting.take().is_some();
        self.picked = Some(Pick::Desktop);
        let changed = self.playing.is_some();
        self.playing = None;
        if changed {
            Switch::Capture
        } else if had_waiting {
            Switch::Status
        } else {
            Switch::None
        }
    }

    // clear dead windows and exited games, tracking minimized state and restored size
    fn tidy(
        &mut self,
        running: impl Fn(&Game) -> bool,
        is_window: impl Fn(isize, u32) -> bool,
        is_minimized: impl Fn(isize) -> bool,
        size_of: impl Fn(isize) -> (i32, i32),
    ) {
        for game in &mut self.games {
            if let Some(window) = game.window {
                if !is_window(window, game.process) {
                    game.window = None;
                    game.minimized = false;
                } else {
                    let minimized = is_minimized(window);
                    if game.minimized && !minimized {
                        game.size = size_of(window);
                    }
                    game.minimized = minimized;
                }
            }
        }
        self.games
            .retain(|game| game.window.is_some() || running(game));
        self.settle();
    }

    fn shut_out(&mut self, excluded: &[String]) -> bool {
        let open = self.games.len();
        self.games
            .retain(|game| !games::excluded(excluded, &game.title, &game.file));
        self.settle();
        self.games.len() != open
    }

    // clear expired picks, promote restored waiting game, fall back to most recent windowed game
    fn settle(&mut self) {
        match self.picked {
            Some(Pick::Game(picked)) if self.games.iter().all(|game| game.process != picked) => {
                self.picked = None;
            }
            Some(Pick::Desktop) if self.games.iter().all(|game| game.window.is_none()) => {
                self.picked = None;
            }
            _ => {}
        }
        if let Some(waiting) = self.waiting {
            match self
                .games
                .iter()
                .find(|game| game.process == waiting && game.window.is_some())
            {
                Some(game) if !game.minimized => {
                    self.waiting = None;
                    self.picked = Some(Pick::Game(waiting));
                    self.playing = Some(waiting);
                }
                Some(_) => {}
                None => self.waiting = None,
            }
        }
        if self.picked != Some(Pick::Desktop) && self.game().is_none() {
            self.playing = self
                .games
                .iter()
                .rev()
                .find(|game| game.window.is_some() && !game.minimized)
                .or_else(|| self.games.iter().rev().find(|game| game.window.is_some()))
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
        }
    }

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

    fn tidy(
        open: &mut Open,
        running: impl Fn(&Game) -> bool,
        is_window: impl Fn(isize, u32) -> bool,
    ) {
        open.tidy(running, is_window, |_| false, |_| WHOLE);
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
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Alpha"));
        let order: Vec<u32> = open.games.iter().map(|game| game.process).collect();
        assert_eq!(order, [2, 1]);
    }

    #[test]
    fn a_pick_holds_until_another_is_picked_or_it_ends() {
        let mut open = three();
        assert_eq!(open.play(1), Switch::Capture);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.play(1), Switch::None);
        assert_eq!(open.play(99), Switch::None);
        open.front(&seen(2, "Beta"), 21, WHOLE);
        open.front(&seen(4, "Delta"), 40, WHOLE);
        tidy(&mut open, |_| true, |_, _| true);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.games.len(), 4);
        assert_eq!(open.games[2].window, Some(21));
        assert_eq!(open.play(2), Switch::Capture);
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
        tidy(&mut open, |_| false, |_, process| process != 2);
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
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(2, "Beta"), 20, WHOLE);
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        open.front(&seen(2, "Beta"), 21, WHOLE);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.games.len(), 3);
        assert_eq!(open.games[2].window, Some(21));
        assert_eq!(open.play(3), Switch::Capture);
        assert_eq!(played(&open), Some("Gamma"));
        tidy(&mut open, |_| false, |_, process| process != 3);
        assert_eq!(played(&open), Some("Beta"));
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Beta"));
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
        tidy(&mut open, |_| true, |_, _| false);
        assert_eq!(played(&open), Some("Alpha"));
        assert_eq!(open.game().unwrap().window, None);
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
        tidy(
            &mut open,
            |game| game.process == 1,
            |_, process| process == 3,
        );
        assert_eq!(played(&open), Some("Gamma"));
        tidy(&mut open, |game| game.process == 1, |_, _| false);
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
        assert_eq!(open.play(3), Switch::None);
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(played(&open), Some("Gamma"));
    }

    #[test]
    fn when_the_game_played_ends_the_one_last_in_front_is_played() {
        let mut open = three();
        tidy(&mut open, |_| false, |_, process| process != 3);
        assert_eq!(played(&open), Some("Beta"));
        tidy(&mut open, |_| false, |_, process| process != 1);
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.games.len(), 1);
        tidy(&mut open, |_| false, |_, _| false);
        assert_eq!(open, Open::default());
    }

    #[test]
    fn a_game_excluded_while_open_is_let_go_of() {
        let named = |games: &[&str]| -> Vec<String> {
            games.iter().map(|game| (*game).to_owned()).collect()
        };
        let mut open = three();
        assert!(open.shut_out(&named(&["gamma"])));
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.games.len(), 2);
        assert!(open.shut_out(&named(&["Alpha", "Delta"])));
        assert_eq!(played(&open), Some("Beta"));
        assert!(!open.shut_out(&named(&["Alpha", "Delta"])));
        open.play(2);
        assert_eq!(open.picked, Some(Pick::Game(2)));
        assert!(open.shut_out(&named(&["Beta"])));
        assert_eq!(open, Open::default());
    }

    #[test]
    fn a_game_with_its_window_is_running_whatever_else_says() {
        let mut open = three();
        tidy(&mut open, |_| false, |_, _| true);
        assert_eq!(open.games.len(), 3);
        tidy(
            &mut open,
            |game| game.process == 3,
            |_, process| process == 1,
        );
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
        let mut open = three();
        open.play(2);
        assert_eq!(
            titles(&open, 8),
            named(&[(2, "Beta"), (3, "Gamma"), (1, "Alpha")])
        );
        assert_eq!(titles(&open, 2), named(&[(2, "Beta"), (3, "Gamma")]));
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
        tidy(&mut open, |_| true, |_, process| process == 4);
        assert_eq!(titles(&open, 8), named(&[(1, "Alpha"), (4, "Beta")]));
    }

    #[test]
    fn a_small_window_over_the_game_is_not_the_game() {
        let mut open = Open::default();
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(1, "Alpha"), 11, (640, 360));
        assert_eq!(open.game().unwrap().window, Some(10));
        open.front(&seen(1, "Alpha"), 12, (1920, 1080));
        assert_eq!(open.game().unwrap().window, Some(12));
        tidy(&mut open, |_| true, |window, _| window != 12);
        assert_eq!(open.game().unwrap().window, None);
        open.front(&seen(1, "Alpha"), 11, (640, 360));
        assert_eq!(open.game().unwrap().window, Some(11));
    }

    #[test]
    fn desktop_can_be_picked_in_hybrid_mode_and_holds_until_switched_or_games_close() {
        let mut open = Open::default();
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(open.play_desktop(), Switch::None);
        assert_eq!(played(&open), Some("Alpha"));

        open.allow_desktop(true);
        assert_eq!(open.play_desktop(), Switch::Capture);
        assert_eq!(played(&open), None);
        assert_eq!(open.listed(8).len(), 1);
        assert_eq!(open.play_desktop(), Switch::None);
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        open.front(&seen(2, "Beta"), 20, WHOLE);
        tidy(&mut open, |_| true, |_, _| true);
        assert_eq!(played(&open), None);
        assert_eq!(open.listed(8).len(), 2);
        assert_eq!(open.play(2), Switch::Capture);
        assert_eq!(played(&open), Some("Beta"));
        assert_eq!(open.play_desktop(), Switch::Capture);
        tidy(&mut open, |_| false, |_, process| process == 1);
        assert_eq!(played(&open), None);
        assert_eq!(open.picked, Some(Pick::Desktop));
        tidy(&mut open, |_| false, |_, _| false);
        assert_eq!(open.picked, None);
        assert_eq!(open.play_desktop(), Switch::None);
        open.front(&seen(3, "Gamma"), 30, WHOLE);
        assert_eq!(played(&open), Some("Gamma"));
    }

    #[test]
    fn leaving_hybrid_or_losing_all_game_windows_ends_a_desktop_pick() {
        let mut open = Open::default();
        open.allow_desktop(true);
        open.front(&seen(1, "Alpha"), 10, WHOLE);
        assert_eq!(open.play_desktop(), Switch::Capture);
        assert_eq!(played(&open), None);

        open.allow_desktop(false);
        assert_eq!(open.picked, None);
        assert_eq!(played(&open), Some("Alpha"));

        open.allow_desktop(true);
        assert_eq!(open.play_desktop(), Switch::Capture);
        tidy(&mut open, |_| true, |_, _| false);
        assert_eq!(open.picked, None);
        assert!(open.listed(8).is_empty());
        assert_eq!(open.play(1), Switch::None);
        assert_eq!(open.play_desktop(), Switch::None);
    }

    #[test]
    fn picking_a_minimized_game_waits_and_switches_when_restored() {
        let mut open = Open {
            held: true,
            allow_desktop: true,
            ..Open::default()
        };
        open.front(&seen(1, "Mini Metro"), 10, (802, 632));
        // minimizing the active game keeps it active
        open.tidy(|_| true, |_, _| true, |window| window == 10, |_| (802, 632));
        assert_eq!(played(&open), Some("Mini Metro"));
        assert_eq!(open.waiting(), None);

        // switch to desktop, then pick minimized mini metro
        assert_eq!(open.play_desktop(), Switch::Capture);
        assert_eq!(played(&open), None);
        assert_eq!(open.play(1), Switch::Status);
        assert_eq!(played(&open), None);
        assert_eq!(open.waiting().map(|g| g.title.as_str()), Some("Mini Metro"));

        // picking desktop cancels waiting
        assert_eq!(open.play_desktop(), Switch::Status);
        assert_eq!(open.waiting(), None);

        // pick minimized game again, then restore it
        assert_eq!(open.play(1), Switch::Status);
        open.tidy(|_| true, |_, _| true, |_| false, |_| (1280, 720));
        assert_eq!(open.waiting(), None);
        assert_eq!(played(&open), Some("Mini Metro"));
        assert_eq!(open.picked, Some(Pick::Game(1)));
        assert_eq!(open.game().unwrap().size, (1280, 720));

        // closing a waiting game clears waiting
        assert_eq!(open.play_desktop(), Switch::Capture);
        open.tidy(
            |_| true,
            |_, _| true,
            |window| window == 10,
            |_| (1280, 720),
        );
        assert_eq!(open.play(1), Switch::Status);
        open.tidy(|_| false, |_, _| false, |_| false, |_| WHOLE);
        assert_eq!(open.waiting(), None);
    }
}
