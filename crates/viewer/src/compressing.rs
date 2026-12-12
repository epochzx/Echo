//! The box that asks how a clip is to be compressed, shows the work going on, and says
//! what came of it. It lies over the clips or the player until it is closed; the window's
//! root owns it, since the work outlasts either screen and goes on with the box closed.

use std::path::Path;

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    Context, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseDownEvent, Rgba,
    SharedString, Subscription, Task, Window, div, prelude::*, px, relative,
};
use replay_core::library::{ClipFile, Library};
use replay_core::mp4::Muted;

use crate::compress::{self, Asked, Done, Failed, QUALITIES, Quality, Stop};
use crate::widgets::{button, choice};
use crate::{format, theme};

/// How wide the box is: the three qualities side by side.
const WIDTH: f32 = 560.;

/// What the box tells the window.
pub enum Event {
    /// Compress was pressed: the clip is spoken for until `Ended`, though the work may
    /// wait for a game to be closed first.
    Asked,
    /// The work has begun. A clip that is to be replaced must be let go of by its end.
    Began { replace: bool },
    /// It is over: with the compressed clip, or with nothing written. `let_go` is whether
    /// the work had begun on a clip that was to be replaced; `muted` is what the clip
    /// written was asked to say is muted in it.
    Ended {
        let_go: bool,
        muted: Option<Muted>,
        written: Option<Done>,
    },
    /// The box is to go. Work under way goes on without it.
    Closed,
}

/// About what the clip would come to at one quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Guess {
    /// A sample of the clip is being compressed to find out.
    Reckoning,
    About(u64),
    /// It could not be reckoned.
    Unknown,
}

/// Where the box has got to.
#[derive(Debug, Clone, PartialEq)]
enum Stage {
    Asking,
    /// Asked for while a game is being played: the work starts when the game is closed.
    Waiting,
    /// At work, this far along from 0 to 1.
    Working(f32),
    Done {
        was: u64,
        is: u64,
    },
    /// Nothing was written. `wrong` is false where nothing went wrong: the clip is as
    /// small as it gets.
    Failed {
        why: SharedString,
        wrong: bool,
    },
}

pub struct Compressing {
    clip: ClipFile,
    library: Library,
    quality: Quality,
    replace: bool,
    /// Which sounds the compressed clip is to say are muted, if not what the clip's file
    /// says: as the clip is in the player.
    muted: Option<Muted>,
    /// The game being played, by name. The work waits for it to be closed.
    game: Option<SharedString>,
    stage: Stage,
    stop: Stop,
    /// About what the clip would come to at each quality, in `QUALITIES`' order.
    guesses: [Guess; 3],
    /// What stops each of those being reckoned.
    reckoning: [Stop; 3],
    /// The keyboard is the box's while it is up: no key reaches what lies under it.
    keys: FocusHandle,
    _work: Task<()>,
    _reckoned: Vec<Task<()>>,
    _released: Subscription,
}

impl EventEmitter<Event> for Compressing {}

impl Compressing {
    /// `chosen` is what was picked the last time, which the box opens on.
    pub fn new(
        clip: ClipFile,
        library: Library,
        chosen: (Quality, bool),
        muted: Option<Muted>,
        game: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let keys = cx.focus_handle();
        window.focus(&keys, cx);
        // Said before anything is asked, where there is nothing to do the work with.
        let stage = if compress::program().is_some() {
            Stage::Asking
        } else {
            Stage::Failed {
                why: "Compressing needs ffmpeg.exe, beside Replay or installed on this PC.".into(),
                wrong: true,
            }
        };
        let mut asked = Self {
            clip,
            library,
            quality: chosen.0,
            replace: chosen.1,
            muted,
            game,
            stage,
            stop: Stop::default(),
            guesses: [Guess::Unknown; 3],
            reckoning: Default::default(),
            keys,
            _work: Task::ready(()),
            _reckoned: Vec::new(),
            // The window closed with the work under way, or with a sample being made.
            _released: cx.on_release(|this: &mut Self, _| {
                this.stop.stop();
                this.stop_reckoning();
            }),
        };
        asked.reckon(cx);
        asked
    }

