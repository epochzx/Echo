//! The settings screen. Every change is written to the settings file as it is made, and a
//! running recorder is told to read the file again.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    Bounds, Context, EventEmitter, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, PathPromptOptions, Pixels, SharedString, Window, canvas, deferred, div,
    prelude::*, px,
};
use replay_core::config::{ClipTarget, Codec, Config, PcAudio};
use replay_core::displays::{self, Display};
use replay_core::hotkey::Hotkey;

use crate::widgets::{button, choice, icon, key_cap, toggle};
use crate::{format, link, theme};

const CLIP_LENGTHS: [u32; 4] = [15, 30, 60, 120];
/// Lines in the picture.
const RESOLUTIONS: [u32; 2] = [1080, 1440];
/// The frame rates and codecs the recorder has been run with.
const FRAME_RATES: [u32; 2] = [30, 60];
const CODECS: [Codec; 2] = [Codec::H264, Codec::H265];
const PC_AUDIO: [PcAudio; 3] = [PcAudio::All, PcAudio::Game, PcAudio::Off];
const CLIP_TARGETS: [ClipTarget; 3] = [ClipTarget::Game, ClipTarget::Hybrid, ClipTarget::Desktop];
/// Megabits per second: the slider's ends and the steps between them.
const BITRATE_LEAST: u32 = 10;
const BITRATE_MOST: u32 = 100;
const BITRATE_STEP: u32 = 10;
const MIC_LEVEL_MOST: u32 = 100;
const SLIDER_WIDTH: f32 = 220.;
const SLIDER_KNOB: f32 = 14.;
const PAGE_WIDTH: f32 = 820.;
const MONITOR_LIST_WIDTH: f32 = 220.;
/// Windows' icon for a list that drops down.
const CHEVRON_DOWN: &str = "\u{e70d}";
/// Set to `monitors` to open the settings with the monitor list dropped down, for looking
/// at it without a click.
pub const SHOW: &str = "REPLAY_SHOW";

/// The settings that are set by dragging.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Bitrate,
    Mic,
}

pub struct Settings {
    path: PathBuf,
    /// The settings as the file has them.
    saved: Config,
    /// Why the file could not be read. Nothing is saved over a file like that.
    unreadable: Option<SharedString>,
    /// The settings as the screen has them. The same as `saved` but while a slider is
    /// being dragged, or when the file could not be written.
    draft: Config,
    /// Waiting for the key that becomes the clip hotkey.
    capturing: bool,
    keys: FocusHandle,
    /// Where each slider is on screen, for turning a mouse position into a value.
    sliders: [Rc<Cell<Bounds<Pixels>>>; 2],
    /// The slider being dragged. Its setting is saved when it is let go.
    sliding: Option<Slider>,
    /// The displays connected when the monitor list was last opened.
    displays: Vec<Display>,
    choosing_monitor: bool,
    /// Where the button that opens the monitor list is, so a click on it is not also taken
    /// as a click away from the list.
    monitor_button: Rc<Cell<Bounds<Pixels>>>,
    /// Why the last change was not saved.
    problem: Option<SharedString>,
}

/// The settings file was written.
pub struct Saved(pub Config);

impl EventEmitter<Saved> for Settings {}

