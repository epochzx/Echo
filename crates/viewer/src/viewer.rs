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
    linear_color_stop, linear_gradient, prelude::*, px, rgb, rgba, svg,
};

use crate::compress::Quality;
use crate::compressing::{self, Compressing};
use crate::gallery::{Compress, Doing, Gallery, Open, Recording, Restore, SaveAudio, SavingClip};
use crate::player::Player;
use crate::release_notes::{self, NotesBox};
use crate::saving_audio::{self, SavingAudio};
use crate::settings::{ReadNotes, Saved, Settings, UpdateAsked, Updates, hotkey_cap};
use crate::widgets::{icon, icon_by_words, list_box, list_line, notice, tip_box, toast};
use crate::{
    art, compress, crop, format, link, logo, original, player, theme, trim, update, whats_new, work,
};

// recorder poll interval
const LOOK: Duration = Duration::from_secs(1);
// fallback gallery refresh cadence in polls
const LOOKS_PER_REFRESH: u32 = 3;
// timeout waiting for spawned recorder to appear
const START_PATIENCE: Duration = Duration::from_secs(4);
// delay before re-polling recorder after game switch
const SWITCH_WAIT: Duration = Duration::from_millis(300);
// duration up-to-date label stays visible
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
    player: Option<Entity<Player>>,
    compressing: Option<Entity<Compressing>>,
    // compress dialog visible; closing hides dialog while work continues
    boxed: bool,
    // player entity that initiated compression
    compressing_from: Option<EntityId>,
    // last compress dialog selection (quality, replace)
    chosen: (Quality, bool),
    // clips currently being cropped, trimmed, or restored
    busy: Vec<(PathBuf, Doing)>,
    // none when recorder not running, some(none) when status unread
    recorder: Option<Option<Status>>,
    // when recorder spawn began while waiting for it to appear
    starting: Option<Instant>,
    // recorder spawned as child process so task manager groups it with viewer
    recorder_ours: bool,
    // replacement recorder spawn in flight
    restarting: bool,
    // open-games dropdown visible
    switching: bool,
    // switcher button bounds to ignore clicks on it in mouse-down-out
    switch_button: Rc<Cell<Bounds<Pixels>>>,
    // exe paths last used to load game logo
    logo_from: Vec<String>,
    logo: Option<Arc<RenderImage>>,
    // (game, steam art path) last used to load header art
    art_of: Option<(String, String)>,
    art: Option<Arc<RenderImage>>,
    problem: Option<SharedString>,
    // waiting game title whose restore notice was dismissed
    waiting_dismissed: Option<String>,
    _logo: Task<()>,
    _art: Task<()>,
    _looking: Task<()>,
    // reacts immediately to recorder status change signal
    _told: Task<()>,
    _switched: Task<()>,
    _saved: Subscription,
    _update_asked: Subscription,
    _opened: Subscription,
    _compress: Subscription,
    _save_audio: Subscription,
    _restore: Subscription,
    _player: Option<Subscription>,
    _compressing: Option<Subscription>,
    saving_audio: Option<Entity<SavingAudio>>,
    _saving_audio: Option<Subscription>,
    // downloaded update version waiting to apply
    update: Option<SharedString>,
    updating: bool,
    update_tip: bool,
    checking: bool,
    up_to_date: bool,
    _fetching: Task<()>,
    notes: Option<Entity<NotesBox>>,
    _notes: Option<Subscription>,
    _read_notes: Subscription,
    // pending post-update release notes waiting for clear screen
    news: Option<whats_new::News>,
    _news: Task<()>,
}

impl Viewer {
    pub fn new(page: Page, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = cx.new(|cx| Settings::new(window, cx));
        let library = Library::new(&settings.read(cx).saved().library_dir);
        // preview mode opens newest clip directly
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
            // default to best quality replacing original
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
            waiting_dismissed: None,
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
            update: crate::shown("update").then(|| "9.9.9".into()),
            updating: false,
            update_tip: false,
            checking: automatic && !looked_at,
            up_to_date: false,
            // fetch update if auto-update on, else only check already-downloaded pending update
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
        // start or adopt recorder unless preview mode
        if viewer.recorder.is_none() {
            if !looked_at {
                viewer.start_recorder(cx);
            }
        } else {
            viewer.adopt_recorder(cx);
        }
        viewer
    }