    /// Reckons what each quality would bring the clip to, all three together: a sample
    /// of the clip compressed, a few seconds' work each. Not while a game is being
    /// played, which the graphics card is then left to: the box says no size to come
    /// until the game is closed.
    fn reckon(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking || self.game.is_some() {
            return;
        }
        self.guesses = [Guess::Reckoning; 3];
        self.reckoning = Default::default();
        self._reckoned = (0..QUALITIES.len())
            .map(|at| {
                let (path, stop) = (self.clip.path.clone(), self.reckoning[at].clone());
                let guess =
                    cx.background_spawn(
                        async move { compress::estimate(&path, QUALITIES[at], &stop) },
                    );
                cx.spawn(async move |this, cx| {
                    let guess = guess.await;
                    let _ = this.update(cx, |this, cx| {
                        this.guesses[at] = guess.map_or(Guess::Unknown, Guess::About);
                        cx.notify();
                    });
                })
            })
            .collect();
    }

    /// What is picked: the next box opens on it.
    pub fn chosen(&self) -> (Quality, bool) {
        (self.quality, self.replace)
    }

    /// The clip the box is for.
    pub fn clip(&self) -> &Path {
        &self.clip.path
    }

    /// Whether the clip is being written now.
    pub fn working(&self) -> bool {
        matches!(self.stage, Stage::Working(_))
    }

    /// Whether Compress has been pressed and it is not over: the clip is being written,
    /// or waits for a game to be closed. It goes on with the box closed.
    pub fn under_way(&self) -> bool {
        matches!(self.stage, Stage::Waiting | Stage::Working(_))
    }

    /// Takes the keyboard, as the box comes up.
    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    /// No more samples are compressed: the encoder is the work's, or nobody's.
    fn stop_reckoning(&self) {
        for stop in &self.reckoning {
            stop.stop();
        }
    }

    /// About what the clip would come to at the quality picked.
    fn guess(&self) -> Guess {
        QUALITIES
            .iter()
            .position(|quality| *quality == self.quality)
            .map_or(Guess::Unknown, |at| self.guesses[at])
    }

    /// Says which game is being played now, or that none is. Work that waited for the
    /// game to be closed starts.
    pub fn played(&mut self, game: Option<SharedString>, cx: &mut Context<Self>) {
        if game == self.game {
            return;
        }
        self.game = game;
        if self.game.is_none() {
            match self.stage {
                Stage::Waiting => self.start(cx),
                // The size to come can be reckoned now, if it was not before.
                Stage::Asking if self.guesses == [Guess::Unknown; 3] => self.reckon(cx),
                _ => {}
            }
        }
        cx.notify();
    }