impl Settings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let path = Config::path();
        let (saved, unreadable) = match Config::load(&path) {
            Ok(config) => (config, None),
            Err(e) => (Config::default(), Some(e.to_string().into())),
        };
        Self {
            path,
            draft: saved.clone(),
            saved,
            unreadable,
            capturing: false,
            keys: cx.focus_handle(),
            sliders: Default::default(),
            sliding: None,
            displays: displays::connected(),
            choosing_monitor: std::env::var(SHOW).is_ok_and(|show| show == "monitors"),
            monitor_button: Rc::default(),
            problem: None,
        }
    }

    /// The settings as the file has them.
    pub fn saved(&self) -> &Config {
        &self.saved
    }

    /// Makes a change and saves it, unless it comes from a slider still being dragged:
    /// that is saved once, when the slider is let go.
    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Config)) {
        change(&mut self.draft);
        if self.sliding.is_none() {
            self.save(cx);
        }
        cx.notify();
    }

    /// Writes the settings to the file if they differ from it, and has a running recorder
    /// read them. A file that could not be read is never written over.
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.unreadable.is_some() || self.draft == self.saved {
            return;
        }
        match self.draft.save(&self.path) {
            Ok(()) => {
                self.saved = self.draft.clone();
                self.problem = None;
                cx.emit(Saved(self.saved.clone()));
                link::reload();
            }
            Err(e) => self.problem = Some(format!("That change was not saved: {e}").into()),
        }
        cx.notify();
    }

    /// A key pressed while waiting for the new hotkey. Escape gives up; a key the
    /// recorder cannot listen for is ignored, so the wait goes on.
    fn key_pressed(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.capturing {
            return;
        }
        cx.stop_propagation();
        let pressed = &event.keystroke;
        if pressed.key == "escape" {
            self.capturing = false;
            cx.notify();
            return;
        }
        let held = pressed.modifiers;
        if let Some(hotkey) = hotkey_from(
            held.control,
            held.alt,
            held.shift,
            held.platform,
            &pressed.key,
        ) {
            self.capturing = false;
            self.change(cx, |draft| draft.hotkeys.clip = hotkey);
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Keep clips here".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(folders))) = chosen.await
                && let Some(folder) = folders.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.change(cx, |draft| draft.library_dir = folder);
                });
            }
        })
        .detach();
    }

    /// Sets a slider's setting from where the mouse is along it.
    fn slide_to(&mut self, slider: Slider, x: Pixels, cx: &mut Context<Self>) {
        let along = fraction_at(f32::from(x - self.sliders[slider as usize].get().origin.x));
        match slider {
            Slider::Bitrate => {
                let bitrate = bitrate_at(along);
                if bitrate != self.draft.capture.bitrate_mbps {
                    self.change(cx, |draft| draft.capture.bitrate_mbps = bitrate);
                }
            }
            Slider::Mic => {
                let level = (along * MIC_LEVEL_MOST as f32).round() as u32;
                if level != self.draft.audio.mic_volume {
                    self.change(cx, |draft| draft.audio.mic_volume = level);
                }
            }
        }
    }

    /// A slider with its knob `along` the way from 0 to 1, and what it is set to beside it.
    fn slider(
        &self,
        slider: Slider,
        along: f32,
        value: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let along = along.clamp(0., 1.);
        let place = self.sliders[slider as usize].clone();
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id(("slider", slider as usize))
                    .relative()
                    .w(px(SLIDER_WIDTH))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.sliding = Some(slider);
                            this.slide_to(slider, event.position.x, cx);
                        }),
                    )
                    .child(
                        canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(theme::hover())
                            .child(
                                div()
                                    .h_full()
                                    .w(px(along * SLIDER_WIDTH))
                                    .rounded_full()
                                    .bg(theme::accent()),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(along * (SLIDER_WIDTH - SLIDER_KNOB)))
                            .size(px(SLIDER_KNOB))
                            .rounded_full()
                            .bg(theme::text()),
                    ),
            )
            .child(
                div()
                    .w(px(72.))
                    .text_sm()
                    .text_color(theme::muted())
                    .child(value),
            )
    }

    fn hotkey_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label: SharedString = if self.capturing {
            "Press a key\u{2026}".into()
        } else {
            self.draft.hotkeys.clip.to_string().into()
        };
        row(
            "Clip hotkey",
            "",
            div()
                .id("hotkey")
                .track_focus(&self.keys)
                .h(px(30.))
                .min_w(px(120.))
                .px_3()
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(if self.capturing {
                    theme::accent()
                } else {
                    theme::border()
                })
                .bg(theme::raised())
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.capturing = true;
                    window.focus(&this.keys, cx);
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    this.key_pressed(event, cx);
                }))
                .child(label),
        )
    }

    fn length_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.clip_seconds;
        // A length written into the file by hand is shown too, so it can be seen and kept.
        let mut lengths = CLIP_LENGTHS.to_vec();
        if !lengths.contains(&current) {
            lengths.push(current);
            lengths.sort_unstable();
        }
        row(
            "Clip length",
            "",
            div()
                .flex()
                .gap_2()
                .children(lengths.into_iter().map(|seconds| {
                    choice(
                        ("length", seconds as usize),
                        format::clip_length(seconds),
                        seconds == current,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(cx, |draft| draft.capture.clip_seconds = seconds);
                    }))
                })),
        )
    }

    fn target_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.target;
        row(
            "Clip target",
            "Hybrid lets you clip your desktop when a game isn't open, if a game is open it \
             only clips your game. Entire screen lets you clip your entire screen even when \
             no game is open",
            div()
                .flex()
                .gap_2()
                .children(CLIP_TARGETS.into_iter().enumerate().map(|(index, target)| {
                    choice(
                        ("target", index),
                        format::clip_target(target),
                        target == current,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(cx, |draft| draft.capture.target = target);
                    }))
                })),
        )
    }

    fn folder_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        row(
            "Clip folder",
            "Where clips will be saved",
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .max_w(px(360.))
                        .text_sm()
                        .text_color(theme::muted())
                        .truncate()
                        .child(self.draft.library_dir.display().to_string()),
                )
                .child(
                    button("folder", "Change", false)
                        .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
                ),
        )
    }

    fn resolution_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.height;
        let mut heights = RESOLUTIONS.to_vec();
        if !heights.contains(&current) {
            heights.push(current);
            heights.sort_unstable();
        }
        row(
            "Quality",
            "",
            div()
                .flex()
                .gap_2()
                .children(heights.into_iter().map(|height| {
                    choice(
                        ("height", height as usize),
                        format!("{height}p"),
                        height == current,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(cx, |draft| draft.capture.height = height);
                    }))
                })),
        )
    }

    fn frame_rate_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.fps;
        let mut rates = FRAME_RATES.to_vec();
        if !rates.contains(&current) {
            rates.push(current);
            rates.sort_unstable();
        }
        row(
            "Frame rate",
            "",
            div().flex().gap_2().children(rates.into_iter().map(|fps| {
                choice(("fps", fps as usize), fps.to_string(), fps == current).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.change(cx, |draft| draft.capture.fps = fps);
                    }),
                )
            })),
        )
    }

    fn quality_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // A bitrate written into the file by hand is shown as it is, with the knob at the
        // nearest end if it is off the slider.
        let current = self.draft.capture.bitrate_mbps;
        let along = current.clamp(BITRATE_LEAST, BITRATE_MOST) - BITRATE_LEAST;
        row(
            "Bitrate",
            "Higher looks better but makes file sizes bigger",
            self.slider(
                Slider::Bitrate,
                along as f32 / (BITRATE_MOST - BITRATE_LEAST) as f32,
                format!("{current} Mbps"),
                cx,
            ),
        )
    }

    fn monitor_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let setting = self.draft.capture.monitor;
        let chosen = displays::chosen(&self.displays, setting).map(|display| display.number);
        let label = displays::chosen(&self.displays, setting)
            .map_or_else(|| "No monitor found".to_owned(), Display::label);
        let open = self.choosing_monitor;
        let place = self.monitor_button.clone();
        let button_place = self.monitor_button.clone();
        row(
            "Monitor",
            "What screen to clip or record",
            div()
                .relative()
                .child(
                    div()
                        .id("monitor")
                        .relative()
                        .h(px(30.))
                        .w(px(MONITOR_LIST_WIDTH))
                        .px_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .rounded_md()
                        .border_1()
                        .border_color(if open {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .bg(theme::raised())
                        .text_sm()
                        .cursor_pointer()
                        .hover(|style| style.bg(theme::hover()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.choosing_monitor = !this.choosing_monitor;
                            if this.choosing_monitor {
                                this.displays = displays::connected();
                            }
                            cx.notify();
                        }))
                        .child(
                            canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                                .absolute()
                                .size_full(),
                        )
                        .child(label)
                        .child(
                            icon(CHEVRON_DOWN)
                                .text_size(px(10.))
                                .text_color(theme::muted()),
                        ),
                )
                .when(open, |control| {
                    control.child(deferred(
                        div()
                            .id("monitors")
                            .occlude()
                            .absolute()
                            .top(px(34.))
                            .right_0()
                            .w(px(MONITOR_LIST_WIDTH))
                            .p_1()
                            .flex()
                            .flex_col()
                            .rounded_md()
                            .border_1()
                            .border_color(theme::border())
                            .bg(theme::raised())
                            .shadow_lg()
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &MouseDownEvent, _, cx| {
                                    // A click on the button closes the list itself.
                                    if !button_place.get().contains(&event.position) {
                                        this.choosing_monitor = false;
                                        cx.notify();
                                    }
                                },
                            ))
                            .children(self.displays.iter().map(|display| {
                                let number = display.number;
                                // The primary display is kept as "the primary one", so
                                // the setting follows it if Windows is told to use another.
                                let setting = if display.primary { 0 } else { number };
                                div()
                                    .id(("monitor-choice", number as usize))
                                    .h(px(30.))
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .rounded_sm()
                                    .text_sm()
                                    .text_color(if chosen == Some(number) {
                                        theme::text()
                                    } else {
                                        theme::muted()
                                    })
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme::hover()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.choosing_monitor = false;
                                        this.change(cx, |draft| draft.capture.monitor = setting);
                                    }))
                                    .child(display.label())
                            })),
                    ))
                }),
        )
    }

    fn codec_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.codec;
        row(
            "Codec",
            "H.265 provides the best quality. Only use H.264 if you have compatibility issues",
            div()
                .flex()
                .gap_2()
                .children(CODECS.into_iter().enumerate().map(|(index, codec)| {
                    choice(("codec", index), codec.to_string(), codec == current).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.change(cx, |draft| draft.capture.codec = codec);
                        }),
                    )
                })),
        )
    }

    fn pc_audio_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.audio.pc;
        row(
            "Record Audio",
            "",
            div()
                .flex()
                .gap_2()
                .children(PC_AUDIO.into_iter().enumerate().map(|(index, pc)| {
                    choice(("pc-audio", index), format::pc_audio(pc), pc == current).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.change(cx, |draft| draft.audio.pc = pc);
                        }),
                    )
                })),
        )
    }

    fn mic_level_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let level = self.draft.audio.mic_volume;
        row(
            "Microphone volume",
            "",
            self.slider(
                Slider::Mic,
                level as f32 / MIC_LEVEL_MOST as f32,
                format!("{level}%"),
                cx,
            ),
        )
    }
}

