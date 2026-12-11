//! The settings screen. It edits a copy of the settings file; Save writes the file and
//! tells a running recorder to read it again.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    Bounds, Context, EventEmitter, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, PathPromptOptions, Pixels, SharedString, Window, canvas, div, prelude::*, px,
};
use replay_core::config::{ClipTarget, Codec, Config, PcAudio};
use replay_core::hotkey::Hotkey;

use crate::widgets::{button, choice, idle_button, key_cap, toggle};
use crate::{format, link, theme};

const CLIP_LENGTHS: [u32; 4] = [15, 30, 60, 120];
/// Lines in the picture.
const RESOLUTIONS: [u32; 2] = [1080, 1440];
/// The frame rates and codecs the recorder has been run with.
const FRAME_RATES: [u32; 2] = [30, 60];
const CODECS: [Codec; 2] = [Codec::H264, Codec::H265];
const PC_AUDIO: [PcAudio; 3] = [PcAudio::All, PcAudio::Game, PcAudio::Off];
const CLIP_TARGETS: [ClipTarget; 3] = [ClipTarget::Game, ClipTarget::Hybrid, ClipTarget::Desktop];
/// Megabits per second, and how far one press of − or + moves it.
const QUALITY: std::ops::RangeInclusive<u32> = 5..=150;
const QUALITY_STEP: u32 = 5;
const MIC_LEVEL_MOST: u32 = 100;
const SLIDER_WIDTH: f32 = 220.;
const SLIDER_KNOB: f32 = 14.;
const PAGE_WIDTH: f32 = 820.;

pub struct Settings {
    path: PathBuf,
    /// The settings as the file has them.
    saved: Config,
    /// Why the file could not be read. Nothing is saved over a file like that.
    unreadable: Option<SharedString>,
    /// The settings as the screen has them.
    draft: Config,
    /// Waiting for the key that becomes the clip hotkey.
    capturing: bool,
    keys: FocusHandle,
    /// Where the mic level slider is on screen, for turning a mouse position into a level.
    slider: Rc<Cell<Bounds<Pixels>>>,
    sliding: bool,
    note: Option<SharedString>,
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
            slider: Rc::default(),
            sliding: false,
            note: None,
        }
    }

    /// The settings as the file has them.
    pub fn saved(&self) -> &Config {
        &self.saved
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Config)) {
        change(&mut self.draft);
        self.note = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.unreadable.is_some() {
            return;
        }
        self.note = Some(match self.draft.save(&self.path) {
            Ok(()) => {
                // What a running recorder has to start over for.
                let restarts = self.draft.capture != self.saved.capture
                    || self.draft.audio != self.saved.audio;
                self.saved = self.draft.clone();
                cx.emit(Saved(self.saved.clone()));
                match (link::reload(), restarts) {
                    (true, true) => "Saved. The recorder started its replay buffer again.",
                    (true, false) => "Saved. The recorder is using the new settings.",
                    (false, _) => "Saved. The recorder will use them when it starts.",
                }
                .into()
            }
            Err(e) => format!("Not saved: {e}").into(),
        });
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.draft = self.saved.clone();
        self.capturing = false;
        self.note = None;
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

    /// Sets the mic level from where the mouse is along the slider.
    fn slide_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let level = level_at(f32::from(x - self.slider.get().origin.x));
        if level != self.draft.audio.mic_volume {
            self.change(cx, |draft| draft.audio.mic_volume = level);
        }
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
             only clips your game. Desktop lets you clip your entire screen even when no game \
             is open",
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
        let current = self.draft.capture.bitrate_mbps;
        let step = |by: i64| {
            move |this: &mut Self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.change(cx, |draft| {
                    let moved = i64::from(draft.capture.bitrate_mbps) + by;
                    draft.capture.bitrate_mbps =
                        moved.clamp(i64::from(*QUALITY.start()), i64::from(*QUALITY.end())) as u32;
                });
            }
        };
        row(
            "Bitrate",
            "Higher looks better but makes file sizes bigger",
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    button("quality-down", "\u{2212}", false)
                        .on_click(cx.listener(step(-i64::from(QUALITY_STEP)))),
                )
                .child(
                    div()
                        .w(px(84.))
                        .text_sm()
                        .text_center()
                        .child(format!("{current} Mbps")),
                )
                .child(
                    button("quality-up", "+", false)
                        .on_click(cx.listener(step(i64::from(QUALITY_STEP)))),
                ),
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
        let level = self.draft.audio.mic_volume.min(MIC_LEVEL_MOST);
        let along = level as f32 / MIC_LEVEL_MOST as f32;
        let place = self.slider.clone();
        row(
            "Microphone volume",
            "",
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .id("mic-level")
                        .relative()
                        .w(px(SLIDER_WIDTH))
                        .h(px(24.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.sliding = true;
                                this.slide_to(event.position.x, cx);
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
                        .w(px(44.))
                        .text_sm()
                        .text_color(theme::muted())
                        .child(format!("{}%", self.draft.audio.mic_volume)),
                ),
        )
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let changed = self.draft != self.saved;
        let can_save = changed && self.unreadable.is_none();
        div()
            .mx_auto()
            .w_full()
            .max_w(px(PAGE_WIDTH))
            .px_6()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .child(if can_save {
                button("save", "Save", true)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                    .into_any_element()
            } else {
                idle_button("Save").into_any_element()
            })
            .child(if changed {
                button("revert", "Undo changes", false)
                    .on_click(cx.listener(|this, _, _, cx| this.revert(cx)))
                    .into_any_element()
            } else {
                idle_button("Undo changes").into_any_element()
            })
            .when_some(self.note.clone(), |footer, note| {
                footer.child(div().text_sm().text_color(theme::muted()).child(note))
            })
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
                if this.sliding {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.slide_to(event.position.x, cx);
                    } else {
                        this.sliding = false;
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.sliding = false),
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
                                    .child(self.codec_row(cx)),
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
            // Outside what scrolls, so Save is always in reach.
            .child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme::border())
                    .bg(theme::panel())
                    .child(self.footer(cx)),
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

/// The mic level for a mouse this far along the slider from its left edge. The knob's
/// middle follows the mouse, so the ends are half a knob in from the slider's own.
fn level_at(along: f32) -> u32 {
    let along = (along - SLIDER_KNOB / 2.) / (SLIDER_WIDTH - SLIDER_KNOB);
    (along.clamp(0., 1.) * MIC_LEVEL_MOST as f32).round() as u32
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
    fn the_slider_covers_the_whole_range() {
        assert_eq!(level_at(-50.), 0);
        assert_eq!(level_at(SLIDER_KNOB / 2.), 0);
        assert_eq!(level_at(SLIDER_WIDTH / 2.), 50);
        assert_eq!(level_at(SLIDER_WIDTH - SLIDER_KNOB / 2.), MIC_LEVEL_MOST);
        assert_eq!(level_at(SLIDER_WIDTH + 400.), MIC_LEVEL_MOST);
    }
}
