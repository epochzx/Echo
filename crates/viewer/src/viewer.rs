//! The window's root: the top bar, and under it the gallery, a clip being played, or the
//! settings.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use echo_core::control::Status;
use echo_core::library::{ClipFile, Library};
use echo_core::mp4::Muted;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    Bounds, Context, Entity, EntityId, MouseDownEvent, ObjectFit, Pixels, RenderImage,
    SharedString, Subscription, Task, Window, WindowControlArea, canvas, deferred, div, img,
    linear_color_stop, linear_gradient, prelude::*, px,
};

use crate::compress::Quality;
use crate::compressing::{self, Compressing};
use crate::gallery::{Compress, Doing, Gallery, Open, Recording, Restore, SaveAudio, SavingClip};
use crate::player::Player;
use crate::release_notes::{self, NotesBox};
use crate::saving_audio::{self, SavingAudio};
use crate::settings::{ReadNotes, Saved, Settings, UpdateAsked, Updates, hotkey_cap};
use crate::widgets::{icon, icon_by_words, list_box, list_line, tip_box, toast};
use crate::{
    art, compress, crop, format, link, logo, original, player, theme, trim, update, whats_new, work,
};

/// How often the recorder is asked how it is doing.
const LOOK: Duration = Duration::from_secs(1);
/// Every this many looks the gallery is asked to look too: its folders are heard as they
/// change, and read now only where they cannot be (`Gallery::look`).
const LOOKS_PER_REFRESH: u32 = 3;
/// A recorder started from here that has not appeared after this long did not start.
const START_PATIENCE: Duration = Duration::from_secs(4);
/// How long after another game is picked the recorder is asked what it is clipping, so
/// the top bar does not wait for the next look to say.
const SWITCH_WAIT: Duration = Duration::from_millis(300);
/// How long Check for Updates says Up to date before it is Check again.
const UP_TO_DATE_FOR: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Clips,
    Settings,
}

pub struct Viewer {
    page: Page,
    gallery: Entity<Gallery>,
    settings: Entity<Settings>,
    /// The clip being played, which takes the gallery's place while it is.
    player: Option<Entity<Player>>,
    /// The clip being compressed, or asked about: its box, and the work once begun.
    compressing: Option<Entity<Compressing>>,
    /// That box is showing, over the clips or the player. Closed, work under way goes on.
    boxed: bool,
    /// The player that clip was open in when compressing it was asked for.
    compressing_from: Option<EntityId>,
    /// What that box was last left on, which the next one opens on: the quality, and
    /// whether the clip is replaced.
    chosen: (Quality, bool),
    /// The clips being cropped, cut down or restored. It goes on with the player that asked
    /// for it left, and nothing else is done to the clip meanwhile.
    busy: Vec<(PathBuf, Doing)>,
    /// What the running recorder says about itself; `None` when none is running.
    recorder: Option<Option<Status>>,
    /// When a recorder was started from here and has not been seen running yet.
    starting: Option<Instant>,
    /// The running recorder was started by this viewer, or was tried to be: Task Manager
    /// shows it in the window's row. One started otherwise is started again from here
    /// once it has nothing to lose ([`Viewer::adopt_recorder`]).
    recorder_ours: bool,
    /// A recorder to take the running one's place is being started.
    restarting: bool,
    /// The list of open games is dropped down from the top bar.
    switching: bool,
    /// Where the button that drops it down is, so a press on it is not taken for a press
    /// outside the list.
    switch_button: Rc<Cell<Bounds<Pixels>>>,
    /// The files the logo before the game's name was last looked for in, and the logo
    /// once one of them has given it.
    logo_from: Vec<String>,
    logo: Option<Arc<RenderImage>>,
    /// The game the art behind the name was last looked for, with Steam's picture of it,
    /// and the art once it has been found and made.
    art_of: Option<(String, String)>,
    art: Option<Arc<RenderImage>>,
    problem: Option<SharedString>,
    _logo: Task<()>,
    _art: Task<()>,
    _looking: Task<()>,
    /// Looks the moment the recorder says its note changed.
    _told: Task<()>,
    _switched: Task<()>,
    _saved: Subscription,
    /// Check for Updates pressed in the settings.
    _update_asked: Subscription,
    _opened: Subscription,
    _compress: Subscription,
    _save_audio: Subscription,
    _restore: Subscription,
    _player: Option<Subscription>,
    _compressing: Option<Subscription>,
    /// The box that saves some of a clip's sounds, while it is open. Apart from the one
    /// that compresses, whose work goes on with its box closed.
    saving_audio: Option<Entity<SavingAudio>>,
    _saving_audio: Option<Subscription>,
    /// The version of Echo downloaded and waiting to be applied, once there is one.
    update: Option<SharedString>,
    /// The update is being applied: the recorder is stopping, then the window goes.
    updating: bool,
    /// The pointer is over the update button, so its tip shows.
    update_tip: bool,
    /// Releases are being looked at and what is found downloaded: on its own as the window
    /// opens, with Automatic Updates on, or because Check for Updates was pressed.
    checking: bool,
    /// Check for Updates found nothing newer.
    up_to_date: bool,
    _fetching: Task<()>,
    /// The box of release notes, while it is open: every release's, asked for in the
    /// settings, or What's new.
    notes: Option<Entity<NotesBox>>,
    _notes: Option<Subscription>,
    _read_notes: Subscription,
    /// The notes of the release Echo was updated to and of those it passed over, waiting
    /// to be shown: they come a moment after the window opens, and not over a clip or
    /// another box.
    news: Option<whats_new::News>,
    _news: Task<()>,
}

