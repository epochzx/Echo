//! The box that asks how a clip is to be compressed, shows the work going on, and says
//! what came of it. It lies over the clips or the player until it is closed; the window's
//! root owns it, since the work outlasts either screen and goes on with the box closed.

use std::path::Path;

use echo_core::library::{ClipFile, Library};
use echo_core::mp4::Muted;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::stream::FuturesUnordered;
use gpui::{
    Context, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, MouseDownEvent, Rgba,
    SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px, relative,
};

use crate::compress::{self, Asked, Done, Failed, Progress, QUALITIES, Quality, Stop};
use crate::player::{self, Player};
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
    /// The player the box stands over, whose picture it cuts a hole in.
    under: Option<WeakEntity<Player>>,
    _work: Task<()>,
    _reckoned: Task<()>,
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
                why: "Compressing needs ffmpeg.exe, beside Echo or installed on this PC.".into(),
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
            under: None,
            _work: Task::ready(()),
            _reckoned: Task::ready(()),
            // The window closed with the work under way, or with a sample being made.
            _released: cx.on_release(|this: &mut Self, _| {
                this.stop.stop();
                this.stop_reckoning();
            }),
        };
        asked.reckon(cx);
        asked
    }

    /// Says which player the box stands over, if one shows.
    pub fn stands_over(&mut self, player: Option<WeakEntity<Player>>) {
        self.under = player;
    }

    /// Reckons what each quality would bring the clip to: a sample of the clip
    /// compressed, a few seconds' work each. The quality picked goes first and alone,
    /// then the others together, each shown as it lands: samples made at once share the
    /// graphics card's encoder and all land late together. Not while a game is being
    /// played, which the graphics card is then left to: the box says no size to come
    /// until the game is closed.
    fn reckon(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking || self.game.is_some() {
            return;
        }
        self.guesses = [Guess::Reckoning; 3];
        self.reckoning = Default::default();
        let (first, rest) = reckoned_in_turn(self.quality);
        let first_guess = self.sample(first, cx);
        self._reckoned = cx.spawn(async move |this, cx| {
            let guess = first_guess.await;
            let Ok(rest) = this.update(cx, |this, cx| {
                this.reckoned(first, guess, cx);
                rest.map(|at| (at, this.sample(at, cx)))
            }) else {
                return;
            };
            let mut landing: FuturesUnordered<_> = rest
                .into_iter()
                .map(|(at, guess)| async move { (at, guess.await) })
                .collect();
            while let Some((at, guess)) = landing.next().await {
                if this
                    .update(cx, |this, cx| this.reckoned(at, guess, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
    }

    /// Compresses a sample for the quality at `at` in `QUALITIES`, off the window's
    /// thread.
    fn sample(&self, at: usize, cx: &mut Context<Self>) -> Task<Option<u64>> {
        let (path, stop) = (self.clip.path.clone(), self.reckoning[at].clone());
        cx.background_spawn(async move { compress::estimate(&path, QUALITIES[at], &stop) })
    }

    /// What the quality at `at` in `QUALITIES` was reckoned to bring the clip to.
    fn reckoned(&mut self, at: usize, guess: Option<u64>, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking {
            return;
        }
        self.guesses[at] = guess.map_or(Guess::Unknown, Guess::About);
        cx.notify();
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
    fn stop_reckoning(&mut self) {
        self._reckoned = Task::ready(());
        for stop in &self.reckoning {
            stop.stop();
        }
    }

    /// The place of the quality picked in `QUALITIES`.
    fn picked_at(&self) -> Option<usize> {
        QUALITIES
            .iter()
            .position(|quality| *quality == self.quality)
    }

    /// About what the clip would come to at the quality picked.
    fn guess(&self) -> Guess {
        self.picked_at()
            .map_or(Guess::Unknown, |at| self.guesses[at])
    }

    fn set_guess(&mut self, guess: Guess) {
        if let Some(at) = self.picked_at() {
            self.guesses[at] = guess;
        }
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
        // Where no sample finished before Compress was pressed, the first estimate will
        // come from the compression's own progress.
        if !matches!(self.guess(), Guess::About(_)) {
            self.set_guess(Guess::Reckoning);
        }
        let replace = self.replace;
        cx.emit(Event::Began { replace });
        let (clip, library, stop) = (self.clip.clone(), self.library.clone(), self.stop.clone());
        let asked = Asked {
            quality: self.quality,
            replace,
            muted: self.muted,
        };
        let (said, mut heard) = mpsc::unbounded::<Progress>();
        let work = cx.background_spawn(async move {
            compress::compress(&clip.path, &clip.game, &library, asked, &stop, |step| {
                let _ = said.unbounded_send(step);
            })
        });
        self._work = cx.spawn(async move |this, cx| {
            // Ends when the work does: what it says with is dropped with it.
            while let Some(step) = heard.next().await {
                let shown = this.update(cx, |this, cx| this.step(step, cx));
                if shown.is_err() {
                    return;
                }
            }
            let ended = work.await;
            let _ = this.update(cx, |this, cx| this.ended(replace, ended, cx));
        });
        cx.notify();
    }

    fn step(&mut self, step: Progress, cx: &mut Context<Self>) {
        if !self.working() {
            return;
        }
        self.stage = Stage::Working(step.done);
        let next = keep_first_guess(self.guess(), step.estimate);
        self.set_guess(next);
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
        // The words, their colour and what is written under them.
        let after = after_figure(&self.stage, self.guess(), now);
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
            .when_some(after, |sizes, (words, colour, under)| {
                sizes
                    .child(div().text_xl().text_color(theme::faint()).child("\u{2192}"))
                    .child(figure(words, colour, under))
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

/// Keeps an estimate already known, or locks in the first one reckoned from the work.
fn keep_first_guess(current: Guess, live: Option<u64>) -> Guess {
    match (current, live) {
        (Guess::About(kept), _) => Guess::About(kept),
        (_, Some(first)) => Guess::About(first),
        (current, None) => current,
    }
}

/// The size shown after the arrow, its colour and its label under it.
fn after_figure(stage: &Stage, guess: Guess, now: u64) -> Option<(String, Rgba, &'static str)> {
    match (stage, guess) {
        (Stage::Failed { .. }, _) => None,
        (Stage::Done { is, .. }, _) => Some((format::size(*is), theme::smaller(), "Compressed")),
        // Waiting for a game to be closed with no sample done: nothing is estimated while
        // the game holds the graphics card.
        (Stage::Waiting, Guess::Reckoning | Guess::Unknown) => None,
        (_, Guess::Reckoning) => Some(("...".to_owned(), theme::faint(), "Estimating")),
        (_, Guess::Unknown) => Some(("?".to_owned(), theme::faint(), "No estimate")),
        (_, Guess::About(is)) if compress::worth_it(now, is) => {
            Some((format::size(is), theme::smaller(), "Estimated"))
        }
        // It would come out no smaller, and be left as it is.
        (_, Guess::About(is)) => Some((format::size(is), theme::muted(), "No smaller")),
    }
}

/// The order the qualities are reckoned in, as places in `QUALITIES`: the one picked
/// first, then the other two together.
fn reckoned_in_turn(picked: Quality) -> (usize, [usize; 2]) {
    let first = QUALITIES
        .iter()
        .position(|quality| *quality == picked)
        .unwrap_or(0);
    let mut rest = (0..QUALITIES.len()).filter(|at| *at != first);
    (first, [rest.next().unwrap_or(0), rest.next().unwrap_or(0)])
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
                    .relative()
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
                    .child(lines)
                    // The clip's picture shows around the box, not through it.
                    .child(player::box_hole(self.under.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_quality_picked_is_reckoned_first_and_the_others_after() {
        assert_eq!(reckoned_in_turn(Quality::Same), (0, [1, 2]));
        assert_eq!(reckoned_in_turn(Quality::Smaller), (1, [0, 2]));
        assert_eq!(reckoned_in_turn(Quality::Smallest), (2, [0, 1]));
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

    #[test]
    fn the_first_live_estimate_is_kept_and_later_ones_never_replace_it() {
        let mut guess = Guess::Reckoning;
        guess = keep_first_guess(guess, None);
        assert_eq!(guess, Guess::Reckoning);
        guess = keep_first_guess(guess, Some(60_000_000));
        assert_eq!(guess, Guess::About(60_000_000));
        // Later progress reports do not shift the shown number.
        guess = keep_first_guess(guess, Some(45_000_000));
        assert_eq!(guess, Guess::About(60_000_000));
        guess = keep_first_guess(guess, None);
        assert_eq!(guess, Guess::About(60_000_000));
    }

    #[test]
    fn working_shows_estimating_until_the_first_live_estimate_lands() {
        let now = 187_700_000;
        let estimating = after_figure(&Stage::Working(0.02), Guess::Reckoning, now);
        assert_eq!(
            estimating.as_ref().map(|(w, _, u)| (w.as_str(), *u)),
            Some(("...", "Estimating"))
        );
        let estimated = after_figure(&Stage::Working(0.1), Guess::About(60_000_000), now);
        assert_eq!(
            estimated.as_ref().map(|(w, _, u)| (w.as_str(), *u)),
            Some(("60.0 MB", "Estimated"))
        );
        // Waiting for a game to close with no sample yet still hides the estimate.
        assert!(after_figure(&Stage::Waiting, Guess::Unknown, now).is_none());
        assert!(after_figure(&Stage::Waiting, Guess::Reckoning, now).is_none());
    }
}
