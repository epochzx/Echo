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
use crate::widgets::{box_frame, box_title, button, choice};
use crate::{format, theme};

const WIDTH: f32 = 560.;
const WARNING_WIDTH: f32 = 420.;

pub enum Event {
    // clip claimed until ended
    Asked,
    // release clip handle before end when replacing
    Began {
        replace: bool,
    },
    // let_go is true if work started with replace
    Ended {
        let_go: bool,
        muted: Option<Muted>,
        written: Option<Done>,
    },
    // dismiss modal without stopping active work
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Guess {
    Reckoning,
    About(u64),
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    // shown when game running, skips estimating until confirmed
    Warning,
    Asking,
    // 0 to 1
    Working(f32),
    Done { was: u64, is: u64 },
    // wrong is false when clip is already small enough
    Failed { why: SharedString, wrong: bool },
}

pub struct Compressing {
    clip: ClipFile,
    library: Library,
    quality: Quality,
    replace: bool,
    // override clip mutes with player state
    muted: Option<Muted>,
    stage: Stage,
    stop: Stop,
    // matches qualities order
    guesses: [Guess; 3],
    reckoning: [Stop; 3],
    // traps keyboard while open
    keys: FocusHandle,
    // player behind modal for video cutout
    under: Option<WeakEntity<Player>>,
    _work: Task<()>,
    _reckoned: Task<()>,
    _released: Subscription,
}

impl EventEmitter<Event> for Compressing {}

impl Compressing {
    pub fn new(
        clip: ClipFile,
        library: Library,
        chosen: (Quality, bool),
        muted: Option<Muted>,
        playing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let keys = cx.focus_handle();
        window.focus(&keys, cx);
        let stage = opens_on(compress::program().is_some(), playing);
        let mut asked = Self {
            clip,
            library,
            quality: chosen.0,
            replace: chosen.1,
            muted,
            stage,
            stop: Stop::default(),
            guesses: [Guess::Unknown; 3],
            reckoning: Default::default(),
            keys,
            under: None,
            _work: Task::ready(()),
            _reckoned: Task::ready(()),
            // stop ffmpeg on entity drop
            _released: cx.on_release(|this: &mut Self, _| {
                this.stop.stop();
                this.stop_reckoning();
            }),
        };
        asked.reckon(cx);
        asked
    }

    pub fn stands_over(&mut self, player: Option<WeakEntity<Player>>) {
        self.under = player;
    }