    /// Compress was pressed: the work starts, or waits for the game to be closed.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking {
            return;
        }
        self.stop_reckoning();
        cx.emit(Event::Asked);
        if self.game.is_some() {
            self.stage = Stage::Waiting;
            cx.notify();
        } else {
            self.start(cx);
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.stage = Stage::Working(0.);
        let replace = self.replace;
        cx.emit(Event::Began { replace });
        let (clip, library, stop) = (self.clip.clone(), self.library.clone(), self.stop.clone());
        let asked = Asked {
            quality: self.quality,
            replace,
            muted: self.muted,
        };
        let (said, mut heard) = mpsc::unbounded::<f32>();
        let work = cx.background_spawn(async move {
            compress::compress(&clip.path, &clip.game, &library, asked, &stop, |done| {
                let _ = said.unbounded_send(done);
            })
        });
        self._work = cx.spawn(async move |this, cx| {
            // Ends when the work does: what it says with is dropped with it.
            while let Some(done) = heard.next().await {
                let shown = this.update(cx, |this, cx| {
                    if this.working() {
                        this.stage = Stage::Working(done);
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
            let ended = work.await;
            let _ = this.update(cx, |this, cx| this.ended(replace, ended, cx));
        });
        cx.notify();
    }

    fn ended(&mut self, replace: bool, ended: Result<Done, Failed>, cx: &mut Context<Self>) {
        let written = ended.as_ref().ok().cloned();
        cx.emit(Event::Ended {
            let_go: replace,
            muted: self.muted,
            written,
        });
        self.stage = match ended {
            Ok(done) => Stage::Done {
                was: done.was,
                is: done.is,
            },
            // Stopped by Cancel: there is nothing to say, and the box goes.
            Err(Failed::Stopped) => {
                self.stage = Stage::Asking;
                cx.emit(Event::Closed);
                return;
            }
            Err(Failed::NoSmaller) => Stage::Failed {
                why: "This clip is already about as small as this would make it, so it was \
                      left as it is."
                    .into(),
                wrong: false,
            },
            Err(e) => Stage::Failed {
                why: format!("The clip was not compressed: {e}").into(),
                wrong: true,
            },
        };
        cx.notify();
    }

    /// Cancel: it is called off. Work under way is stopped, and the box goes when that
    /// has ended and what it had written is gone.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        match self.stage {
            Stage::Working(_) => self.stop.stop(),
            // Nothing had begun: the clip is only let go of again.
            Stage::Waiting => {
                self.stage = Stage::Asking;
                cx.emit(Event::Ended {
                    let_go: false,
                    muted: self.muted,
                    written: None,
                });
                cx.emit(Event::Closed);
            }
            _ => cx.emit(Event::Closed),
        }
    }

    /// The clip's size now and what compressing brings it to, large, at the head of the
    /// box: reckoned for the quality picked until it is done, then what it came to.
    fn sizes(&self) -> impl IntoElement {
        let now = self.clip.size;
        // The words, their colour, what is written under them, and how much smaller.
        let after = match (&self.stage, self.guess()) {
            (Stage::Failed { .. }, _) => None,
            (Stage::Done { was, is }, _) => Some((
                format::size(*is),
                theme::smaller(),
                "Compressed",
                Some(smaller(*was, *is)),
            )),
            // Compress pressed before a size was reckoned: none is, and the size now
            // stands alone until the clip is done.
            (Stage::Waiting | Stage::Working(_), Guess::Reckoning | Guess::Unknown) => None,
            (_, Guess::Reckoning) => Some(("...".to_owned(), theme::faint(), "Estimating", None)),
            (_, Guess::Unknown) => Some(("?".to_owned(), theme::faint(), "No estimate", None)),
            (_, Guess::About(is)) if compress::worth_it(now, is) => Some((
                format!("\u{2248} {}", format::size(is)),
                theme::smaller(),
                "Estimated",
                Some(smaller(now, is)),
            )),
            // It would come out no smaller, and be left as it is.
            (_, Guess::About(is)) => Some((
                format!("\u{2248} {}", format::size(is)),
                theme::muted(),
                "No smaller",
                None,
            )),
        };
        let was = match self.stage {
            Stage::Done { was, .. } => was,
            _ => now,
        };
        div()
            .p_4()
            .flex()
            .items_center()
            .gap_4()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(theme::raised())
            .child(figure(format::size(was), theme::text(), "Now"))
            .when_some(after, |sizes, (words, colour, under, saved)| {
                sizes
                    .child(div().text_xl().text_color(theme::faint()).child("\u{2192}"))
                    .child(figure(words, colour, under))
                    .child(div().flex_1())
                    .when_some(saved, |sizes, saved| {
                        sizes.child(
                            div()
                                .flex_none()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(Rgba {
                                    a: 0.14,
                                    ..theme::smaller()
                                })
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::smaller())
                                .child(format!("{saved}% smaller")),
                        )
                    })
            })
    }

    /// The lines under the sizes while the box asks.
    fn asking(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let replace = self.replace;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                group("Quality").child(div().flex().flex_wrap().gap_2().children(
                    QUALITIES.into_iter().map(|quality| {
                        choice(quality.label(), quality.label(), quality == self.quality).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.quality = quality;
                                cx.notify();
                            }),
                        )
                    }),
                )),
            )
            .child(
                group("Save as").child(
                    div()
                        .flex()
                        .gap_2()
                        .child(choice("replace", "Replace", replace).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.replace = true;
                                cx.notify();
                            },
                        )))
                        .child(choice("copy", "Copy", !replace).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.replace = false;
                                cx.notify();
                            },
                        ))),
                ),
            )
            .when_some(self.game.clone(), |asking, game| {
                asking.child(note(format!(
                    "{game} is being played. Compressing starts when it is closed."
                )))
            })
            .child(
                buttons()
                    .child(
                        button("cancel", "Cancel", false)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        button("compress", "Compress", true)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    ),
            )
    }

    /// The lines while the work waits for the game to be closed.
    fn waiting(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let game = self.game.clone().unwrap_or_else(|| "the game".into());
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_sm()
                    .child(format!("Waiting for {game} to be closed.")),
            )
            .child(note(
                "Compressing now would take the processor and the graphics card from it.",
            ))
            .child(
                buttons()
                    .child(
                        button("cancel", "Cancel", false)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        button("now", "Start now", false)
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    ),
            )
    }

    /// The lines while the clip is being written.
    fn at_work(&self, done: f32, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .rounded_full()
                            .bg(theme::hover())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(done.clamp(0., 1.)))
                                    .rounded_full()
                                    .bg(theme::accent()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(40.))
                            .flex_none()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(percent(done)),
                    ),
            )
            .child(
                buttons().child(
                    button("cancel", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                ),
            )
    }

    /// The lines once it is over: why nothing came of it, if nothing did. What came of
    /// it is in the sizes above.
    fn over(&self, said: Option<(SharedString, Rgba)>, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .when_some(said, |over, (said, colour)| {
                over.child(div().text_sm().text_color(colour).child(said))
            })
            .child(
                buttons().child(
                    button("close", "Close", true)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Event::Closed))),
                ),
            )
    }
}