impl Viewer {
    pub fn new(page: Page, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = cx.new(|cx| Settings::new(window, cx));
        let library = Library::new(&settings.read(cx).saved().library_dir);
        // `ECHO_SHOW=player` opens on the newest clip, for a look without a click.
        let played = ["player", "playing", "trimmed"]
            .into_iter()
            .any(crate::shown)
            .then(|| library.clips().into_iter().next())
            .flatten();
        let gallery = cx.new(|cx| Gallery::new(library, cx));

        let opened = cx.subscribe_in(
            &gallery,
            window,
            |this: &mut Self, _, open: &Open, window, cx| this.play(open.0.clone(), window, cx),
        );
        let compress = cx.subscribe_in(
            &gallery,
            window,
            |this: &mut Self, _, asked: &Compress, window, cx| {
                this.compress(asked.0.clone(), None, window, cx);
            },
        );
        let save_audio = cx.subscribe_in(
            &gallery,
            window,
            |this: &mut Self, _, asked: &SaveAudio, window, cx| {
                this.save_audio(asked.0.clone(), None, None, window, cx);
            },
        );
        let restore = cx.subscribe_in(
            &gallery,
            window,
            |this: &mut Self, _, asked: &Restore, window, cx| {
                this.restore(asked.0.clone(), None, window, cx);
            },
        );
        let saved = cx.subscribe(&settings, |this: &mut Self, _, saved: &Saved, cx| {
            let library = Library::new(&saved.0.library_dir);
            this.gallery
                .update(cx, |gallery, cx| gallery.set_library(library, cx));
            cx.notify();
        });
        let update_asked = cx.subscribe(
            &settings,
            |this: &mut Self, _, asked: &UpdateAsked, cx| match asked {
                UpdateAsked::Check => this.check_update(cx),
                UpdateAsked::Apply => this.apply_update(cx),
            },
        );
        let read_notes = cx.subscribe_in(
            &settings,
            window,
            |this: &mut Self, _, _: &ReadNotes, window, cx| {
                let notes = cx.new(|cx| NotesBox::every(window, cx));
                this.show_notes(notes, cx);
            },
        );
        let automatic = settings.read(cx).saved().system.auto_update;
        let looked_at = std::env::var_os("ECHO_SHOW").is_some();
        let looking = cx.spawn(async move |this, cx| {
            let mut looks = 0u32;
            loop {
                cx.background_executor().timer(LOOK).await;
                looks = looks.wrapping_add(1);
                let refresh = looks.is_multiple_of(LOOKS_PER_REFRESH);
                if this.update(cx, |this, cx| this.look(refresh, cx)).is_err() {
                    break;
                }
            }
        });
        let told = match link::told_to_look() {
            Some(mut told) => cx.spawn(async move |this, cx| {
                while told.next().await.is_some() {
                    if this.update(cx, |this, cx| this.look(false, cx)).is_err() {
                        break;
                    }
                }
            }),
            None => Task::ready(()),
        };
        let mut viewer = Self {
            page,
            gallery,
            settings,
            player: None,
            compressing: None,
            boxed: false,
            compressing_from: None,
            // The best quality, in the clip's place: what compressing is for.
            chosen: (Quality::default(), true),
            busy: Vec::new(),
            recorder: link::seen(),
            starting: None,
            recorder_ours: false,
            restarting: false,
            switching: false,
            switch_button: Rc::default(),
            logo_from: Vec::new(),
            logo: None,
            art_of: None,
            art: None,
            problem: None,
            _logo: Task::ready(()),
            _art: Task::ready(()),
            _looking: looking,
            _told: told,
            _switched: Task::ready(()),
            _saved: saved,
            _opened: opened,
            _compress: compress,
            _save_audio: save_audio,
            _restore: restore,
            _player: None,
            _compressing: None,
            saving_audio: None,
            _saving_audio: None,
            // `ECHO_SHOW=update`: a made-up update waiting, for a look at the top bar's icon.
            update: crate::shown("update").then(|| "9.9.9".into()),
            updating: false,
            update_tip: false,
            checking: automatic && !looked_at,
            up_to_date: false,
            // Once a window opens, off its thread: with Automatic Updates on, it goes
            // online and downloads what it finds; off, it only reads whether one downloaded
            // before is waiting. A window opened to be looked at does neither.
            _fetching: if looked_at {
                Task::ready(())
            } else {
                cx.spawn(async move |this, cx| {
                    let waiting = cx
                        .background_spawn(async move {
                            if automatic {
                                update::fetch()
                            } else {
                                update::waiting()
                            }
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.checking = false;
                        this.update = waiting.map(SharedString::from);
                        this.tell_updates(cx);
                        cx.notify();
                    });
                })
            },
            _update_asked: update_asked,
            notes: None,
            _notes: None,
            _read_notes: read_notes,
            // `ECHO_SHOW=whatsnew`: made-up notes in the box, for a look.
            // Two releases, as after an update that passed one over.
            news: crate::shown("whatsnew").then(|| whats_new::News {
                since: (9, 11, 0, true),
                releases: release_notes::made_up().into_iter().take(2).collect(),
            }),
            _news: if looked_at {
                Task::ready(())
            } else {
                cx.spawn(async move |this, cx| {
                    let news = cx.background_spawn(async { whats_new::fetch_due() }).await;
                    let _ = this.update(cx, |this, cx| {
                        this.news = news;
                        cx.notify();
                    });
                })
            },
        };
        // `ECHO_SHOW=notes`: the box of every release's notes, with made-up ones.
        if crate::shown("notes") {
            let notes = cx.new(|cx| NotesBox::every(window, cx));
            viewer.show_notes(notes, cx);
        }
        viewer.tell_updates(cx);
        viewer.find_logo(cx);
        viewer.find_art(cx);
        viewer.show_recording(cx);
        if let Some(clip) = played {
            viewer.play(clip, window, cx);
        }
        // The recorder is started with the window if it is not already running: it is what
        // watches for games, so there is nothing to press to start it. A window opened to be
        // looked at never starts one: it would run on the look's scratch settings.
        if viewer.recorder.is_none() {
            if !looked_at {
                viewer.start_recorder(cx);
            }
        } else {
            viewer.adopt_recorder(cx);
        }
        viewer
    }