impl Render for Settings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let audio = self.draft.audio;
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(slider) = this.sliding {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.slide_to(slider, event.position.x, cx);
                    } else {
                        // Let go somewhere the window did not see.
                        this.sliding = None;
                        this.save(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.sliding.take().is_some() {
                        this.save(cx);
                    }
                }),
            )
            .child(
                div()
                    .id("settings")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .mx_auto()
                            .w_full()
                            .max_w(px(PAGE_WIDTH))
                            .p_6()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .when_some(self.unreadable.clone(), |page, problem| {
                                page.child(
                                div()
                                    .p_3()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(theme::problem())
                                    .text_sm()
                                    .child(format!(
                                        "The settings file could not be read, so nothing here can \
                                     be saved until it is fixed or removed. {problem}"
                                    )),
                            )
                            })
                            .when_some(self.problem.clone(), |page, problem| {
                                page.child(
                                    div()
                                        .p_3()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(theme::problem())
                                        .text_sm()
                                        .child(problem),
                                )
                            })
                            .child(
                                section("Clips")
                                    .child(self.hotkey_row(cx))
                                    .child(self.length_row(cx))
                                    .child(self.target_row(cx))
                                    .child(self.folder_row(cx)),
                            )
                            .child(
                                section("Video")
                                    .child(self.resolution_row(cx))
                                    .child(self.frame_rate_row(cx))
                                    .child(self.quality_row(cx))
                                    .child(self.codec_row(cx))
                                    .child(self.monitor_row(cx)),
                            )
                            .child(
                                section("Audio")
                                    .child(self.pc_audio_row(cx))
                                    .child(row(
                                        "Microphone",
                                        "",
                                        toggle("mic", audio.mic).on_click(cx.listener(
                                            |this, _, _, cx| {
                                                this.change(cx, |draft| {
                                                    draft.audio.mic = !draft.audio.mic
                                                });
                                            },
                                        )),
                                    ))
                                    .child(self.mic_level_row(cx)),
                            ),
                    ),
            )
    }
}