/// How much smaller `is` is than `was`, to the nearest whole per cent.
fn smaller(was: u64, is: u64) -> u64 {
    (was.saturating_sub(is) * 100 + was / 2)
        .checked_div(was)
        .unwrap_or(0)
}

/// A size written large, with a word under it saying which size it is.
fn figure(size: String, colour: Rgba, under: &'static str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap_0p5()
        .child(
            div()
                .text_2xl()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colour)
                .child(size),
        )
        .child(div().text_xs().text_color(theme::muted()).child(under))
}

/// How far along the work is, as the box writes it.
fn percent(done: f32) -> String {
    format!("{}%", (done.clamp(0., 1.) * 100.).floor() as u32)
}

/// A named set of lines in the box.
fn group(name: &'static str) -> gpui::Div {
    div().flex().flex_col().gap_2().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::muted())
            .child(name),
    )
}

/// A line of small, dim words.
fn note(words: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_xs()
        .text_color(theme::muted())
        .child(words.into())
}

/// The box's buttons, at its right.
fn buttons() -> gpui::Div {
    div().flex().justify_end().gap_2()
}

impl Render for Compressing {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name: SharedString = self
            .clip
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
            .into();
        let lines = match self.stage.clone() {
            Stage::Asking => self.asking(cx).into_any_element(),
            Stage::Waiting => self.waiting(cx).into_any_element(),
            Stage::Working(done) => self.at_work(done, cx).into_any_element(),
            Stage::Done { .. } => self.over(None, cx).into_any_element(),
            Stage::Failed { why, wrong } => {
                let colour = if wrong {
                    theme::problem()
                } else {
                    theme::text()
                };
                self.over(Some((why, colour)), cx).into_any_element()
            }
        };
        // Everything under the box is dimmed and out of the mouse's reach.
        div()
            .id("compressing")
            .occlude()
            .track_focus(&self.keys)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match (event.keystroke.key.as_str(), &this.stage) {
                    ("enter", Stage::Asking) => this.confirm(cx),
                    // The box goes, and work under way goes on: only Cancel stops it.
                    ("escape", _) | ("enter", Stage::Done { .. } | Stage::Failed { .. }) => {
                        cx.emit(Event::Closed);
                    }
                    _ => {}
                }
            }))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(Rgba {
                a: 0.6,
                ..theme::background()
            })
            .child(
                div()
                    .w(px(WIDTH))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .shadow_lg()
                    // A press anywhere else in the window closes the box, and work under
                    // way goes on without it.
                    .on_mouse_down_out(
                        cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(Event::Closed)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Compress clip"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .truncate()
                                    .child(name),
                            ),
                    )
                    .child(self.sizes())
                    .child(lines),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_box_says_how_much_smaller_the_clip_is() {
        let megabytes = |n: u64| n * 1024 * 1024;
        assert_eq!(smaller(megabytes(400), megabytes(100)), 75);
        // To the nearest whole per cent, and nothing odd of a clip of no size or of one
        // that came out bigger.
        assert_eq!(smaller(1000, 334), 67);
        assert_eq!(smaller(0, 0), 0);
        assert_eq!(smaller(100, 130), 0);
    }

    #[test]
    fn the_bar_never_says_it_is_done_before_it_is() {
        assert_eq!(percent(0.), "0%");
        assert_eq!(percent(0.5), "50%");
        assert_eq!(percent(0.999), "99%");
        assert_eq!(percent(1.), "100%");
        assert_eq!(percent(1.7), "100%");
        assert_eq!(percent(-0.2), "0%");
    }
}