    /// Starts the recorder, as this viewer's own child.
    fn start_recorder(&mut self, cx: &mut Context<Self>) {
        self.starting = Some(Instant::now());
        self.recorder_ours = true;
        // Off the window's thread: Windows holds the first start of a newly built program
        // while it judges it, and the window would open that much later.
        cx.spawn(async move |this, cx| {
            // After a recorder on its way out, if the window opened straight after Exit.
            let started = cx.background_spawn(async { link::start_once_gone() }).await;
            let _ = this.update(cx, |this, cx| {
                match started {
                    // It is given its time to appear from when Windows let it start.
                    Ok(()) if this.starting.is_some() => this.starting = Some(Instant::now()),
                    Ok(()) => {}
                    Err(e) => {
                        this.starting = None;
                        this.problem =
                            Some(format!("The recorder could not be started: {e}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Where Echo's updates stand, for Check for Updates in the settings.
    fn updates(&self) -> Updates {
        Updates::of(
            self.updating,
            self.checking,
            self.update.as_ref(),
            self.up_to_date,
        )
    }

    fn tell_updates(&self, cx: &mut Context<Self>) {
        let updates = self.updates();
        self.settings
            .update(cx, |settings, cx| settings.show_updates(updates, cx));
    }

    /// Check for Updates: looks for a newer release and downloads it, whatever Automatic
    /// Updates says. Not while it is already looking, as the window opens.
    fn check_update(&mut self, cx: &mut Context<Self>) {
        if self.checking || self.updating {
            return;
        }
        self.checking = true;
        self.up_to_date = false;
        self.problem = None;
        self.tell_updates(cx);
        cx.notify();
        // A press again replaces this task, which drops the wait to undo Up to date.
        self._fetching = cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async { update::check() }).await;
            let up_to_date = this.update(cx, |this, cx| {
                this.checking = false;
                match found {
                    Ok(waiting) => {
                        this.up_to_date = waiting.is_none();
                        this.update = waiting.map(SharedString::from);
                    }
                    Err(e) => {
                        this.problem =
                            Some(format!("Echo could not check for updates: {e}.").into());
                    }
                }
                this.tell_updates(cx);
                cx.notify();
                this.up_to_date
            });
            // Up to date says so for a moment, then the button is Check again.
            if up_to_date.unwrap_or(false) {
                cx.background_executor().timer(UP_TO_DATE_FOR).await;
                let _ = this.update(cx, |this, cx| {
                    this.up_to_date = false;
                    this.tell_updates(cx);
                    cx.notify();
                });
            }
        });
    }

    /// Applies the update that is waiting, which ends the window: the updater opens the
    /// new one. With a game open too, since the user asked, but never with a session being
    /// recorded (`update::may_apply_asked`).
    fn apply_update(&mut self, cx: &mut Context<Self>) {
        // Not while a recorder is being started, or started again: it would start into the
        // folder the update replaces.
        if self.updating || self.restarting || self.starting.is_some() {
            return;
        }
        // The window ends outright for the updater, and would cut a clip's save off.
        if !self.busy.is_empty() || work::under_way() {
            self.problem =
                Some("Can't update while a clip is being saved. Try again once it's done".into());
            cx.notify();
            return;
        }
        if !update::may_apply_asked(self.recorder.as_ref().map(Option::as_ref)) {
            self.problem =
                Some("Can't update when recording. End your recording and try again".into());
            cx.notify();
            return;
        }
        // Stopped for the update, and so started again should that come to nothing.
        let recorded = self.recorder.is_some();
        self.updating = true;
        self.problem = None;
        self.tell_updates(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // Off the window's thread: it waits for the recorder to stop.
            let applied = cx
                .background_spawn(async { update::apply(&[], true) })
                .await;
            if applied.is_ok() {
                // The new viewer the updater opens comes up where this one was.
                cx.update(|cx| {
                    crate::place::keep_all(cx);
                    update::end()
                });
                return;
            }
            let _ = this.update(cx, |this, cx| match applied {
                Ok(()) => {}
                Err(e) => {
                    this.updating = false;
                    this.problem = Some(format!("Echo could not update: {e}.").into());
                    if recorded && link::seen().is_none() {
                        this.start_recorder(cx);
                    }
                    this.tell_updates(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Starts the running recorder again as this viewer's own child, so Task Manager shows
    /// the two in one row, when `link::may_adopt` says so. Opened during a game, it waits
    /// for the game to close. Tried once per window, and never during an update.
    fn adopt_recorder(&mut self, cx: &mut Context<Self>) {
        let looked_at = std::env::var_os("ECHO_SHOW").is_some();
        if self.restarting
            || self.updating
            || !link::may_adopt(
                self.recorder.as_ref().map(Option::as_ref),
                self.recorder_ours,
                looked_at,
            )
        {
            return;
        }
        self.restarting = true;
        self.recorder_ours = true;
        // The old recorder runs until the new one takes over from it, so the top bar goes
        // on saying what it does.
        cx.spawn(async move |this, cx| {
            // Off the window's thread: Windows holds the first start of a newly built
            // program while it judges it.
            let restarted = cx.background_spawn(async { link::restart() }).await;
            let _ = this.update(cx, |this, cx| {
                this.restarting = false;
                if let Err(e) = restarted {
                    // The old one was never asked to stop: the new one asks.
                    this.problem = Some(format!("The recorder could not be started: {e}").into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn look(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let seen = link::seen();
        if seen.is_some() {
            self.starting = None;
        } else if link::stopping() {
            // The recorder being started waits for the one on its way out, and is given
            // its time to appear from when that one has gone.
            if let Some(since) = &mut self.starting {
                *since = Instant::now();
            }
        } else if self.starting.is_none() {
            // Gone, stopped from elsewhere: one started after is not this viewer's.
            self.recorder_ours = false;
        } else if self
            .starting
            .is_some_and(|since| since.elapsed() > START_PATIENCE)
        {
            self.starting = None;
            let log = link::log_path();
            let why = std::fs::read_to_string(&log)
                .ok()
                .and_then(|text| link::why_not_started(&text))
                .unwrap_or_else(|| format!("no reason given in {}", log.display()));
            self.problem = Some(format!("Echo failed to start: {why}").into());
            cx.notify();
        }
        if seen != self.recorder {
            self.recorder = seen;
            self.find_logo(cx);
            self.find_art(cx);
            self.show_recording(cx);
            cx.notify();
        }
        // A game closed since the window opened, or a recorder started from elsewhere.
        self.adopt_recorder(cx);
        // The list of open games goes when there is no longer a choice to make.
        let status = self.status();
        if self.switching && format::switchable(status).is_empty() {
            self.switch_list(false, cx);
        }
        if refresh && self.page == Page::Clips {
            self.gallery.update(cx, |gallery, cx| gallery.look(cx));
        }
    }

    /// Has the logo before the game's name be that of the game the recorder now names. It
    /// is read off the window's thread, and only when the game is another.
    fn find_logo(&mut self, cx: &mut Context<Self>) {
        let status = self.status();
        let from = format::logo(status);
        if from == self.logo_from {
            return;
        }
        let game = status.map(|status| status.app.clone()).unwrap_or_default();
        let from = from.to_vec();
        self.logo_from.clone_from(&from);
        // GPUI keeps a drawn picture until told to drop it.
        if let Some(old) = self.logo.take() {
            cx.drop_image(old, None);
        }
        // Whatever was being read is for a game that is no longer the one named.
        self._logo = if from.is_empty() {
            Task::ready(())
        } else {
            cx.spawn(async move |this, cx| {
                let kept = game.clone();
                let logo = cx
                    .background_spawn(async move { logo::from_for(&from, &kept, &logo::folder()) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let found = logo.is_some();
                    this.logo = logo.map(Arc::new);
                    if found && !game.is_empty() {
                        this.gallery
                            .update(cx, |gallery, cx| gallery.reload_logo(game, cx));
                    }
                    this.show_recording(cx);
                    cx.notify();
                });
            })
        };
    }

    /// Has the gallery show a card for the session being recorded whole and for each clip
    /// being saved, with the logo as it now is, or none. Called whenever the recorder says
    /// something else and whenever the logo is another, so the gallery never draws one
    /// that was dropped here.
    fn show_recording(&mut self, cx: &mut Context<Self>) {
        let status = self.status();
        let recording = format::recorded(status).map(|(game, stop)| Recording {
            game: game.to_owned(),
            logo: self.logo.clone(),
            stop,
        });
        // The logo is the game being played's: a clip of another has none.
        let played = status.map(|status| status.app.as_str());
        let saving = format::saving(status)
            .iter()
            .rev()
            .map(|clip| SavingClip {
                id: clip.id,
                game: clip.game.clone(),
                length: Duration::from_millis(clip.length),
                file: (!clip.file.is_empty()).then(|| clip.file.clone().into()),
                logo: self
                    .logo
                    .clone()
                    .filter(|_| played == Some(clip.game.as_str())),
            })
            .collect();
        self.gallery.update(cx, |gallery, cx| {
            gallery.set_recording(recording, cx);
            gallery.set_saving(saving, cx);
        });
    }

    /// Has the art behind the game's name be that of the game the recorder now names, made
    /// as the logo is: off the window's thread, and only when the game is another.
    fn find_art(&mut self, cx: &mut Context<Self>) {
        let status = self.status();
        let of = format::art(status).map(|(game, steam)| (game.to_owned(), steam.to_owned()));
        if of == self.art_of {
            return;
        }
        self.art_of.clone_from(&of);
        if let Some(old) = self.art.take() {
            cx.drop_image(old, None);
        }
        // The art is dimmed into the bar's own colour.
        let panel = theme::panel();
        let under = [panel.r, panel.g, panel.b].map(|colour| (colour * 255.).round() as u8);
        // Whatever was being found is for a game that is no longer the one named. A
        // picture being fetched for it is still kept for when it next is.
        self._art = match of {
            None => Task::ready(()),
            Some((game, steam)) => cx.spawn(async move |this, cx| {
                // Finding it can mean asking SteamGridDB, which is not quick.
                let art = cx
                    .background_spawn(async move {
                        let file = art::find(&game, &steam, &art::folder(), art::key().as_deref())?;
                        logo::art(&file, under)
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.art = art.map(Arc::new);
                    cx.notify();
                });
            }),
        };
    }

    /// Drops the list of open games down from the top bar, or closes it.
    fn switch_list(&mut self, open: bool, cx: &mut Context<Self>) {
        self.switching = open;
        // A clip being played has its picture in a window of its own, which would lie
        // over the list.
        self.cover(cx);
        cx.notify();
    }

    /// Asks the recorder to clip the open game with this process id.
    fn switch_to(&mut self, process: u32, cx: &mut Context<Self>) {
        self.switch_list(false, cx);
        if !link::switch_to(process) {
            return;
        }
        self._switched = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SWITCH_WAIT).await;
            let _ = this.update(cx, |this, cx| this.look(false, cx));
        });
    }

    /// The button after the game's name, and under it while it is open the games that are
    /// open, by title: a click on one has the recorder clip it.
    fn switcher(
        &self,
        games: Vec<(u32, SharedString, bool)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.switching;
        let place = self.switch_button.clone();
        let button_place = place.clone();
        div()
            .relative()
            .flex_none()
            .ml_1()
            .child(
                div()
                    .id("switch-game")
                    // Or a press on it would drag the window.
                    .occlude()
                    .relative()
                    .w(px(20.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    // The arrow alone, brighter under the mouse and while the list is open.
                    .text_color(if open { theme::text() } else { theme::muted() })
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::text()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.switch_list(!this.switching, cx);
                    }))
                    .child(
                        canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(icon(CHEVRON_DOWN).text_size(px(10.))),
            )
            .when(open, |control| {
                control.child(
                    deferred(
                        list_box("open-games")
                            .absolute()
                            .top(px(26.))
                            .left_0()
                            .min_w(px(200.))
                            .max_w(px(360.))
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &MouseDownEvent, _, cx| {
                                    // A press on the button closes the list itself.
                                    if !button_place.get().contains(&event.position) {
                                        this.switch_list(false, cx);
                                    }
                                },
                            ))
                            .children(games.into_iter().map(|(process, title, played)| {
                                list_line(("open-game", process as usize), played)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.switch_to(process, cx);
                                    }))
                                    .child(div().min_w_0().truncate().child(title))
                            })),
                    )
                    .with_priority(1),
                )
            })
    }

    /// Plays `clip` where the gallery was.
    fn play(&mut self, clip: ClipFile, window: &mut Window, cx: &mut Context<Self>) {
        // Not a clip that is being compressed, cropped, cut down or restored: nothing can
        // take the place of a clip the player holds open, and leaving it would write into a
        // file that is being read.
        let spoken_for = self.compressing.as_ref().is_some_and(|compressing| {
            let compressing = compressing.read(cx);
            compressing.working() && compressing.clip() == clip.path
        }) || self.busy.iter().any(|(held, _)| *held == clip.path);
        if spoken_for {
            return;
        }
        // Another clip being compressed, this one is not offered it until that is over.
        let elsewhere = self
            .compressing
            .as_ref()
            .is_some_and(|compressing| compressing.read(cx).working());
        let library = Library::new(&self.settings.read(cx).saved().library_dir);
        // The card's picture stands where the clip will show until the clip does.
        let poster = self.gallery.read(cx).picture_of(&clip.path, cx);
        // The gallery is not drawn under the player, and the GPU would hold its pictures
        // for it.
        self.gallery
            .update(cx, |gallery, cx| gallery.let_go_of_pictures(cx));
        let player = cx.new(|cx| {
            let mut player = Player::new(clip, library, poster, window, cx);
            player.compressing_elsewhere(elsewhere, cx);
            player
        });
        self._player = Some(cx.subscribe_in(
            &player,
            window,
            |this: &mut Self, player, event: &player::Event, window, cx| match event {
                player::Event::Closed => this.show(Page::Clips, window, cx),
                player::Event::Crop(clip, asked, stop) => {
                    let from = player.entity_id();
                    this.crop(clip.clone(), *asked, stop.clone(), from, window, cx);
                }
                player::Event::Save(clip, asked) => {
                    this.save(clip.clone(), *asked, player.entity_id(), window, cx);
                }
                player::Event::Restore(clip) => {
                    this.restore(clip.clone(), Some(player.entity_id()), window, cx);
                }
                player::Event::Changed(clip) => {
                    this.gallery
                        .update(cx, |gallery, cx| gallery.forget(clip, cx));
                }
                player::Event::Left(clip, muted) => this.write_muted(clip.clone(), *muted, cx),
                player::Event::Muted(clip) => {
                    this.gallery
                        .update(cx, |gallery, cx| gallery.read_again(clip, cx));
                }
                player::Event::Compress(clip, muted) => {
                    this.compress(clip.clone(), Some(*muted), window, cx);
                }
                player::Event::SaveAudio(clip, muted, part) => {
                    this.save_audio(clip.clone(), Some(*muted), *part, window, cx);
                }
                player::Event::Favourited => {
                    this.gallery
                        .update(cx, |gallery, cx| gallery.favourites_changed(cx));
                }
            },
        ));
        self.player = Some(player);
        self.page = Page::Clips;
        cx.notify();
    }

    /// Opens the box that compresses `clip`, over whatever is showing. `muted` is given
    /// for a clip open in the player: what is muted in it there, which the compressed
    /// clip is to say of itself.
    fn compress(
        &mut self,
        clip: ClipFile,
        muted: Option<Muted>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One clip at a time: its own menu line brings the box of the one under way back,
        // and no other clip's line can be pressed meanwhile.
        if let Some(compressing) = &self.compressing {
            compressing.update(cx, |compressing, cx| compressing.take_keys(window, cx));
            self.boxed = true;
            self.cover(cx);
            cx.notify();
            return;
        }
        let library = Library::new(&self.settings.read(cx).saved().library_dir);
        let chosen = self.chosen;
        let playing = self.status().is_some_and(|status| status.game.is_some());
        let compressing =
            cx.new(|cx| Compressing::new(clip, library, chosen, muted, playing, window, cx));
        self._compressing = Some(cx.subscribe_in(
            &compressing,
            window,
            |this: &mut Self, compressing, event: &compressing::Event, window, cx| match event {
                // The clip is spoken for from here: its card says so, and the player it
                // is open in leaves it alone.
                compressing::Event::Asked => {
                    this.chosen = compressing.read(cx).chosen();
                    let clip = compressing.read(cx).clip().to_owned();
                    this.gallery
                        .update(cx, |gallery, cx| gallery.set_compressing(Some(clip), cx));
                    if let Some(player) = this.compressed_from() {
                        player.update(cx, |player, cx| player.compressing_began(false, cx));
                    }
                }
                compressing::Event::Began { replace } => {
                    if let Some(player) = this.compressed_from().filter(|_| *replace) {
                        player.update(cx, |player, cx| player.compressing_began(true, cx));
                    }
                }
                compressing::Event::Ended {
                    let_go,
                    muted,
                    written,
                } => {
                    this.gallery
                        .update(cx, |gallery, cx| gallery.set_compressing(None, cx));
                    let clip = written.as_ref().map(|done| done.clip.clone());
                    match this.compressed_from() {
                        // The player plays what was written, and says so itself
                        // (`player::Event::Changed`).
                        Some(player) => {
                            let muted = muted.unwrap_or_default();
                            player.update(cx, |player, cx| {
                                player.compressing_ended(*let_go, muted, clip, window, cx);
                            });
                        }
                        None => {
                            if let Some(clip) = clip {
                                this.gallery
                                    .update(cx, |gallery, cx| gallery.forget(&clip, cx));
                            }
                            // A clip opened meanwhile is offered Compress again.
                            if let Some(player) = &this.player {
                                player.update(cx, |player, cx| {
                                    player.compressing_elsewhere(false, cx);
                                });
                            }
                        }
                    }
                    // With the box closed, a clip that came out smaller says so on its
                    // card and that is all; one that did not brings the box back to say why.
                    if !this.boxed {
                        if written.is_some() {
                            this.compressing_over();
                        } else {
                            compressing.update(cx, |compressing, cx| {
                                compressing.take_keys(window, cx);
                            });
                            this.boxed = true;
                            this.cover(cx);
                        }
                        cx.notify();
                    }
                }
                compressing::Event::Closed => {
                    this.chosen = compressing.read(cx).chosen();
                    this.boxed = false;
                    // Work under way goes on without its box.
                    if !compressing.read(cx).working() {
                        this.compressing_over();
                    }
                    this.cover(cx);
                    // The keys are the player's again: the box had them.
                    if let Some(player) = &this.player {
                        player.update(cx, |player, cx| player.take_keys(window, cx));
                    }
                    cx.notify();
                }
            },
        ));
        // Asked for from the player, when what is muted there is given.
        self.compressing_from = muted
            .and(self.player.as_ref())
            .map(|player| player.entity_id());
        self.compressing = Some(compressing);
        self.boxed = true;
        self.cover(cx);
        cx.notify();
    }

    /// Opens the box that saves some of `clip`'s sounds, over whatever is showing. `muted`
    /// and `part` are given for a clip open in the player: what is muted there, which opens
    /// unticked, and the part kept between its handles if they were moved.
    fn save_audio(
        &mut self,
        clip: ClipFile,
        muted: Option<Muted>,
        part: Option<(Duration, Duration)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(saving) = &self.saving_audio {
            saving.update(cx, |saving, cx| saving.take_keys(window, cx));
            return;
        }
        let saving = cx.new(|cx| SavingAudio::new(clip, muted, part, window, cx));
        self._saving_audio = Some(cx.subscribe_in(
            &saving,
            window,
            |this: &mut Self, _, event: &saving_audio::Event, window, cx| match event {
                saving_audio::Event::Closed => {
                    this.saving_audio = None;
                    this._saving_audio = None;
                    this.cover(cx);
                    // The keys are the player's again: the box had them.
                    if let Some(player) = &this.player {
                        player.update(cx, |player, cx| player.take_keys(window, cx));
                    }
                    cx.notify();
                }
            },
        ));
        self.saving_audio = Some(saving);
        self.cover(cx);
        cx.notify();
    }

    /// Whether What's new can come up now: there are notes to show, and no clip being
    /// played or box open for it to come up over.
    fn news_can_show(&self) -> bool {
        self.news.is_some()
            && self.notes.is_none()
            && self.player.is_none()
            && self.compressing.is_none()
            && self.saving_audio.is_none()
    }

    /// Opens What's new over whatever is showing, for the one time it does.
    fn show_whats_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.news_can_show() {
            return;
        }
        let Some(news) = self.news.take() else {
            return;
        };
        let notes = cx.new(|cx| NotesBox::whats_new(news, window, cx));
        self.show_notes(notes, cx);
        if std::env::var_os("ECHO_SHOW").is_none() {
            whats_new::mark_seen();
        }
    }

    /// Puts a box of release notes over whatever is showing, until it is closed.
    fn show_notes(&mut self, notes: Entity<NotesBox>, cx: &mut Context<Self>) {
        self._notes = Some(cx.subscribe(
            &notes,
            |this: &mut Self, _, _: &release_notes::Closed, cx| {
                this.notes = None;
                this._notes = None;
                cx.notify();
            },
        ));
        self.notes = Some(notes);
        cx.notify();
    }

    /// Crops `clip` as its player asked (`player::Event::Crop`), here so that it goes on
    /// with the player left. While that player is showing it hears how far along the
    /// crop is and plays what was written; with it gone, the gallery forgets what it
    /// knew of the clip written, so its card shows the new picture.
    fn crop(
        &mut self,
        clip: ClipFile,
        asked: crop::Asked,
        stop: compress::Stop,
        from: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = clip.path.clone();
        self.hold(held.clone(), Doing::Cropping, cx);
        let library = Library::new(&self.settings.read(cx).saved().library_dir);
        let (shares, mut heard) = mpsc::unbounded::<f32>();
        cx.spawn_in(window, async move |this, cx| {
            let stopped = stop.clone();
            let saving = cx.background_spawn(async move {
                crop::save(&clip.path, &library, &clip.game, asked, &stop, |share| {
                    let _ = shares.unbounded_send(share);
                })
            });
            // Ends when the save does, which lets go of what it says how far along it is.
            while let Some(share) = heard.next().await {
                let told = this.update(cx, |this, cx| {
                    if let Some(player) = this.player_of(from) {
                        player.update(cx, |player, cx| player.crop_progress(share, cx));
                    }
                });
                if told.is_err() {
                    return;
                }
            }
            let written = saving.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.let_go(&held, cx);
                match (this.player_of(from), written) {
                    // It plays what was written, and says so itself (`player::Event::Changed`).
                    (Some(player), written) => player.update(cx, |player, cx| {
                        player.crop_ended(asked, written, window, cx);
                    }),
                    (None, Ok(written)) => {
                        this.gallery
                            .update(cx, |gallery, cx| gallery.forget(&written, cx));
                    }
                    (None, Err(_)) if stopped.asked() => {}
                    (None, Err(e)) => this.not_done(&held, "cropped", &e, cx),
                }
            });
        })
        .detach();
    }

    /// Cuts `clip` down as its player asked (`player::Event::Save`), here for the reason a
    /// crop is: it goes on with the player left, and what came of it is said either way.
    fn save(
        &mut self,
        clip: ClipFile,
        asked: trim::Asked,
        from: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = clip.path.clone();
        self.hold(held.clone(), Doing::Saving, cx);
        let library = Library::new(&self.settings.read(cx).saved().library_dir);
        cx.spawn_in(window, async move |this, cx| {
            let written = cx
                .background_spawn(async move {
                    trim::save(&clip.path, &library, &clip.game, asked).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.let_go(&held, cx);
                match (this.player_of(from), written) {
                    // It plays what was written, and says so itself (`player::Event::Changed`).
                    (Some(player), written) => player.update(cx, |player, cx| {
                        player.save_ended(asked, written, window, cx);
                    }),
                    (None, Ok(written)) => {
                        this.gallery
                            .update(cx, |gallery, cx| gallery.forget(&written, cx));
                    }
                    (None, Err(e)) => this.not_done(&held, "saved", &e, cx),
                }
            });
        })
        .detach();
    }

    /// Puts `clip` back as it was recorded, from the Recycle Bin, with its edit going there
    /// in its place (`original::restore`). `from` is the player it was asked for in, which
    /// plays what came back if it is still showing.
    fn restore(
        &mut self,
        clip: PathBuf,
        from: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.hold(clip.clone(), Doing::Restoring, cx);
        cx.spawn_in(window, async move |this, cx| {
            let file = clip.clone();
            let done = cx
                .background_spawn(
                    async move { original::restore(&file).map_err(|e| e.to_string()) },
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.let_go(&clip, cx);
                match (from.and_then(|from| this.player_of(from)), done) {
                    (Some(player), done) => player.update(cx, |player, cx| {
                        player.restore_ended(done, window, cx);
                    }),
                    (None, Ok(())) => {
                        this.gallery
                            .update(cx, |gallery, cx| gallery.forget(&clip, cx));
                    }
                    (None, Err(e)) => this.not_done(&clip, "restored", &e, cx),
                }
            });
        })
        .detach();
    }

    /// Says that a clip whose player is not showing was not `done` after all, and why.
    fn not_done(&mut self, clip: &Path, done: &str, why: &str, cx: &mut Context<Self>) {
        let name = clip.file_name().unwrap_or_default().to_string_lossy();
        self.problem = Some(format!("{name} was not {done}: {why}").into());
        cx.notify();
    }

    /// Something is being done to `clip`: the gallery leaves it alone from here, as this
    /// does, until [`Viewer::let_go`].
    fn hold(&mut self, clip: PathBuf, doing: Doing, cx: &mut Context<Self>) {
        self.busy.push((clip, doing));
        self.tell_busy(cx);
    }

    fn let_go(&mut self, clip: &Path, cx: &mut Context<Self>) {
        self.busy.retain(|(held, _)| held != clip);
        self.tell_busy(cx);
    }

    fn tell_busy(&self, cx: &mut Context<Self>) {
        let busy = self.busy.clone();
        self.gallery
            .update(cx, |gallery, cx| gallery.set_busy(busy, cx));
    }

    /// The player with this id, if it is the one showing.
    fn player_of(&self, id: EntityId) -> Option<Entity<Player>> {
        self.player
            .clone()
            .filter(|player| player.entity_id() == id)
    }

    /// The player the clip being compressed was open in when that was asked for, if it is
    /// still the one showing: it left the clip alone meanwhile and plays what comes of it.
    fn compressed_from(&self) -> Option<Entity<Player>> {
        self.player
            .clone()
            .filter(|player| Some(player.entity_id()) == self.compressing_from)
    }

    /// Lets go of the clip that was compressed, or was not after all, and of its box.
    fn compressing_over(&mut self) {
        self.compressing = None;
        self._compressing = None;
        self.compressing_from = None;
        self.boxed = false;
    }

    /// What the recorder says about itself, if one is running and has said.
    fn status(&self) -> Option<&Status> {
        self.recorder.as_ref().and_then(Option::as_ref)
    }

    /// Keeps the picture of a clip being played out of the way of what the window shows
    /// where it is: the picture is a window of its own, which would lie over it. It is
    /// taken off for the list of open games, which hangs over it, and has a hole cut in
    /// it for a box (Compress, Save audio), so the clip still shows round the box.
    fn cover(&self, cx: &mut Context<Self>) {
        let switching = self.switching;
        let boxed = (self.boxed && self.compressing.is_some()) || self.saving_audio.is_some();
        let under = self.player.as_ref().map(Entity::downgrade);
        if let Some(compressing) = &self.compressing {
            compressing.update(cx, |compressing, _| compressing.stands_over(under.clone()));
        }
        if let Some(saving) = &self.saving_audio {
            saving.update(cx, |saving, _| saving.stands_over(under.clone()));
        }
        if let Some(player) = &self.player {
            player.update(cx, |player, cx| {
                player.cover(switching);
                player.boxed(boxed, cx);
            });
        }
    }

    /// Writes into a clip the player has let go of which of its sounds are muted, and has
    /// its card say so.
    fn write_muted(&self, clip: PathBuf, muted: Muted, cx: &mut Context<Self>) {
        let gallery = self.gallery.clone();
        cx.spawn(async move |_, cx| {
            let written = clip.clone();
            cx.background_spawn(async move { player::write_muted(&written, muted) })
                .await;
            gallery.update(cx, |gallery, cx| gallery.read_again(&clip, cx));
        })
        .detach();
    }

    fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        // Either tab leaves a clip being played: the picture is a window of its own over
        // this one, and goes with its player.
        let left = self.player.take();
        self._player = None;
        // Full screen is the player's, and the window has no top bar meanwhile.
        if left.is_some() && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        // A sound muted in the clip, or let be heard again, is written into the clip's
        // file now that the player has let go of it.
        if let Some((clip, muted)) = left
            .as_ref()
            .and_then(|player| player.update(cx, |player, _| player.leave()))
        {
            self.write_muted(clip, muted, cx);
        }
        let left = left.is_some();
        if self.page != page || left {
            self.page = page;
            match page {
                Page::Clips => self.gallery.update(cx, |gallery, cx| gallery.refresh(cx)),
                // What the page says of Windows (the default sound device, starting with
                // it) may be out of date by now.
                Page::Settings => self
                    .settings
                    .update(cx, |settings, cx| settings.look_again(cx)),
            }
            cx.notify();
        }
    }

    /// The top bar: what is being recorded and with which settings, at a glance, and the
    /// window's own buttons. It is also the handle the window is dragged by.
    fn top_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status();
        // What the recorder is using if it says; what the file says if not.
        // It is worded here, so that nothing of the settings is copied to draw the bar.
        let config = status.map_or_else(|| self.settings.read(cx).saved(), |s| &s.config);
        let clip_key = config.hotkeys.clip;
        let clip_length = format::clip_length(config.capture.clip_seconds);
        let video = format::video(&config.capture);
        let pc_audio = format::pc_audio_short(config.audio.pc);
        let mic = format::mic(config.audio.mic);
        // What a press of the hotkey would clip. With no recorder there is nothing to say
        // it, which is a different thing from a recorder with nothing to record.
        let (state, game): (&str, Option<SharedString>) = match &self.recorder {
            Some(_) => {
                let (state, game) = format::clipping(status);
                (state, game.map(|game| game.to_owned().into()))
            }
            None if self.starting.is_some() => ("Starting", None),
            None => ("Recorder not running", None),
        };
        let running = status.is_some_and(|status| !status.app.is_empty());
        let glows = format::glows(status);
        // The games to switch between, when more than one is open: its process, its
        // title, and whether it is the one being clipped.
        let playing = status.and_then(|status| status.game);
        let games: Vec<(u32, SharedString, bool)> = format::switchable(status)
            .into_iter()
            .map(|game| {
                (
                    game.process,
                    game.title.clone().into(),
                    playing == Some(game.process),
                )
            })
            .collect();

        div()
            .window_control_area(WindowControlArea::Drag)
            .h(px(theme::TOP_BAR_HEIGHT))
            .w_full()
            .flex()
            .flex_none()
            .items_center()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .relative()
                    .h_full()
                    // As far from the window's edge as the words end from the line
                    // after them, which is this box's right side and the next's left.
                    .pl_5()
                    .pr_3()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    // Art of the game, behind everything else here. It is made dimmed and
                    // ending in the bar's colour, so it needs nothing drawn over it; the
                    // box is at least as wide as it, so it is never cut short.
                    .when_some(self.art.clone(), |named, art| {
                        named.min_w(px(ART_WIDTH)).overflow_hidden().child(
                            img(art)
                                .absolute()
                                .top_0()
                                .left_0()
                                .w(px(ART_WIDTH))
                                .h_full()
                                .object_fit(ObjectFit::Cover),
                        )
                    })
                    // A display has no art: a faint red in its place, from under the dot
                    // into the bar's colour at the box's right edge.
                    .when(glows, |named| {
                        named.bg(linear_gradient(
                            90.,
                            linear_color_stop(theme::desktop_glow(), 0.),
                            linear_color_stop(theme::panel(), 1.),
                        ))
                    })
                    // Moved down to sit on the words' baseline: letters are drawn under the
                    // middle of their line, so a dot in the middle of it looks high.
                    .child(
                        div()
                            .relative()
                            .top(px(DOT_DROP))
                            .size(px(8.))
                            .rounded_full()
                            .bg(if running {
                                theme::recording()
                            } else {
                                theme::faint()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(15.))
                            .line_height(px(22.))
                            .child(
                                div()
                                    .flex_none()
                                    .when(!running, |state| state.text_color(theme::muted()))
                                    .child(state),
                            )
                            .when_some(game, |line, game| {
                                line.when_some(self.logo.clone(), |line, logo| {
                                    line.child(
                                        img(logo)
                                            .flex_none()
                                            .size(px(LOGO))
                                            .rounded(px(3.))
                                            // Set well off the word before it and a
                                            // little off the name, which it goes with,
                                            // and down with the letters as the icons
                                            // beside words are.
                                            .ml(px(6.))
                                            .mr(px(2.))
                                            .relative()
                                            .top(px(1.)),
                                    )
                                })
                                .child(
                                    div()
                                        .max_w(px(240.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(game),
                                )
                            })
                            .when(!games.is_empty(), |line| {
                                line.child(self.switcher(games, cx))
                            }),
                    ),
            )
            .child(
                div()
                    .ml_2()
                    .h_full()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .overflow_hidden()
                    .text_sm()
                    .child(glance().child(hotkey_cap(clip_key)).child(clip_length))
                    .child(glance().child(glance_icon(MONITOR)).child(video))
                    .child(
                        glance()
                            .child(glance_icon(SPEAKER))
                            .child(pc_audio)
                            .child(div().text_color(theme::muted()).child(mic)),
                    ),
            )
            // With Automatic Updates off, a waiting update is only in the settings.
            .when(
                self.update.is_some() && self.settings.read(cx).saved().system.auto_update,
                |bar| bar.child(self.update_button(cx)),
            )
            .child(self.tab("Clips", CLIPS, Page::Clips, cx))
            .child(self.tab("Settings", GEAR, Page::Settings, cx))
            .child(div().w_3())
            .child(caption_button(
                "minimize",
                "\u{e921}",
                WindowControlArea::Min,
                false,
            ))
            .child(caption_button(
                "maximize",
                if window.is_maximized() {
                    "\u{e923}"
                } else {
                    "\u{e922}"
                },
                WindowControlArea::Max,
                false,
            ))
            .child(caption_button(
                "close",
                "\u{e8bb}",
                WindowControlArea::Close,
                true,
            ))
    }

    /// Shown once an update has downloaded: pressed, it is applied and Echo starts again.
    fn update_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("update")
            .occlude()
            .h_full()
            .px_3()
            .flex()
            .flex_none()
            .items_center()
            // Its icon alone, in blue: dimmed once pressed, while the update starts.
            .text_color(if self.updating {
                theme::muted()
            } else {
                theme::accent()
            })
            .cursor_pointer()
            .hover(|style| style.text_color(theme::text()))
            .on_click(cx.listener(|this, _, _, cx| this.apply_update(cx)))
            // Its tip, drawn by the button rather than GPUI's tooltip, which hangs off the
            // pointer: centred under the icon, the moment the pointer is over it.
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                this.update_tip = *over;
                cx.notify();
            }))
            .child(icon_by_words(DOWNLOAD).text_size(px(15.)))
            // `ECHO_SHOW=tip`: shown with no pointer, for a look.
            .when(self.update_tip || crate::shown("tip"), |button| {
                button.relative().child(deferred(
                    div()
                        .absolute()
                        .top(px(theme::TOP_BAR_HEIGHT - 6.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(tip_box("Update now")),
                ))
            })
    }

    fn tab(
        &self,
        name: &'static str,
        glyph: &'static str,
        page: Page,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shown = self.page == page;
        div()
            .id(name)
            .occlude()
            .h_full()
            .px_3()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .border_b_2()
            .border_color(if shown {
                theme::accent()
            } else {
                gpui::transparent_black().into()
            })
            .text_sm()
            .text_color(if shown { theme::text() } else { theme::muted() })
            .cursor_pointer()
            .hover(|style| style.text_color(theme::text()))
            .on_click(cx.listener(move |this, _, window, cx| this.show(page, window, cx)))
            .child(icon_by_words(glyph).text_size(px(15.)))
            .child(name)
    }
}

/// How far under the middle of the top bar the state's dot is drawn.
const DOT_DROP: f32 = 2.;
/// The side of the game's logo before its name.
const LOGO: f32 = 17.;
/// How wide the art behind the game's name is: half the pixels it is made at.
const ART_WIDTH: f32 = (logo::ART.0 / 2) as f32;

/// Windows' icons for a display, a loudspeaker, a video camera and a cog.
const MONITOR: &str = "\u{e7f4}";
const SPEAKER: &str = "\u{e767}";
const CLIPS: &str = "\u{e714}";
const GEAR: &str = "\u{e713}";
/// And for a download, for an update waiting.
const DOWNLOAD: &str = "\u{e896}";
/// And for a list that drops down.
const CHEVRON_DOWN: &str = "\u{e70d}";

/// One group of settings in the top bar, set off from the one before it by a line.
fn glance() -> gpui::Div {
    div()
        .h(px(22.))
        .px_4()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .border_l_1()
        .border_color(theme::border())
}

fn glance_icon(glyph: &'static str) -> gpui::Div {
    icon_by_words(glyph)
        .text_size(px(15.))
        .text_color(theme::muted())
}

/// One of the window's own three buttons. Windows does the minimising, maximising and
/// closing itself once it is told which part of the window each one is.
fn caption_button(
    id: &'static str,
    glyph: &'static str,
    area: WindowControlArea,
    closes: bool,
) -> impl IntoElement {
    div()
        .id(id)
        .occlude()
        .window_control_area(area)
        .w(px(46.))
        .h_full()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .text_size(px(10.))
        .hover(move |style| {
            style.bg(if closes {
                theme::close_hover()
            } else {
                theme::hover()
            })
        })
        .child(icon(glyph))
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Here, as whatever was in its way going has the window drawn again.
        if self.news_can_show() {
            cx.defer_in(window, Self::show_whats_new);
        }
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .text_color(theme::text())
            // Full screen, which only the player's button gives, the clip has the screen.
            .when(!window.is_fullscreen(), |root| {
                root.child(self.top_bar(window, cx))
            })
            .when_some(self.problem.clone(), |root, problem| {
                root.child(toast(
                    problem,
                    cx.listener(|this, _, _, cx| {
                        this.problem = None;
                        cx.notify();
                    }),
                ))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(match (self.page, &self.player) {
                        (Page::Clips, Some(player)) => player.clone().into_any_element(),
                        (Page::Clips, None) => self.gallery.clone().into_any_element(),
                        (Page::Settings, _) => self.settings.clone().into_any_element(),
                    })
                    // Over whichever of them shows, and not over the top bar: the window
                    // can still be moved and closed.
                    .when_some(
                        self.compressing.clone().filter(|_| self.boxed),
                        |under, compressing| {
                            under.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                    .child(compressing),
                            )
                        },
                    )
                    .when_some(self.saving_audio.clone(), |under, saving| {
                        under.child(div().absolute().top_0().left_0().size_full().child(saving))
                    })
                    .when_some(self.notes.clone(), |under, notes| {
                        under.child(div().absolute().top_0().left_0().size_full().child(notes))
                    }),
            )
    }
}