/// The hotkey a key press stands for, from the window's name for the key and the modifiers
/// held with it. `None` for a key the recorder has no name for, or a modifier on its own.
fn hotkey_from(ctrl: bool, alt: bool, shift: bool, win: bool, key: &str) -> Option<Hotkey> {
    let mut written = String::new();
    for (held, name) in [
        (ctrl, "Ctrl+"),
        (alt, "Alt+"),
        (shift, "Shift+"),
        (win, "Win+"),
    ] {
        if held {
            written.push_str(name);
        }
    }
    written.push_str(key);
    Hotkey::parse(&written).ok()
}

/// How far along a slider, from 0 to 1, a mouse this many pixels from its left edge is.
/// The knob's middle follows the mouse, so the ends are half a knob in from the slider's.
fn fraction_at(along: f32) -> f32 {
    ((along - SLIDER_KNOB / 2.) / (SLIDER_WIDTH - SLIDER_KNOB)).clamp(0., 1.)
}

/// The bitrate this far along its slider: one of the steps from least to most.
fn bitrate_at(along: f32) -> u32 {
    let steps = (BITRATE_MOST - BITRATE_LEAST) / BITRATE_STEP;
    BITRATE_LEAST + (along * steps as f32).round() as u32 * BITRATE_STEP
}