    // estimate selected quality alone first so hardware encoder is not contended
    fn reckon(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking {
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

    fn sample(&self, at: usize, cx: &mut Context<Self>) -> Task<Option<u64>> {
        let (path, stop) = (self.clip.path.clone(), self.reckoning[at].clone());
        cx.background_spawn(async move { compress::estimate(&path, QUALITIES[at], &stop) })
    }

    fn reckoned(&mut self, at: usize, guess: Option<u64>, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking {
            return;
        }
        self.guesses[at] = guess.map_or(Guess::Unknown, Guess::About);
        cx.notify();
    }

    pub fn chosen(&self) -> (Quality, bool) {
        (self.quality, self.replace)
    }

    pub fn clip(&self) -> &Path {
        &self.clip.path
    }

    pub fn working(&self) -> bool {
        matches!(self.stage, Stage::Working(_))
    }

    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    fn stop_reckoning(&mut self) {
        self._reckoned = Task::ready(());
        for stop in &self.reckoning {
            stop.stop();
        }
    }

    fn picked_at(&self) -> Option<usize> {
        QUALITIES
            .iter()
            .position(|quality| *quality == self.quality)
    }

    fn guess(&self) -> Guess {
        self.picked_at()
            .map_or(Guess::Unknown, |at| self.guesses[at])
    }

    fn set_guess(&mut self, guess: Guess) {
        if let Some(at) = self.picked_at() {
            self.guesses[at] = guess;
        }
    }

    fn go_on(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Warning {
            return;
        }
        self.stage = Stage::Asking;
        self.reckon(cx);
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.stage != Stage::Asking {
            return;
        }
        self.stop_reckoning();
        cx.emit(Event::Asked);
        self.stage = Stage::Working(0.);
        // fall back to live progress estimate if sample did not finish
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

    // stops active work and waits for cleanup before closing
    fn cancel(&mut self, cx: &mut Context<Self>) {
        match self.stage {
            Stage::Working(_) => self.stop.stop(),
            _ => cx.emit(Event::Closed),
        }
    }

    fn sizes(&self) -> impl IntoElement {
        let now = self.clip.size;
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

    fn warning(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_sm().text_color(theme::muted()).child(
                "Compression uses your GPU and CPU which may negatively affect performance \
                 in your game. Do you still wish to continue?",
            ))
            .child(
                buttons()
                    .child(
                        button("cancel", "Cancel", false)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        button("continue", "Continue", true)
                            .on_click(cx.listener(|this, _, _, cx| this.go_on(cx))),
                    ),
            )
    }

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

fn opens_on(program: bool, playing: bool) -> Stage {
    match (program, playing) {
        (false, _) => Stage::Failed {
            why: "Compressing needs ffmpeg.exe, beside Echo or installed on this PC.".into(),
            wrong: true,
        },
        (true, true) => Stage::Warning,
        (true, false) => Stage::Asking,
    }
}

// lock in first estimate and ignore later updates
fn keep_first_guess(current: Guess, live: Option<u64>) -> Guess {
    match (current, live) {
        (Guess::About(kept), _) => Guess::About(kept),
        (_, Some(first)) => Guess::About(first),
        (current, None) => current,
    }
}

fn after_figure(stage: &Stage, guess: Guess, now: u64) -> Option<(String, Rgba, &'static str)> {
    match (stage, guess) {
        (Stage::Failed { .. }, _) => None,
        (Stage::Done { is, .. }, _) => Some((format::size(*is), theme::smaller(), "Compressed")),
        (_, Guess::Reckoning) => Some(("...".to_owned(), theme::faint(), "Estimating")),
        (_, Guess::Unknown) => Some(("?".to_owned(), theme::faint(), "No estimate")),
        (_, Guess::About(is)) if compress::worth_it(now, is) => {
            Some((format::size(is), theme::smaller(), "Estimated"))
        }
        (_, Guess::About(is)) => Some((format::size(is), theme::muted(), "No smaller")),
    }
}

fn reckoned_in_turn(picked: Quality) -> (usize, [usize; 2]) {
    let first = QUALITIES
        .iter()
        .position(|quality| *quality == picked)
        .unwrap_or(0);
    let mut rest = (0..QUALITIES.len()).filter(|at| *at != first);
    (first, [rest.next().unwrap_or(0), rest.next().unwrap_or(0)])
}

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

fn percent(done: f32) -> String {
    format!("{}%", (done.clamp(0., 1.) * 100.).floor() as u32)
}

fn group(name: &'static str) -> gpui::Div {
    div().flex().flex_col().gap_2().child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::muted())
            .child(name),
    )
}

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
        let warning = self.stage == Stage::Warning;
        let lines = match self.stage.clone() {
            Stage::Warning => self.warning(cx).into_any_element(),
            Stage::Asking => self.asking(cx).into_any_element(),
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
        div()
            .id("compressing")
            .occlude()
            .track_focus(&self.keys)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match (event.keystroke.key.as_str(), &this.stage) {
                    // ignore held enter so warning does not immediately confirm
                    ("enter", _) if event.is_held => {}
                    ("enter", Stage::Warning) => this.go_on(cx),
                    ("enter", Stage::Asking) => this.confirm(cx),
                    // close modal only, cancel button stops work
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
                box_frame(if warning { WARNING_WIDTH } else { WIDTH })
                    .relative()
                    // click outside dismisses modal without stopping work
                    .on_mouse_down_out(
                        cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(Event::Closed)),
                    )
                    .map(|frame| {
                        if warning {
                            return frame.child(box_title("A game is currently open"));
                        }
                        frame
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(box_title("Compress clip"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::muted())
                                            .truncate()
                                            .child(name),
                                    ),
                            )
                            .child(self.sizes())
                    })
                    .child(lines)
                    // cut hole in player video overlay behind modal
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
    }

    #[test]
    fn an_open_game_is_warned_of_first_unless_there_is_nothing_to_compress_with() {
        assert_eq!(opens_on(true, true), Stage::Warning);
        assert_eq!(opens_on(true, false), Stage::Asking);
        for playing in [true, false] {
            assert!(matches!(
                opens_on(false, playing),
                Stage::Failed { wrong: true, .. }
            ));
        }
    }
}