    fn start_recorder(&mut self, cx: &mut Context<Self>) {
        self.starting = Some(Instant::now());
        self.recorder_ours = true;
        // spawn off ui thread so windows startup scan does not delay window
        cx.spawn(async move |this, cx| {
            // waits for any exiting recorder first
            let started = cx.background_spawn(async { link::start_once_gone() }).await;
            let _ = this.update(cx, |this, cx| {
                match started {
                    // start timeout clock once process actually launches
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

    fn check_update(&mut self, cx: &mut Context<Self>) {
        if self.checking || self.updating {
            return;
        }
        self.checking = true;
        self.up_to_date = false;
        self.problem = None;
        self.tell_updates(cx);
        cx.notify();
        // replacing task cancels any pending up-to-date clear timer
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

    // stops recorder and launches updater; allowed during game, blocked during session recording
    fn apply_update(&mut self, cx: &mut Context<Self>) {
        // avoid racing recorder spawn against directory swap
        if self.updating || self.restarting || self.starting.is_some() {
            return;
        }
        // hard exit would abort active clip edits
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
        // remember to restart recorder if apply fails
        let recorded = self.recorder.is_some();
        self.updating = true;
        self.problem = None;
        self.tell_updates(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            // runs off ui thread while waiting for recorder exit
            let applied = cx
                .background_spawn(async { update::apply(&[], true) })
                .await;
            if applied.is_ok() {
                // save window placement before hard exit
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

    // restarts externally-started recorder as child when idle so task manager groups them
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
        // new recorder stops old one on handoff so status stays continuous
        cx.spawn(async move |this, cx| {
            let restarted = cx.background_spawn(async { link::restart() }).await;
            let _ = this.update(cx, |this, cx| {
                this.restarting = false;
                if let Err(e) = restarted {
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
            // keep resetting start timeout while previous recorder is still exiting
            if let Some(since) = &mut self.starting {
                *since = Instant::now();
            }
        } else if self.starting.is_none() {
            // externally stopped, so next recorder is not our child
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
            let waiting = self
                .status()
                .map(|status| status.waiting.as_str())
                .filter(|waiting| !waiting.is_empty());
            if self.waiting_dismissed.as_deref() != waiting {
                self.waiting_dismissed = None;
            }
            self.find_logo(cx);
            self.find_art(cx);
            self.show_recording(cx);
            cx.notify();
        }
        self.adopt_recorder(cx);
        let status = self.status();
        if self.switching && format::switchable(status).is_empty() {
            self.switch_list(false, cx);
        }
        if refresh && self.page == Page::Clips {
            self.gallery.update(cx, |gallery, cx| gallery.look(cx));
        }
    }

    fn find_logo(&mut self, cx: &mut Context<Self>) {
        let status = self.status();
        let from = format::logo(status);
        if from == self.logo_from {
            return;
        }
        let game = status.map(|status| status.app.clone()).unwrap_or_default();
        let from = from.to_vec();
        self.logo_from.clone_from(&from);
        // explicitly drop previous gpui image handle
        if let Some(old) = self.logo.take() {
            cx.drop_image(old, None);
        }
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

    // syncs active recording and saving cards so gallery never holds dropped logo
    fn show_recording(&mut self, cx: &mut Context<Self>) {
        let status = self.status();
        let recording = format::recorded(status).map(|(game, stop)| Recording {
            game: game.to_owned(),
            logo: self.logo.clone(),
            stop,
        });
        // only attach current game logo to matching saving clips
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
        // blend art fade target with panel background
        let panel = theme::panel();
        let under = [panel.r, panel.g, panel.b].map(|colour| (colour * 255.).round() as u8);
        self._art = match of {
            None => Task::ready(()),
            Some((game, steam)) => cx.spawn(async move |this, cx| {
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

    fn switch_list(&mut self, open: bool, cx: &mut Context<Self>) {
        self.switching = open;
        // hide video hwnd so dropdown renders above it
        self.cover(cx);
        cx.notify();
    }

    // process id or desktop sentinel in hybrid mode
    fn switch_to(&mut self, process: u32, cx: &mut Context<Self>) {
        self.waiting_dismissed = None;
        self.switch_list(false, cx);
        if !link::switch_to(process) {
            return;
        }
        self._switched = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SWITCH_WAIT).await;
            let _ = this.update(cx, |this, cx| this.look(false, cx));
        });
    }

    fn switcher(
        &self,
        label: impl IntoElement,
        games: Vec<(u32, SharedString, bool)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.switching;
        let place = self.switch_button.clone();
        let button_place = place.clone();
        div()
            .relative()
            .flex_none()
            .child(
                div()
                    .id("switch-game")
                    .group("switch-game")
                    // prevent top bar drag
                    .occlude()
                    .relative()
                    .py_1()
                    .flex()
                    .items_center()
                    .text_color(if open { rgb(0xffffff) } else { theme::text() })
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgb(0xffffff)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.switch_list(!this.switching, cx);
                    }))
                    .child(
                        canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .child(label)
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .ml(px(6.))
                            .top(px(DOT_DROP))
                            .size(px(16.))
                            .child(
                                svg()
                                    .data(CHEVRON_SHADOW)
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                    .text_color(rgba(0x000000e6)),
                            )
                            .child(
                                svg()
                                    .data(CHEVRON_DOWN)
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                    .text_color(if open { rgb(0xffffff) } else { theme::text() })
                                    .group_hover("switch-game", |style| {
                                        style.text_color(rgb(0xffffff))
                                    }),
                            ),
                    ),
            )
            .when(open, |control| {
                control.child(
                    deferred(
                        list_box("open-games")
                            .absolute()
                            .top(px(30.))
                            .left_0()
                            .min_w(px(200.))
                            .max_w(px(360.))
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &MouseDownEvent, _, cx| {
                                    // ignore clicks on toggle button itself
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

    fn play(&mut self, clip: ClipFile, window: &mut Window, cx: &mut Context<Self>) {
        // block opening clips with active background edits
        let spoken_for = self.compressing.as_ref().is_some_and(|compressing| {
            let compressing = compressing.read(cx);
            compressing.working() && compressing.clip() == clip.path
        }) || self.busy.iter().any(|(held, _)| *held == clip.path);
        if spoken_for {
            return;
        }
        let elsewhere = self
            .compressing
            .as_ref()
            .is_some_and(|compressing| compressing.read(cx).working());
        let library = Library::new(&self.settings.read(cx).saved().library_dir);
        // reuse gallery thumbnail as poster until first frame paints
        let poster = self.gallery.read(cx).picture_of(&clip.path, cx);
        // free gallery textures while hidden under player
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

    fn compress(
        &mut self,
        clip: ClipFile,
        muted: Option<Muted>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // only one compression at a time; reopen existing dialog if active
        if let Some(compressing) = &self.compressing {
            compressing.update(cx, |compressing, cx| compressing.take_keys(window, cx));
            self.boxed = true;
            self.cover(cx);
            cx.notify();
            return;
        }
        let library = Library::new(&self.settings.read(cx).saved().library_dir);
        let chosen = self.chosen;
        let playing = self
            .status()
            .is_some_and(|status| status.game.is_some() || !status.games.is_empty());
        let compressing =
            cx.new(|cx| Compressing::new(clip, library, chosen, muted, playing, window, cx));
        self._compressing = Some(cx.subscribe_in(
            &compressing,
            window,
            |this: &mut Self, compressing, event: &compressing::Event, window, cx| match event {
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
                            if let Some(player) = &this.player {
                                player.update(cx, |player, cx| {
                                    player.compressing_elsewhere(false, cx);
                                });
                            }
                        }
                    }
                    // reopen hidden dialog on failure so error is shown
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
                    // keep entity alive while compression runs in background
                    if !compressing.read(cx).working() {
                        this.compressing_over();
                    }
                    this.cover(cx);
                    // return keyboard focus to player
                    if let Some(player) = &this.player {
                        player.update(cx, |player, cx| player.take_keys(window, cx));
                    }
                    cx.notify();
                }
            },
        ));
        // muted is some only when opened from player
        self.compressing_from = muted
            .and(self.player.as_ref())
            .map(|player| player.entity_id());
        self.compressing = Some(compressing);
        self.boxed = true;
        self.cover(cx);
        cx.notify();
    }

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
                    // return keyboard focus to player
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

    fn news_can_show(&self) -> bool {
        self.news.is_some()
            && self.notes.is_none()
            && self.player.is_none()
            && self.compressing.is_none()
            && self.saving_audio.is_none()
    }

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

    // runs on viewer so crop continues if player closes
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

    // runs on viewer so trim continues if player closes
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

    // restores original from recycle bin on viewer so it outlives player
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

    fn not_done(&mut self, clip: &Path, done: &str, why: &str, cx: &mut Context<Self>) {
        let name = clip.file_name().unwrap_or_default().to_string_lossy();
        self.problem = Some(format!("{name} was not {done}: {why}").into());
        cx.notify();
    }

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

    fn player_of(&self, id: EntityId) -> Option<Entity<Player>> {
        self.player
            .clone()
            .filter(|player| player.entity_id() == id)
    }

    fn compressed_from(&self) -> Option<Entity<Player>> {
        self.player
            .clone()
            .filter(|player| Some(player.entity_id()) == self.compressing_from)
    }

    fn compressing_over(&mut self) {
        self.compressing = None;
        self._compressing = None;
        self.compressing_from = None;
        self.boxed = false;
    }

    fn status(&self) -> Option<&Status> {
        self.recorder.as_ref().and_then(Option::as_ref)
    }

    // hides video hwnd for dropdowns and cuts region hole for modal dialogs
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
        // close player on tab switch so video hwnd is destroyed
        let left = self.player.take();
        self._player = None;
        // exit fullscreen when leaving player
        if left.is_some() && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        // persist pending mute changes after player releases clip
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
                // refresh audio devices and startup state
                Page::Settings => self
                    .settings
                    .update(cx, |settings, cx| settings.look_again(cx)),
            }
            cx.notify();
        }
    }

    fn top_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status();
        // prefer live recorder config, fall back to saved config
        let config = status.map_or_else(|| self.settings.read(cx).saved(), |s| &s.config);
        let clip_key = config.hotkeys.clip;
        let clip_length = format::clip_length(config.capture.clip_seconds);
        let video = format::video(&config.capture);
        let pc_audio = format::pc_audio_short(config.audio.pc);
        let mic = format::mic(config.audio.mic);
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
        let games: Vec<(u32, SharedString, bool)> = format::switchable(status)
            .into_iter()
            .map(|choice| (choice.target, choice.title.to_owned().into(), choice.active))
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
                    .pl_5()
                    .pr_3()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    // pre-dimmed art faded into panel color; min width prevents clipping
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
                    // subtle red gradient when capturing desktop
                    .when(glows, |named| {
                        named.bg(linear_gradient(
                            90.,
                            linear_color_stop(theme::desktop_glow(), 0.),
                            linear_color_stop(theme::panel(), 1.),
                        ))
                    })
                    // offset down to align with text baseline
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
                    .child({
                        let state = div()
                            .flex_none()
                            .when(!running, |state| state.text_color(theme::muted()))
                            .child(state);
                        let line = div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(15.))
                            .line_height(px(22.));
                        match game {
                            Some(game) => {
                                let target = div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .when_some(self.logo.clone(), |target, logo| {
                                        target.child(
                                            img(logo)
                                                .flex_none()
                                                .size(px(LOGO))
                                                .rounded(px(3.))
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
                                    );
                                if games.is_empty() {
                                    line.child(state).child(target)
                                } else {
                                    line.child(state).child(self.switcher(target, games, cx))
                                }
                            }
                            None if !games.is_empty() => {
                                line.child(self.switcher(state, games, cx))
                            }
                            None => line.child(state),
                        }
                    }),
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
            // hide top bar update icon when auto-update is off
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

    fn update_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("update")
            .occlude()
            .h_full()
            .px_3()
            .flex()
            .flex_none()
            .items_center()
            .text_color(if self.updating {
                theme::muted()
            } else {
                theme::accent()
            })
            .cursor_pointer()
            .hover(|style| style.text_color(theme::text()))
            .on_click(cx.listener(|this, _, _, cx| this.apply_update(cx)))
            // custom centered tooltip instead of gpui cursor-anchored tooltip
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                this.update_tip = *over;
                cx.notify();
            }))
            .child(icon_by_words(DOWNLOAD).text_size(px(15.)))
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

// vertical offset for status dot baseline alignment
const DOT_DROP: f32 = 2.;
const LOGO: f32 = 17.;
// logical width at 2x asset resolution
const ART_WIDTH: f32 = (logo::ART.0 / 2) as f32;

// segoe fluent icon glyphs
const MONITOR: &str = "\u{e7f4}";
const SPEAKER: &str = "\u{e767}";
const CLIPS: &str = "\u{e714}";
const GEAR: &str = "\u{e713}";
const DOWNLOAD: &str = "\u{e896}";

// switcher chevron and soft shadow behind it
const CHEVRON_DOWN: &[u8] = br##"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><path d="M4.5 6.25 8 9.75 11.5 6.25" fill="none" stroke="#000" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>"##;
const CHEVRON_SHADOW: &[u8] = br##"<svg viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg"><defs><filter id="s" filterUnits="userSpaceOnUse" x="0" y="0" width="16" height="16"><feGaussianBlur stdDeviation="1.1"/></filter></defs><path d="M4.5 7 8 10.5 11.5 7" fill="none" stroke="#000" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" filter="url(#s)"/></svg>"##;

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

// native caption button delegated to windows via window control area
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
        // defer so modal opens once blocking view clears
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
            // hide top bar in player fullscreen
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
            .when(self.problem.is_none(), |root| {
                let waiting = self
                    .status()
                    .map(|status| status.waiting.as_str())
                    .filter(|waiting| !waiting.is_empty())
                    .filter(|waiting| self.waiting_dismissed.as_deref() != Some(*waiting))
                    .map(str::to_owned);
                root.when_some(waiting, |root, waiting| {
                    let message: SharedString = format!(
                        "{waiting} is minimized — Echo will switch to it once you restore it"
                    )
                    .into();
                    root.child(notice(
                        message,
                        cx.listener(move |this, _, _, cx| {
                            this.waiting_dismissed = Some(waiting.clone());
                            cx.notify();
                        }),
                    ))
                })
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
                    // overlays stay below top bar so window stays draggable and closable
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