/// A titled block of settings.
fn section(title: &'static str) -> gpui::Div {
    div()
        .p_4()
        .flex()
        .flex_col()
        .gap_4()
        .rounded_lg()
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::muted())
                .child(title.to_uppercase()),
        )
}

/// One setting: what it is on the left, the control on the right. `about` is a line under
/// the name, left out when empty.
fn row(name: &'static str, about: &'static str, control: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().child(name))
                .when(!about.is_empty(), |text| {
                    text.child(div().text_xs().text_color(theme::muted()).child(about))
                }),
        )
        .child(div().flex_none().child(control))
}

/// Shown in the top bar beside the hotkey.
pub fn hotkey_cap(hotkey: Hotkey) -> impl IntoElement {
    key_cap(hotkey.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_press_becomes_the_hotkey_it_names() {
        let plain = hotkey_from(false, false, false, false, "f7").unwrap();
        assert_eq!(plain.to_string(), "F7");
        let held = hotkey_from(true, false, true, false, "c").unwrap();
        assert_eq!(held.to_string(), "Ctrl+Shift+C");
        assert_eq!(
            hotkey_from(false, true, false, false, "pageup")
                .unwrap()
                .to_string(),
            "Alt+PageUp"
        );
    }

    #[test]
    fn a_key_the_recorder_cannot_hear_is_no_hotkey() {
        assert!(hotkey_from(false, false, false, false, "backspace").is_none());
        assert!(hotkey_from(true, false, false, false, "control").is_none());
        assert!(hotkey_from(false, false, false, false, "").is_none());
    }

    #[test]
    fn a_slider_covers_the_whole_range() {
        assert_eq!(fraction_at(-50.), 0.);
        assert_eq!(fraction_at(SLIDER_KNOB / 2.), 0.);
        assert_eq!(fraction_at(SLIDER_WIDTH / 2.), 0.5);
        assert_eq!(fraction_at(SLIDER_WIDTH - SLIDER_KNOB / 2.), 1.);
        assert_eq!(fraction_at(SLIDER_WIDTH + 400.), 1.);
    }

    #[test]
    fn the_bitrate_slider_moves_in_steps_of_ten() {
        assert_eq!(bitrate_at(0.), 10);
        assert_eq!(bitrate_at(0.04), 10);
        assert_eq!(bitrate_at(0.07), 20);
        assert_eq!(bitrate_at(0.5), 60);
        assert_eq!(bitrate_at(1.), 100);
    }
}
