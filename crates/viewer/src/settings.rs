use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use echo_core::config::{Buffer, ClipTarget, Codec, Config, Height, Hotkeys, PcAudio};
use echo_core::displays::{self, Display};
use echo_core::hotkey::{self, Hotkey};
use echo_core::library::{self, Drive, Library};
use echo_core::sound::{self, Devices, Kind};
use echo_core::{encoders, games, platform};
use gpui::{
    Anchor, Bounds, Context, EventEmitter, FocusHandle, KeyDownEvent, KeyUpEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, PathPromptOptions, Pixels, ScrollHandle, SharedString,
    Subscription, Task, Window, anchored, canvas, deferred, div, point, prelude::*, px, relative,
};

use crate::widgets::{
    Autoscroll, ScrollDrag, Scrollbar, autoscroll_ending, button, button_off, choice, choice_off,
    icon, key_cap, list_box, list_line, redrawn_when_moved, toggle,
};
use crate::{format, link, system, theme};

// seconds, older buffer spills to disk past 30s
const CLIP_LENGTHS: [u32; 9] = [15, 30, 60, 120, 300, 600, 900, 1200, 1800];
const BUFFERS: [Buffer; 2] = [Buffer::Memory, Buffer::Disk];
// vertical heights before source, picking one sets default bitrate
const RESOLUTIONS: [u32; 3] = [720, 1080, 1440];
const FRAME_RATES: [u32; 5] = [24, 30, 60, 120, 144];
const CODECS: [Codec; 2] = [Codec::H264, Codec::H265];
const PC_AUDIO: [PcAudio; 3] = [PcAudio::All, PcAudio::Game, PcAudio::Off];
const CLIP_TARGETS: [ClipTarget; 3] = [ClipTarget::Game, ClipTarget::Hybrid, ClipTarget::Desktop];
// gigabytes
const STORAGE_LIMITS: [u32; 6] = [50, 100, 250, 500, 1000, 2000];
// max digits for custom gb limit
const LIMIT_DIGITS: usize = 6;
// recheck delay before persisting h264 fallback
const CODEC_WAIT: Duration = Duration::from_secs(30);
// mbps
const BITRATE_LEAST: u32 = 10;
const BITRATE_MOST: u32 = 100;
// divides 25 mbps default for 1080p
const BITRATE_STEP: u32 = 5;
const MIC_LEVEL_MOST: u32 = 100;
const SOUND_VOLUME_MOST: u32 = 100;
const SLIDER_WIDTH: f32 = 220.;
const SLIDER_KNOB: f32 = 14.;
const PAGE_WIDTH: f32 = 820.;
const SIDEBAR_WIDTH: f32 = 150.;
// scroll children before first section (warnings container)
const BOXES_BEFORE: usize = 1;
// top padding before first card (pt_2 + pt_4), scrollbar origin
const TOP_AIR: f32 = 24.;
// dropdown button width, max popup width, max scroll height
const LIST_BUTTON_WIDTH: f32 = 240.;
const LIST_WIDTH_MOST: f32 = 420.;
const LIST_HEIGHT: f32 = 320.;
// segoe chevron down glyph
const CHEVRON_DOWN: &str = "\u{e70d}";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Bitrate,
    Mic,
    Sounds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Clip,
    Record,
}

impl Key {
    fn of(self, hotkeys: &Hotkeys) -> Hotkey {
        match self {
            Self::Clip => hotkeys.clip,
            Self::Record => hotkeys.record,
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Clip => Self::Record,
            Self::Record => Self::Clip,
        }
    }

    fn named(self) -> &'static str {
        match self {
            Self::Clip => "clip hotkey",
            Self::Record => "recording hotkey",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Length,
    Quality,
    FrameRate,
    Monitor,
    Output,
    Input,
    Exclude,
    Limit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Usage {
    // total bytes of clips and recordings
    clips: u64,
    drive: Option<Drive>,
}

#[derive(Debug, PartialEq, Eq)]
enum Typed {
    Text(String),
    Done,
    Cancel,
    Ignored,
}

// dropdown item: label, selected, config mutator
type Line = (SharedString, bool, Rc<dyn Fn(&mut Config)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Capture,
    Clips,
    Recording,
    Video,
    Audio,
    Sounds,
    Excluded,
    Storage,
    System,
}

// must match section enum discriminant order for scroll indexing
const SECTIONS: [Section; 9] = [
    Section::Capture,
    Section::Clips,
    Section::Recording,
    Section::Video,
    Section::Audio,
    Section::Sounds,
    Section::Excluded,
    Section::Storage,
    Section::System,
];

impl Section {
    fn title(self) -> &'static str {
        match self {
            Self::Capture => "Capture",
            Self::Clips => "Clips",
            Self::Recording => "Recording",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Sounds => "Sounds",
            Self::Excluded => "Excluded",
            Self::Storage => "Storage",
            Self::System => "System",
        }
    }
}

pub struct Settings {
    path: PathBuf,
    // config on disk
    saved: Config,
    // parse error, blocks saving over file
    unreadable: Option<SharedString>,
    // ui config, diverges from saved while sliding or on save failure
    draft: Config,
    // hotkey awaiting capture
    capturing: Option<Key>,
    // key currently held down and hold-threshold timer task
    pressing: Option<(Hotkey, Task<()>)>,
    // focus handles in key enum order
    keys: [FocusHandle; 2],
    _blurred: [Subscription; 2],
    // slider bounds in slider enum order
    sliders: [Rc<Cell<Bounds<Pixels>>>; 3],
    // active slider drag, saved on release
    sliding: Option<Slider>,
    displays: Vec<Display>,
    outputs: Devices,
    inputs: Devices,
    // open games then library games
    games: (Vec<String>, Vec<String>),
    // open dropdown
    listing: Option<List>,
    // button bounds in list enum order for popup anchoring and outside clicks
    list_buttons: [Rc<Cell<Bounds<Pixels>>>; 8],
    usage: Option<Usage>,
    // in-progress custom limit input in gb
    typing: Option<String>,
    limit_box: FocusHandle,
    _limit_blurred: Subscription,
    scroll: ScrollHandle,
    drag: Option<ScrollDrag>,
    autoscroll: Option<Autoscroll>,
    // sidebar selection pinned until manual scroll
    picked: Option<Section>,
    // windows registry startup state, not in config file
    startup: bool,
    // last save error
    problem: Option<SharedString>,
    // assumed available until probe finishes
    h265: H265,
    borderless_capture: bool,
    process_loopback: bool,
    updates: Updates,
    _devices: Task<()>,
    _games: Task<()>,
    _codecs: Task<()>,
    _usage: Task<()>,
}

pub struct Saved(pub Config);

impl EventEmitter<Saved> for Settings {}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Updates {
    #[default]
    Unchecked,
    Checking,
    UpToDate,
    Waiting(SharedString),
    Updating,
}

impl Updates {
    // priority: updating > checking > waiting > up to date
    pub fn of(
        updating: bool,
        checking: bool,
        waiting: Option<&SharedString>,
        up_to_date: bool,
    ) -> Self {
        if updating {
            Self::Updating
        } else if checking {
            Self::Checking
        } else if let Some(version) = waiting {
            Self::Waiting(version.clone())
        } else if up_to_date {
            Self::UpToDate
        } else {
            Self::Unchecked
        }
    }

    fn button(&self) -> (SharedString, Option<UpdateAsked>) {
        match self {
            Self::Unchecked => ("Check".into(), Some(UpdateAsked::Check)),
            Self::UpToDate => ("Up to date".into(), Some(UpdateAsked::Check)),
            Self::Checking => ("Checking\u{2026}".into(), None),
            Self::Waiting(version) => (
                format!("Restart to update (v{version})").into(),
                Some(UpdateAsked::Apply),
            ),
            Self::Updating => ("Updating\u{2026}".into(), None),
        }
    }
}

pub struct ReadNotes;

impl EventEmitter<ReadNotes> for Settings {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UpdateAsked {
    Check,
    Apply,
}

impl EventEmitter<UpdateAsked> for Settings {}

impl Settings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = Config::path();
        let (saved, unreadable) = match Config::load(&path) {
            Ok(config) => (config, None),
            Err(e) => (Config::default(), Some(e.to_string().into())),
        };
        let keys = [cx.focus_handle(), cx.focus_handle()];
        // cancel capture on blur so missed key-up cannot trigger hold
        let _blurred = [Key::Clip, Key::Record].map(|key| {
            cx.on_blur(&keys[key as usize], window, move |this, _, cx| {
                if this.capturing == Some(key) {
                    this.capturing = None;
                    this.pressing = None;
                    cx.notify();
                }
            })
        });
        let limit_box = cx.focus_handle();
        let _limit_blurred = cx.on_blur(&limit_box, window, |this, _, cx| {
            if this.typing.take().is_some() {
                cx.notify();
            }
        });
        let mut settings = Self {
            path,
            draft: saved.clone(),
            saved,
            unreadable,
            capturing: None,
            pressing: None,
            keys,
            _blurred,
            sliders: Default::default(),
            sliding: None,
            displays: displays::connected(),
            outputs: Devices::default(),
            inputs: Devices::default(),
            games: Default::default(),
            listing: [
                ("lengths", List::Length),
                ("qualities", List::Quality),
                ("monitors", List::Monitor),
                ("outputs", List::Output),
                ("inputs", List::Input),
            ]
            .into_iter()
            .find_map(|(name, list)| crate::shown(name).then_some(list)),
            list_buttons: Default::default(),
            usage: None,
            typing: None,
            limit_box,
            _limit_blurred,
            scroll: ScrollHandle::new(),
            drag: None,
            autoscroll: None,
            picked: None,
            startup: system::starts_with_windows(),
            problem: None,
            h265: H265::Available,
            borderless_capture: platform::supports_borderless_capture(),
            process_loopback: platform::supports_process_loopback(),
            updates: Updates::Unchecked,
            _devices: Task::ready(()),
            _games: Task::ready(()),
            _codecs: Task::ready(()),
            _usage: Task::ready(()),
        };
        let target =
            target_windows_supports(settings.draft.capture.target, settings.borderless_capture);
        let pc = pc_audio_windows_supports(settings.draft.audio.pc, settings.process_loopback);
        if target != settings.draft.capture.target || pc != settings.draft.audio.pc {
            settings.change(cx, |draft| {
                draft.capture.target = target;
                draft.audio.pc = pc;
            });
        }
        settings.read_devices(cx);
        settings.read_games(cx);
        settings.read_codecs(cx);
        settings.read_usage(cx);
        settings
    }

    pub fn show_updates(&mut self, updates: Updates, cx: &mut Context<Self>) {
        if self.updates != updates {
            self.updates = updates;
            cx.notify();
        }
    }

    // background probe so sleeping drive does not block ui
    fn read_usage(&mut self, cx: &mut Context<Self>) {
        let library = Library::new(&self.draft.library_dir);
        self._usage = cx.spawn(async move |this, cx| {
            let usage = cx
                .background_spawn(async move {
                    Usage {
                        clips: library.clips().iter().map(|clip| clip.size).sum(),
                        drive: library::drive(library.root()),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.usage != Some(usage) {
                    this.usage = Some(usage);
                    cx.notify();
                }
            });
        });
    }

    // probe h265 off-thread, wait and recheck before saving h264 fallback in case driver is restarting
    fn read_codecs(&mut self, cx: &mut Context<Self>) {
        let look = || {
            H265::from_capabilities(
                encoders::can_make(Codec::H265),
                encoders::can_decode(Codec::H265),
            )
        };
        self._codecs = cx.spawn(async move |this, cx| {
            let first = cx.background_spawn(async move { look() }).await;
            let unsure = this.update(cx, |this, cx| {
                this.h265 = first;
                cx.notify();
                codec_supported(this.draft.capture.codec, first) != this.draft.capture.codec
            });
            if !unsure.unwrap_or(false) {
                return;
            }
            cx.background_executor().timer(CODEC_WAIT).await;
            let second = cx.background_spawn(async move { look() }).await;
            let _ = this.update(cx, |this, cx| {
                this.h265 = second;
                let codec = codec_supported(this.draft.capture.codec, second);
                if codec != this.draft.capture.codec {
                    this.change(cx, |draft| draft.capture.codec = codec);
                }
                cx.notify();
            });
        });
    }

    // background scan so sleeping drive does not block ui
    fn read_games(&mut self, cx: &mut Context<Self>) {
        let library = Library::new(&self.draft.library_dir);
        self._games = cx.spawn(async move |this, cx| {
            let known = cx
                .background_spawn(async move { (open_games(), library.games()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.games != known {
                    this.games = known;
                    cx.notify();
                }
            });
        });
    }

    // refresh system state and scroll to top on view entry
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.picked = None;
        self.startup = system::starts_with_windows();
        self.read_devices(cx);
        self.read_codecs(cx);
        self.read_usage(cx);
    }

    // reread registry after write so toggle reflects actual state
    fn start_with_windows(&mut self, on: bool, cx: &mut Context<Self>) {
        self.problem = system::start_with_windows(on)
            .err()
            .map(|e| format!("Automatic startup was not changed: {e}").into());
        self.startup = system::starts_with_windows();
        cx.notify();
    }

    fn read_devices(&mut self, cx: &mut Context<Self>) {
        self._devices = cx.spawn(async move |this, cx| {
            let (outputs, inputs) = cx
                .background_spawn(async {
                    (sound::devices(Kind::Output), sound::devices(Kind::Input))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if (&this.outputs, &this.inputs) != (&outputs, &inputs) {
                    (this.outputs, this.inputs) = (outputs, inputs);
                    cx.notify();
                }
            });
        });
    }

    fn toggle_list(&mut self, which: List, cx: &mut Context<Self>) {
        self.listing = (self.listing != Some(which)).then_some(which);
        match self.listing {
            Some(List::Monitor) => self.displays = displays::connected(),
            Some(List::Output | List::Input) => self.read_devices(cx),
            Some(List::Exclude) => self.read_games(cx),
            Some(List::Length | List::Quality | List::FrameRate | List::Limit) | None => {}
        }
        cx.notify();
    }

    // first section scrolls to 0 so top warnings remain visible
    fn go_to(&mut self, section: Section, cx: &mut Context<Self>) {
        self.listing = None;
        self.picked = Some(section);
        self.scroll.scroll_to_top_of_item(match section {
            Section::Capture => 0,
            section => BOXES_BEFORE + section as usize,
        });
        cx.notify();
    }

    fn scrollbar(&self) -> Option<Scrollbar> {
        Scrollbar::new(
            self.scroll.bounds().size.height - px(TOP_AIR),
            -self.scroll.offset().y,
            self.scroll.max_offset().y,
        )
    }

    // manual offset change does not fire on_scroll, clear dropdown and sidebar pin here
    fn drag_scrollbar(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // button released outside window
            self.drag = None;
            return;
        }
        let Some(offset) = self
            .scrollbar()
            .and_then(|bar| bar.dragged(drag, event.position.y))
        else {
            return;
        };
        self.scroll.set_offset(point(px(0.), -offset));
        self.listing = None;
        self.picked = None;
        cx.notify();
    }

    // skip while capturing hotkey so middle click can bind
    fn start_autoscroll(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.capturing.is_some()
            || self.drag.is_some()
            || self.sliding.is_some()
            || self.scrollbar().is_none()
        {
            return;
        }
        self.autoscroll = Some(Autoscroll::new(event.position, Instant::now()));
        self.listing = None;
        cx.notify();
    }

    // manual offset change does not fire on_scroll, clear dropdown and sidebar pin here
    fn autoscroll(&mut self, window: &mut Window) {
        let Some(held) = self.autoscroll.as_mut() else {
            return;
        };
        let offset = -self.scroll.offset().y;
        let most = self.scroll.max_offset().y;
        let Some(to) = held.frame(window, offset, most) else {
            self.autoscroll = None;
            return;
        };
        if to != offset {
            self.scroll.set_offset(point(px(0.), -to));
            self.listing = None;
            self.picked = None;
        }
        window.request_animation_frame();
    }

    fn at(&self) -> Section {
        if let Some(picked) = self.picked {
            return picked;
        }
        let page = self.scroll.bounds();
        let tops: Vec<f32> = (0..SECTIONS.len())
            .filter_map(|section| self.scroll.bounds_for_item(BOXES_BEFORE + section))
            .map(|placed| f32::from(placed.top() - page.top()))
            .collect();
        SECTIONS[section_at(
            &tops,
            f32::from(-self.scroll.offset().y),
            f32::from(self.scroll.max_offset().y),
            f32::from(page.size.height),
        )]
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let at = self.at();
        div()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .px_3()
            .pt_6()
            .flex()
            .flex_col()
            .gap_1()
            .border_r_1()
            .border_color(theme::border())
            .children(SECTIONS.into_iter().map(|section| {
                let here = section == at;
                div()
                    .id(("section", section as usize))
                    .flex_none()
                    .h(px(32.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .text_sm()
                    .text_color(if here { theme::text() } else { theme::muted() })
                    .when(here, |line| line.bg(theme::raised()))
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |this, _, _, cx| this.go_to(section, cx)))
                    .child(section.title())
            }))
    }

    pub fn saved(&self) -> &Config {
        &self.saved
    }

    // defers disk save until slider drag ends
    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Config)) {
        change(&mut self.draft);
        if self.sliding.is_none() {
            self.save(cx);
        }
        cx.notify();
    }

    // skips write on unreadable file or unchanged draft
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.unreadable.is_some() {
            return;
        }
        // reverted to saved state clears prior error
        if self.draft == self.saved {
            if self.problem.take().is_some() {
                cx.notify();
            }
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

    fn key_pressed(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.capturing.is_none() {
            return;
        }
        cx.stop_propagation();
        let pressed = &event.keystroke;
        if pressed.key == "escape" {
            self.capturing = None;
            self.pressing = None;
            cx.notify();
            return;
        }
        // ignore key repeat
        if event.is_held {
            return;
        }
        self.press(pressed.modifiers, &pressed.key, cx);
    }

    // prevent default keeps focus from leaving hotkey box on bindable mouse buttons
    fn mouse_pressed(
        &mut self,
        key: Key,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.capturing != Some(key) {
            return;
        }
        let Some(name) = mouse_key(event.button) else {
            return;
        };
        cx.stop_propagation();
        window.prevent_default();
        self.press(event.modifiers, name, cx);
    }

    // commits as press on release or as hold after hold duration
    fn press(&mut self, held: gpui::Modifiers, name: &str, cx: &mut Context<Self>) {
        let Some(hotkey) = hotkey_from(held.control, held.alt, held.shift, held.platform, name)
        else {
            return;
        };
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(hotkey::HOLD).await;
            let _ = this.update(cx, |this, cx| this.set_hotkey(hotkey.held(), cx));
        });
        self.pressing = Some((hotkey, wait));
        cx.notify();
    }

    fn key_released(&mut self, event: &KeyUpEvent, cx: &mut Context<Self>) {
        if self.pressing.is_some() {
            cx.stop_propagation();
        }
        self.release(&event.keystroke.key, cx);
    }

    fn mouse_released(&mut self, key: Key, button: MouseButton, cx: &mut Context<Self>) {
        if self.capturing != Some(key) {
            return;
        }
        if let Some(name) = mouse_key(button) {
            self.release(name, cx);
        }
    }

    fn release(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some((hotkey, _)) = &self.pressing else {
            return;
        };
        // match base key only since modifiers may release first
        if is_key(*hotkey, name) {
            let hotkey = *hotkey;
            self.set_hotkey(hotkey, cx);
        }
    }

    fn set_hotkey(&mut self, hotkey: Hotkey, cx: &mut Context<Self>) {
        self.pressing = None;
        let Some(key) = self.capturing.take() else {
            return;
        };
        self.problem = taken(key, hotkey, &self.draft.hotkeys).map(Into::into);
        if self.problem.is_some() {
            cx.notify();
            return;
        }
        self.change(cx, |draft| match key {
            Key::Clip => draft.hotkeys.clip = hotkey,
            Key::Record => draft.hotkeys.record = hotkey,
        });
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
                    this.read_usage(cx);
                });
            }
        })
        .detach();
    }

    fn slide_to(&mut self, slider: Slider, x: Pixels, cx: &mut Context<Self>) {
        let along = fraction_at(f32::from(x - self.sliders[slider as usize].get().origin.x));
        match slider {
            Slider::Bitrate => {
                let bitrate = bitrate_at(along);
                if bitrate != self.draft.capture.bitrate_mbps {
                    self.change(cx, |draft| draft.capture.bitrate_mbps = bitrate);
                }
            }
            Slider::Mic | Slider::Sounds => {
                let (most, level) = level_of(slider);
                let wanted = (along * most as f32).round() as u32;
                if wanted != *level(&mut self.draft) {
                    self.change(cx, |draft| *level(draft) = wanted);
                }
            }
        }
    }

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
            .child(div().text_sm().text_color(theme::muted()).child(value))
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
    }

    fn hotkey_row(&self, key: Key, cx: &mut Context<Self>) -> impl IntoElement {
        let capturing = self.capturing == Some(key);
        let label: SharedString = match &self.pressing {
            Some((pressing, _)) if capturing => pressing.to_string().into(),
            _ if capturing => "Press or hold a key or mouse button\u{2026}".into(),
            _ => key.of(&self.draft.hotkeys).to_string().into(),
        };
        let name = match key {
            Key::Clip => "Clip hotkey",
            Key::Record => "Recording hotkey",
        };
        let mut hotkey_box = div()
            .id(("hotkey", key as usize))
            .capture_any_mouse_down(cx.listener(move |this, event, window, cx| {
                this.mouse_pressed(key, event, window, cx);
            }))
            .on_mouse_down_out(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if mouse_key(event.button).is_some() {
                        this.mouse_pressed(key, event, window, cx);
                    } else if this.capturing == Some(key) {
                        this.capturing = None;
                        this.pressing = None;
                        cx.notify();
                    }
                }),
            );
        for button in MOUSE_BUTTONS {
            hotkey_box = hotkey_box
                .on_mouse_up(
                    button,
                    cx.listener(move |this, _, _, cx| this.mouse_released(key, button, cx)),
                )
                .on_mouse_up_out(
                    button,
                    cx.listener(move |this, _, _, cx| this.mouse_released(key, button, cx)),
                );
        }
        row(
            name,
            about_hotkey(key, &self.draft.hotkeys),
            hotkey_box
                .track_focus(&self.keys[key as usize])
                .h(px(30.))
                .min_w(px(120.))
                .px_3()
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_1()
                .border_color(if capturing {
                    theme::accent()
                } else {
                    theme::border()
                })
                .bg(theme::raised())
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.capturing = Some(key);
                    this.pressing = None;
                    window.focus(&this.keys[key as usize], cx);
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    this.key_pressed(event, cx);
                }))
                .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                    this.key_released(event, cx);
                }))
                .child(label),
        )
    }

    fn length_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.clip_seconds;
        let lines = offered(&CLIP_LENGTHS, current)
            .into_iter()
            .map(|seconds| {
                let set: Rc<dyn Fn(&mut Config)> =
                    Rc::new(move |draft| draft.capture.clip_seconds = seconds);
                (format::clip_length(seconds).into(), seconds == current, set)
            })
            .collect();
        row(
            "Clip length",
            about_clip_length(current),
            self.list(List::Length, format::clip_length(current), lines, cx),
        )
    }

    fn buffer_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.buffer;
        row(
            "Buffer",
            "Memory is the fastest. Disk will substantially reduce memory usage, but writes\n\
             to your drive constantly and clips will save slower",
            div()
                .flex()
                .gap_2()
                .children(BUFFERS.into_iter().enumerate().map(|(index, buffer)| {
                    choice(("buffer", index), format::buffer(buffer), buffer == current).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.change(cx, |draft| draft.capture.buffer = buffer);
                        }),
                    )
                })),
        )
    }

    fn target_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.target;
        let about = about_target(self.borderless_capture);
        row(
            "Capture target",
            about,
            div()
                .flex()
                .gap_2()
                .children(CLIP_TARGETS.into_iter().enumerate().map(|(index, target)| {
                    if target != ClipTarget::Desktop && !self.borderless_capture {
                        return choice_off(("target", index), format::clip_target(target));
                    }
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
            "Capture folder",
            "Where clips and recordings will be saved",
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

    fn storage_bar(&self) -> impl IntoElement {
        let key = |colour: gpui::Rgba, name: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(div().size(px(8.)).rounded_full().bg(colour))
                .child(name)
        };
        let limit = self.draft.storage.limit_gb;
        let usage = self.usage;
        let (clips, others) = usage.map_or((0., 0.), |usage| bar_parts(usage.clips, usage.drive));
        let over = usage.is_some_and(|usage| {
            self.draft
                .storage
                .limit_bytes()
                .is_some_and(|limit| usage.clips > limit)
        });
        let used = usage.map_or_else(
            || "Counting\u{2026}".to_owned(),
            |usage| format::storage_used(usage.clips, limit),
        );
        let free = usage
            .and_then(|usage| usage.drive)
            .map(|drive| format::drive_free(drive.free, drive.total, &self.draft.library_dir));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .child(div().text_sm().child("Storage used"))
                    .child(div().text_sm().text_color(theme::muted()).child(used)),
            )
            .child(
                // total used bar under clip usage overlay
                div()
                    .relative()
                    .w_full()
                    .h(px(8.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(theme::hover())
                    .when(clips + others > 0., |bar| {
                        bar.child(
                            div()
                                .h_full()
                                .w(relative(clips + others))
                                .min_w(px(8.))
                                .rounded_full()
                                .bg(theme::other_used()),
                        )
                    })
                    .when(clips > 0., |bar| {
                        bar.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .h_full()
                                .w(relative(clips))
                                .min_w(px(8.))
                                .rounded_full()
                                .bg(theme::accent()),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(key(theme::accent(), "Echo clips"))
                            .child(key(theme::other_used(), "Other"))
                            .child(key(theme::free_key(), "Free")),
                    )
                    .child(div().children(free)),
            )
            .when(over, |bar| {
                bar.child(
                    div()
                        .text_xs()
                        .text_color(theme::problem())
                        .child("Older clips will be deleted when the next one is saved"),
                )
            })
    }

    fn limit_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.storage.limit_gb;
        let control = if let Some(text) = &self.typing {
            self.limit_box(text, cx).into_any_element()
        } else {
            let lines = limits(current)
                .into_iter()
                .map(|limit| {
                    let set: Rc<dyn Fn(&mut Config)> =
                        Rc::new(move |draft| draft.storage.limit_gb = limit);
                    (format::storage_limit(limit).into(), limit == current, set)
                })
                .collect();
            self.list_with(List::Limit, format::storage_limit(current), lines, true, cx)
                .into_any_element()
        };
        row(
            "Storage limit",
            "Automatically delete older clips when this limit is reached",
            control,
        )
    }

    fn limit_box(&self, text: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let caret = div().w(px(1.)).h(px(16.)).bg(theme::text());
        let typed = div().flex().items_center();
        let typed = if text.is_empty() {
            typed
                .child(caret)
                .child(div().pl_1().text_color(theme::faint()).child("Type a size"))
        } else {
            typed.child(text.to_owned()).child(caret)
        };
        div()
            .id("limit-typed")
            .track_focus(&self.limit_box)
            .h(px(30.))
            .w(px(LIST_BUTTON_WIDTH))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .rounded_md()
            .border_1()
            .border_color(theme::accent())
            .bg(theme::raised())
            .text_sm()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.limit_key(event, cx);
            }))
            // discard uncommitted input on outside click
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.typing = None;
                cx.notify();
            }))
            .child(typed)
            .child(div().text_color(theme::muted()).child("GB"))
    }

    fn resolution_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.height;
        let lines = qualities(current)
            .into_iter()
            .map(|height| {
                let set: Rc<dyn Fn(&mut Config)> =
                    Rc::new(move |draft| draft.capture.set_quality(height));
                (height.to_string().into(), height == current, set)
            })
            .collect();
        row(
            "Quality",
            "",
            self.list(List::Quality, current.to_string(), lines, cx),
        )
    }

    fn frame_rate_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.capture.fps;
        let lines = offered(&FRAME_RATES, current)
            .into_iter()
            .map(|fps| {
                let set: Rc<dyn Fn(&mut Config)> = Rc::new(move |draft| draft.capture.fps = fps);
                (fps.to_string().into(), fps == current, set)
            })
            .collect();
        row(
            "Frame rate",
            "",
            self.list(List::FrameRate, current.to_string(), lines, cx),
        )
    }

    fn quality_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // clamp knob to slider range while displaying raw config value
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

    fn list(
        &self,
        which: List,
        label: String,
        lines: Vec<Line>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.list_with(which, label, lines, false, cx)
    }

    // custom adds trailing entry that switches to text input
    fn list_with(
        &self,
        which: List,
        label: String,
        lines: Vec<Line>,
        custom: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.listing == Some(which);
        let custom_line = lines.len();
        let place = self.list_buttons[which as usize].clone();
        let button = place.get();
        let button_place = place.clone();
        div()
            .child(
                div()
                    .id(("list", which as usize))
                    .relative()
                    .h(px(30.))
                    .w(px(LIST_BUTTON_WIDTH))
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
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_list(which, cx)))
                    .child(
                        canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .child(div().min_w_0().truncate().child(label))
                    .child(
                        icon(CHEVRON_DOWN)
                            .text_size(px(10.))
                            .text_color(theme::muted()),
                    ),
            )
            .when(open, |control| {
                control.child(deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .position(point(button.right(), button.bottom() + px(4.)))
                        .snap_to_window()
                        .child(
                            list_box(("choices", which as usize))
                                .min_w(px(LIST_BUTTON_WIDTH))
                                .max_w(px(LIST_WIDTH_MOST))
                                .max_h(px(LIST_HEIGHT))
                                .overflow_y_scroll()
                                .on_mouse_down_out(cx.listener(
                                    move |this, event: &MouseDownEvent, _, cx| {
                                        // toggle button handles its own close click
                                        if !button_place.get().contains(&event.position) {
                                            this.listing = None;
                                            cx.notify();
                                        }
                                    },
                                ))
                                .children(lines.into_iter().enumerate().map(
                                    |(line, (label, picked, set))| {
                                        list_line(("choice", line), picked)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.listing = None;
                                                this.change(cx, |draft| set(draft));
                                            }))
                                            .child(div().min_w_0().truncate().child(label))
                                    },
                                ))
                                .when(custom, |list| {
                                    list.child(
                                        list_line(("choice", custom_line), false)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.type_limit(window, cx);
                                            }))
                                            .child("Custom\u{2026}"),
                                    )
                                }),
                        ),
                ))
            })
    }

    fn type_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listing = None;
        self.typing = Some(String::new());
        window.focus(&self.limit_box, cx);
        cx.notify();
    }

    fn limit_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(text) = &self.typing else {
            return;
        };
        cx.stop_propagation();
        match typed(text, &event.keystroke.key) {
            Typed::Text(text) => self.typing = Some(text),
            Typed::Done => {
                let limit = self.typing.take().and_then(|text| text.parse::<u32>().ok());
                if let Some(limit) = limit.filter(|limit| *limit > 0) {
                    self.change(cx, |draft| draft.storage.limit_gb = Some(limit));
                }
            }
            Typed::Cancel => self.typing = None,
            Typed::Ignored => return,
        }
        cx.notify();
    }

    fn monitor_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen = displays::chosen(&self.displays, self.draft.capture.monitor);
        let label = chosen.map_or_else(|| "No monitor found".to_owned(), Display::label);
        let chosen = chosen.map(|display| display.number);
        let lines = self
            .displays
            .iter()
            .map(|display| {
                // store 0 for primary so setting follows windows primary display
                let stored = if display.primary { 0 } else { display.number };
                let set: Rc<dyn Fn(&mut Config)> =
                    Rc::new(move |draft| draft.capture.monitor = stored);
                (display.label().into(), chosen == Some(display.number), set)
            })
            .collect();
        row(
            "Monitor",
            "What screen to clip or record",
            self.list(List::Monitor, label, lines, cx),
        )
    }

    fn device_row(&self, kind: Kind, cx: &mut Context<Self>) -> impl IntoElement {
        let (name, which, devices, setting) = match kind {
            Kind::Output => (
                "Output device",
                List::Output,
                &self.outputs,
                &self.draft.audio.output_device,
            ),
            Kind::Input => (
                "Input device",
                List::Input,
                &self.inputs,
                &self.draft.audio.input_device,
            ),
        };
        let lines = devices
            .choices(setting)
            .into_iter()
            .map(|(stored, label)| {
                let picked = stored == *setting;
                let set: Rc<dyn Fn(&mut Config)> = Rc::new(move |draft| match kind {
                    Kind::Output => draft.audio.output_device.clone_from(&stored),
                    Kind::Input => draft.audio.input_device.clone_from(&stored),
                });
                (label.into(), picked, set)
            })
            .collect();
        row(
            name,
            "",
            self.list(which, devices.label(setting), lines, cx),
        )
    }

    fn codec_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = codec_supported(self.draft.capture.codec, self.h265);
        let about = about_codec(self.h265);
        row(
            "Codec",
            about,
            div()
                .flex()
                .gap_2()
                .children(CODECS.into_iter().enumerate().map(|(index, codec)| {
                    if codec == Codec::H265 && !self.h265.available() {
                        return choice_off(("codec", index), codec.to_string());
                    }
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
        let about = about_pc_audio(current, self.process_loopback);
        row(
            "Record Audio",
            about,
            div()
                .flex()
                .gap_2()
                .children(PC_AUDIO.into_iter().enumerate().map(|(index, pc)| {
                    if pc == PcAudio::Game && !self.process_loopback {
                        return choice_off(("pc-audio", index), format::pc_audio(pc));
                    }
                    choice(("pc-audio", index), format::pc_audio(pc), pc == current).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.change(cx, |draft| draft.audio.pc = pc);
                        }),
                    )
                })),
        )
    }

    fn level_row(
        &self,
        name: &'static str,
        slider: Slider,
        level: u32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (most, _) = level_of(slider);
        row(
            name,
            "",
            self.slider(slider, level as f32 / most as f32, format!("{level}%"), cx),
        )
    }

    fn exclude_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (open, filed) = &self.games;
        let mut lines: Vec<Line> = excludable(open, filed, &self.draft.games.excluded)
            .into_iter()
            .map(|game| {
                let label: SharedString = game.clone().into();
                let set: Rc<dyn Fn(&mut Config)> = Rc::new(move |draft| {
                    let excluded = &mut draft.games.excluded;
                    if !excluded.iter().any(|known| games::same(known, &game)) {
                        excluded.push(game.clone());
                    }
                });
                (label, false, set)
            })
            .collect();
        if lines.is_empty() {
            // no-op placeholder
            lines.push(("No games to add".into(), false, Rc::new(|_| {})));
        }
        row(
            "Excluded games",
            "Never detects these as games. They will still appear normally in clips or recordings",
            self.list(List::Exclude, "Add a game".to_owned(), lines, cx),
        )
    }

    fn toggle_row(
        &self,
        id: &'static str,
        name: &'static str,
        about: &'static str,
        on: bool,
        flip: fn(&mut Config),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        row(
            name,
            about,
            toggle(id, on).on_click(cx.listener(move |this, _, _, cx| this.change(cx, flip))),
        )
    }

    fn updates_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, asked) = self.updates.button();
        let waiting = matches!(self.updates, Updates::Waiting(_));
        let control = match asked {
            Some(asked) => button("check-updates", label, waiting)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(asked))),
            None => button_off("check-updates", label, waiting),
        };
        row("Check for Updates", "", control)
    }

    fn startup_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.startup;
        row(
            "Automatic Startup",
            "Start Echo when your computer starts",
            toggle("startup", on).on_click(cx.listener(move |this, _, _, cx| {
                this.start_with_windows(!on, cx);
            })),
        )
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mic = self.draft.audio.mic;
        let auto = self.draft.recording.auto;
        let switch = self.draft.recording.switch;
        let sounds = self.draft.sounds;
        let system = self.draft.system;
        let excluded: Vec<gpui::Div> = self
            .draft
            .games
            .excluded
            .iter()
            .enumerate()
            .map(|(place, game)| excluded_row(place, game, cx))
            .collect();
        // redraw next frame once dropdown button bounds are measured
        if self
            .listing
            .is_some_and(|list| self.list_buttons[list as usize].get().size.width <= px(0.))
        {
            window.request_animation_frame();
        }
        // autoscroll before measuring scrollbar, redraw if layout shifts scroll state
        self.autoscroll(window);
        let held = self.autoscroll.map(|_| {
            autoscroll_ending(cx.listener(|this, _, _, cx| {
                this.autoscroll = None;
                cx.notify();
            }))
        });
        let bar = self.scrollbar();
        let moved = redrawn_when_moved(&self.scroll);
        div()
            .relative()
            .size_full()
            .flex()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.drag_scrollbar(event, cx);
                if let Some(slider) = this.sliding {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.slide_to(slider, event.position.x, cx);
                    } else {
                        // button released outside window
                        this.sliding = None;
                        this.save(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.drag = None;
                    if this.sliding.take().is_some() {
                        this.save(cx);
                    }
                }),
            )
            .children(held)
            .child(self.sidebar(cx))
            .child(
                div()
                    .id("settings")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.start_autoscroll(event, cx);
                        }),
                    )
                    // close anchored dropdown and unpin sidebar on scroll
                    .on_scroll(cx.listener(|this, _, _, cx| {
                        this.listing = None;
                        this.picked = None;
                        cx.notify();
                    }))
                    // child order must stay: warnings container first, then sections in enum order
                    .child(
                        div()
                            .mx_auto()
                            .w_full()
                            .max_w(px(PAGE_WIDTH))
                            .px_6()
                            .pt_2()
                            .when_some(self.unreadable.clone(), |top, problem| {
                                top.child(warning(format!(
                                    "The settings file could not be read, so nothing here can \
                                     be saved until it is fixed or removed. {problem}"
                                )))
                            })
                            .when_some(self.problem.clone(), |top, problem| {
                                top.child(warning(problem))
                            }),
                    )
                    .child(placed(
                        section(Section::Capture)
                            .child(self.target_row(cx))
                            .child(self.monitor_row(cx))
                            .child(self.toggle_row(
                                "switch-game",
                                "Automatically switch game",
                                "Switch to the new game if you open one. When off, this \
                                         will keep capturing\nthe original game",
                                switch,
                                |draft| draft.recording.switch = !draft.recording.switch,
                                cx,
                            )),
                    ))
                    .child(placed(
                        section(Section::Clips)
                            .child(self.hotkey_row(Key::Clip, cx))
                            .child(self.length_row(cx))
                            .child(self.buffer_row(cx)),
                    ))
                    .child(placed(
                        section(Section::Recording)
                            .child(self.hotkey_row(Key::Record, cx))
                            .child(self.toggle_row(
                                "auto-record",
                                "Automatic recording",
                                "Automatically start recording every game session",
                                auto,
                                |draft| draft.recording.auto = !draft.recording.auto,
                                cx,
                            )),
                    ))
                    .child(placed(
                        section(Section::Video)
                            .child(self.resolution_row(cx))
                            .child(self.frame_rate_row(cx))
                            .child(self.quality_row(cx))
                            .child(self.codec_row(cx)),
                    ))
                    .child(placed(
                        section(Section::Audio)
                            .child(self.pc_audio_row(cx))
                            .child(self.device_row(Kind::Output, cx))
                            .child(self.toggle_row(
                                "mic",
                                "Microphone",
                                "",
                                mic,
                                |draft| draft.audio.mic = !draft.audio.mic,
                                cx,
                            ))
                            .child(self.device_row(Kind::Input, cx))
                            .child(self.level_row(
                                "Microphone volume",
                                Slider::Mic,
                                self.draft.audio.mic_volume,
                                cx,
                            )),
                    ))
                    .child(placed(
                        section(Section::Sounds)
                            .child(self.toggle_row(
                                "Clip saved",
                                "Clip saved",
                                "",
                                sounds.clip_saved,
                                |draft| draft.sounds.clip_saved = !draft.sounds.clip_saved,
                                cx,
                            ))
                            .child(self.toggle_row(
                                "Recording started",
                                "Recording started",
                                "",
                                sounds.recording_started,
                                |draft| {
                                    draft.sounds.recording_started =
                                        !draft.sounds.recording_started;
                                },
                                cx,
                            ))
                            .child(self.toggle_row(
                                "Automatic recording started",
                                "Automatic recording started",
                                "",
                                sounds.auto_recording_started,
                                |draft| {
                                    draft.sounds.auto_recording_started =
                                        !draft.sounds.auto_recording_started;
                                },
                                cx,
                            ))
                            .child(self.toggle_row(
                                "Recording ended",
                                "Recording ended",
                                "",
                                sounds.recording_ended,
                                |draft| {
                                    draft.sounds.recording_ended = !draft.sounds.recording_ended
                                },
                                cx,
                            ))
                            .child(self.level_row("Volume", Slider::Sounds, sounds.volume, cx)),
                    ))
                    .child(placed(
                        section(Section::Excluded)
                            .child(self.exclude_row(cx))
                            .children(excluded),
                    ))
                    .child(placed(
                        section(Section::Storage)
                            .child(self.folder_row(cx))
                            .child(self.storage_bar())
                            .child(self.limit_row(cx)),
                    ))
                    .child(placed(
                        section(Section::System)
                            .child(self.startup_row(cx))
                            .child(self.toggle_row(
                                "Start Minimized",
                                "Start Minimized",
                                "Start in the background without opening the window \
                                         when your computer starts",
                                system.start_minimized,
                                |draft| {
                                    draft.system.start_minimized = !draft.system.start_minimized
                                },
                                cx,
                            ))
                            .child(self.toggle_row(
                                "Quit on Close",
                                "Quit on Close",
                                "Quit Echo when you close the window instead of \
                                         keeping it running in the system tray",
                                system.quit_on_close,
                                |draft| draft.system.quit_on_close = !draft.system.quit_on_close,
                                cx,
                            ))
                            .child(self.toggle_row(
                                "Automatic Updates",
                                "Automatic Updates",
                                if system.auto_update {
                                    UPDATES_ON
                                } else {
                                    UPDATES_OFF
                                },
                                system.auto_update,
                                |draft| draft.system.auto_update = !draft.system.auto_update,
                                cx,
                            ))
                            .child(self.updates_row(cx)),
                    ))
                    .child(
                        div()
                            .mx_auto()
                            .w_full()
                            .max_w(px(PAGE_WIDTH))
                            .px_6()
                            .pt_4()
                            .pb_6()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(theme::faint())
                            .child(version())
                            .child(
                                div()
                                    .id("release-notes")
                                    .cursor_pointer()
                                    .hover(|style| style.text_color(theme::text()))
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ReadNotes)))
                                    .child("Release notes"),
                            ),
                    ),
            )
            // after scroll container so bounds are laid out first
            .child(moved)
            // overlay outside scroll container so it does not scroll or shift child indices
            .when_some(bar, |settings, bar| {
                let offset = bar.offset;
                settings.child(
                    div()
                        .absolute()
                        .top(px(TOP_AIR))
                        .right_0()
                        .bottom_0()
                        .w(px(14.))
                        .child(bar.draw(cx.listener(
                            move |this, event: &MouseDownEvent, _, cx| {
                                this.drag = Some(ScrollDrag {
                                    from: event.position.y,
                                    offset,
                                });
                                cx.stop_propagation();
                            },
                        ))),
                )
            })
    }
}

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
    // strip hold flag since hold is determined by timer
    Hotkey::parse(&written).ok().map(Hotkey::keys)
}

// bindable mouse buttons
const MOUSE_BUTTONS: [MouseButton; 3] = [
    MouseButton::Middle,
    MouseButton::Navigate(gpui::NavigationDirection::Back),
    MouseButton::Navigate(gpui::NavigationDirection::Forward),
];

fn mouse_key(button: MouseButton) -> Option<&'static str> {
    match button {
        MouseButton::Middle => Some("Mouse3"),
        MouseButton::Navigate(gpui::NavigationDirection::Back) => Some("Mouse4"),
        MouseButton::Navigate(gpui::NavigationDirection::Forward) => Some("Mouse5"),
        MouseButton::Left | MouseButton::Right => None,
    }
}

fn is_key(hotkey: Hotkey, key: &str) -> bool {
    hotkey_from(false, false, false, false, key).is_some_and(|named| named.key == hotkey.key)
}

fn about_clip_length(seconds: u32) -> About {
    if seconds >= 120 {
        About::Caution("Longer clips will take longer to save")
    } else {
        About::Plain("")
    }
}

fn about_hotkey(key: Key, hotkeys: &Hotkeys) -> &'static str {
    let waits = key.of(hotkeys).waits_for(key.other().of(hotkeys));
    match (key, waits) {
        (Key::Clip, false) => "",
        (Key::Clip, true) => "Clips when the key is let go: holding it is the recording hotkey",
        (Key::Record, false) => "Hotkey to begin recording your game session",
        (Key::Record, true) => {
            "Hotkey to begin recording your game session. It acts when the key is \
             let go: holding it is the clip hotkey"
        }
    }
}

// rejects exact match with other hotkey, press vs hold on same key is allowed
fn taken(key: Key, hotkey: Hotkey, hotkeys: &Hotkeys) -> Option<String> {
    let other = key.other();
    (other.of(hotkeys) == hotkey).then(|| {
        format!(
            "{hotkey} is the {} already. Pick another key.",
            other.named()
        )
    })
}

fn level_of(slider: Slider) -> (u32, fn(&mut Config) -> &mut u32) {
    match slider {
        Slider::Sounds => (SOUND_VOLUME_MOST, |draft| &mut draft.sounds.volume),
        Slider::Mic => (MIC_LEVEL_MOST, |draft| &mut draft.audio.mic_volume),
        Slider::Bitrate => unreachable!("the bitrate is no level out of a hundred"),
    }
}

fn qualities(current: Height) -> Vec<Height> {
    let lines = match current {
        Height::Lines(lines) => offered(&RESOLUTIONS, lines),
        Height::Source => RESOLUTIONS.to_vec(),
    };
    let mut all: Vec<Height> = lines.into_iter().map(Height::Lines).collect();
    all.push(Height::Source);
    all
}

// includes custom config value sorted in place
fn offered(usual: &[u32], current: u32) -> Vec<u32> {
    let mut all = usual.to_vec();
    if !all.contains(&current) {
        all.push(current);
        all.sort_unstable();
    }
    all
}

fn limits(current: Option<u32>) -> Vec<Option<u32>> {
    let sizes = match current {
        Some(gb) => offered(&STORAGE_LIMITS, gb),
        None => STORAGE_LIMITS.to_vec(),
    };
    std::iter::once(None)
        .chain(sizes.into_iter().map(Some))
        .collect()
}

// digits only, no leading zero, capped at max length
fn typed(text: &str, key: &str) -> Typed {
    match key {
        "enter" => Typed::Done,
        "escape" => Typed::Cancel,
        "backspace" => {
            let mut text = text.to_owned();
            text.pop();
            Typed::Text(text)
        }
        digit
            if digit.len() == 1
                && digit.chars().all(|c| c.is_ascii_digit())
                && text.len() < LIMIT_DIGITS
                && !(text.is_empty() && digit == "0") =>
        {
            Typed::Text(format!("{text}{digit}"))
        }
        _ => Typed::Ignored,
    }
}

// returns (clips_fraction, other_used_fraction) of drive total
fn bar_parts(clips: u64, drive: Option<Drive>) -> (f32, f32) {
    let Some(drive) = drive else {
        return (0., 0.);
    };
    let part = |of: u64| (of as f64 / drive.total.max(1) as f64).min(1.) as f32;
    let used = drive.total.saturating_sub(drive.free);
    let clips = clips.min(used);
    (part(clips), part(used - clips))
}

// maps x offset to 0..=1 centered on knob
fn fraction_at(along: f32) -> f32 {
    ((along - SLIDER_KNOB / 2.) / (SLIDER_WIDTH - SLIDER_KNOB)).clamp(0., 1.)
}

fn bitrate_at(along: f32) -> u32 {
    let steps = (BITRATE_MOST - BITRATE_LEAST) / BITRATE_STEP;
    BITRATE_LEAST + (along * steps as f32).round() as u32 * BITRATE_STEP
}

fn open_games() -> Vec<String> {
    link::look().flatten().map_or_else(Vec::new, |status| {
        status.games.into_iter().map(|game| game.title).collect()
    })
}

// deduplicated open then library games, skipping already excluded and desktop
fn excludable(open: &[String], filed: &[String], excluded: &[String]) -> Vec<String> {
    let mut offered: Vec<String> = Vec::new();
    for game in open.iter().chain(filed) {
        let known = offered
            .iter()
            .chain(excluded)
            .any(|known| games::same(known, game));
        if !known && !games::same(game, games::DESKTOP) {
            offered.push(game.clone());
        }
    }
    offered
}

fn excluded_row(place: usize, game: &str, cx: &mut Context<Settings>) -> gpui::Div {
    let name: SharedString = game.to_owned().into();
    let game = game.to_owned();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(theme::muted())
                .truncate()
                .child(name),
        )
        .child(
            button(("excluded", place), "Remove", false).on_click(cx.listener(
                move |this, _, _, cx| {
                    let game = game.clone();
                    this.change(cx, move |draft| {
                        draft.games.excluded.retain(|excluded| *excluded != game);
                    });
                },
            )),
        )
}

// scroll offset to active section, interpolates bottom ones that cant reach the top
fn section_at(tops: &[f32], down: f32, most: f32, tall: f32) -> usize {
    // highest section top reachable at viewport top
    let reach = tops
        .iter()
        .copied()
        .filter(|top| *top <= most)
        .fold(0., f32::max);
    let line = if down <= reach || most - reach < 1. {
        down
    } else {
        reach + ((down - reach) / (most - reach)).min(1.) * (most + tall - reach)
    };
    // 1px tolerance for subpixel scroll landing
    tops.iter().rposition(|top| *top <= line + 1.).unwrap_or(0)
}

fn warning(what: impl Into<SharedString>) -> gpui::Div {
    div().pt_4().child(
        div()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(theme::problem())
            .text_sm()
            .child(what.into()),
    )
}

// top padding lives inside item so scroll_to_top_of_item keeps spacing
fn placed(section: gpui::Div) -> gpui::Div {
    div()
        .mx_auto()
        .w_full()
        .max_w(px(PAGE_WIDTH))
        .px_6()
        .pt_4()
        .child(section)
}

const UPDATES_ON: &str = "Echo will automatically update on launch";
const UPDATES_OFF: &str = concat!(
    "You will stay on v",
    env!("CARGO_PKG_VERSION"),
    " until you choose to update"
);

fn version() -> String {
    format!("v.{}", env!("CARGO_PKG_VERSION"))
}

fn section(which: Section) -> gpui::Div {
    let title = which.title();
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum About {
    Plain(&'static str),
    Caution(&'static str),
}

impl About {
    fn text(self) -> &'static str {
        match self {
            Self::Plain(text) | Self::Caution(text) => text,
        }
    }

    fn colour(self) -> gpui::Rgba {
        match self {
            Self::Plain(_) => theme::muted(),
            Self::Caution(_) => theme::caution(),
        }
    }
}

impl From<&'static str> for About {
    fn from(text: &'static str) -> Self {
        Self::Plain(text)
    }
}

fn row(name: &'static str, about: impl Into<About>, control: impl IntoElement) -> impl IntoElement {
    let about = about.into();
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
                .when(!about.text().is_empty(), |text| {
                    text.child(
                        div()
                            .text_xs()
                            .text_color(about.colour())
                            .child(about.text()),
                    )
                }),
        )
        .child(div().flex_none().child(control))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum H265 {
    Available,
    NoEncoder,
    NoDecoder,
}

impl H265 {
    fn available(self) -> bool {
        self == Self::Available
    }

    fn from_capabilities(can_encode: bool, can_decode: bool) -> Self {
        if !can_encode {
            Self::NoEncoder
        } else if !can_decode {
            Self::NoDecoder
        } else {
            Self::Available
        }
    }
}

fn codec_supported(said: Codec, h265: H265) -> Codec {
    if h265.available() { said } else { Codec::H264 }
}

fn about_codec(h265: H265) -> About {
    match h265 {
        H265::Available => About::Plain(
            "H.265 provides the best quality. Only use H.264 if you have compatibility issues",
        ),
        H265::NoEncoder => About::Caution("Your graphics card can't record H.265"),
        H265::NoDecoder => About::Caution("Windows has no H.265 decoder installed"),
    }
}

fn target_windows_supports(said: ClipTarget, borderless_capture: bool) -> ClipTarget {
    if borderless_capture {
        said
    } else {
        ClipTarget::Desktop
    }
}

fn about_target(borderless_capture: bool) -> About {
    if borderless_capture {
        About::Plain(
            "Hybrid lets you clip your desktop when a game isn't open, if a game is open it \
             only clips your game",
        )
    } else {
        About::Caution("Game only recording requires Windows 11")
    }
}

fn pc_audio_windows_supports(said: PcAudio, process_loopback: bool) -> PcAudio {
    if process_loopback || said != PcAudio::Game {
        said
    } else {
        PcAudio::All
    }
}

fn about_pc_audio(current: PcAudio, process_loopback: bool) -> About {
    if !process_loopback {
        About::Caution("Game only audio requires Windows 11")
    } else if current == PcAudio::All {
        About::Plain("You can switch clips to game only audio in the editor")
    } else {
        About::Plain("")
    }
}

pub fn hotkey_cap(hotkey: Hotkey) -> impl IntoElement {
    key_cap(hotkey.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pc_without_h265_encoder_or_decoder_has_h264_picked() {
        assert_eq!(H265::from_capabilities(true, true), H265::Available);
        assert_eq!(H265::from_capabilities(false, true), H265::NoEncoder);
        assert_eq!(H265::from_capabilities(false, false), H265::NoEncoder);
        assert_eq!(H265::from_capabilities(true, false), H265::NoDecoder);
        assert_eq!(codec_supported(Codec::H265, H265::NoEncoder), Codec::H264);
        assert_eq!(codec_supported(Codec::H265, H265::NoDecoder), Codec::H264);
        assert_eq!(codec_supported(Codec::H264, H265::NoDecoder), Codec::H264);
        assert_eq!(codec_supported(Codec::H265, H265::Available), Codec::H265);
        assert_eq!(codec_supported(Codec::H264, H265::Available), Codec::H264);
        assert_eq!(
            about_codec(H265::NoEncoder),
            About::Caution("Your graphics card can't record H.265")
        );
        assert_eq!(
            about_codec(H265::NoDecoder),
            About::Caution("Windows has no H.265 decoder installed")
        );
        assert!(matches!(about_codec(H265::Available), About::Plain(_)));
        // verify disabled choice builds without duplicate hover panic
        let _ = choice_off("codec", "H.265");
    }

    #[test]
    fn windows_10_greys_out_game_only_audio_and_switches_to_all() {
        assert_eq!(
            pc_audio_windows_supports(PcAudio::Game, false),
            PcAudio::All
        );
        assert_eq!(pc_audio_windows_supports(PcAudio::All, false), PcAudio::All);
        assert_eq!(pc_audio_windows_supports(PcAudio::Off, false), PcAudio::Off);
        assert_eq!(
            pc_audio_windows_supports(PcAudio::Game, true),
            PcAudio::Game
        );
        assert_eq!(
            about_pc_audio(PcAudio::All, false),
            About::Caution("Game only audio requires Windows 11")
        );
        assert_eq!(
            about_pc_audio(PcAudio::Off, false),
            About::Caution("Game only audio requires Windows 11")
        );
        assert_eq!(
            about_pc_audio(PcAudio::All, true),
            About::Plain("You can switch clips to game only audio in the editor")
        );
        assert_eq!(about_pc_audio(PcAudio::Game, true), About::Plain(""));
        let _ = choice_off("pc-audio", "Game Only");
    }

    #[test]
    fn windows_10_greys_out_game_only_and_hybrid_and_switches_to_entire_screen() {
        assert_eq!(
            target_windows_supports(ClipTarget::Game, false),
            ClipTarget::Desktop
        );
        assert_eq!(
            target_windows_supports(ClipTarget::Hybrid, false),
            ClipTarget::Desktop
        );
        assert_eq!(
            target_windows_supports(ClipTarget::Desktop, false),
            ClipTarget::Desktop
        );
        assert_eq!(
            target_windows_supports(ClipTarget::Game, true),
            ClipTarget::Game
        );
        assert_eq!(
            target_windows_supports(ClipTarget::Hybrid, true),
            ClipTarget::Hybrid
        );
        assert_eq!(
            about_target(false),
            About::Caution("Game only recording requires Windows 11")
        );
        assert!(matches!(
            about_target(true),
            About::Plain(text) if text.starts_with("Hybrid lets you clip your desktop")
        ));
        let _ = choice_off("target", "Game only");
        let _ = choice_off("target", "Hybrid");
    }

    #[test]
    fn check_for_updates_says_where_they_stand() {
        let version = SharedString::from("0.6.0");
        assert_eq!(
            Updates::of(true, true, Some(&version), true),
            Updates::Updating
        );
        assert_eq!(
            Updates::of(false, true, Some(&version), false),
            Updates::Checking
        );
        assert_eq!(
            Updates::of(false, false, Some(&version), true),
            Updates::Waiting(version.clone())
        );
        assert_eq!(Updates::of(false, false, None, true), Updates::UpToDate);
        assert_eq!(Updates::of(false, false, None, false), Updates::Unchecked);

        assert_eq!(
            Updates::Unchecked.button(),
            ("Check".into(), Some(UpdateAsked::Check))
        );
        assert_eq!(Updates::UpToDate.button().1, Some(UpdateAsked::Check));
        assert_eq!(Updates::Checking.button().1, None);
        assert_eq!(
            Updates::Waiting(version).button(),
            (
                "Restart to update (v0.6.0)".into(),
                Some(UpdateAsked::Apply)
            )
        );
        assert_eq!(Updates::Updating.button().1, None);
    }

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
    fn a_mouse_button_but_the_left_and_right_becomes_the_hotkey_it_names() {
        assert_eq!(mouse_key(MouseButton::Left), None);
        assert_eq!(mouse_key(MouseButton::Right), None);
        let names: Vec<_> = MOUSE_BUTTONS.into_iter().filter_map(mouse_key).collect();
        assert_eq!(names, ["Mouse3", "Mouse4", "Mouse5"]);
        for name in names {
            let hotkey = hotkey_from(true, false, false, false, name).unwrap();
            assert_eq!(hotkey.to_string(), format!("Ctrl+{name}"));
            assert!(hotkey.is_mouse() && is_key(hotkey, name));
        }
        let back = hotkey_from(false, false, false, false, "Mouse4").unwrap();
        assert!(!is_key(back, "Mouse5"));
    }

    #[test]
    fn each_hotkey_knows_the_other() {
        let hotkeys = Hotkeys::default();
        assert_eq!(Key::Clip.of(&hotkeys), hotkeys.clip);
        assert_eq!(Key::Record.of(&hotkeys), hotkeys.record);
        assert_eq!(Key::Clip.other(), Key::Record);
        assert_eq!(Key::Record.other().of(&hotkeys), hotkeys.clip);
        assert_eq!(Key::Clip.other().named(), "recording hotkey");
    }

    #[test]
    fn the_key_let_go_is_told_from_the_one_that_went_down() {
        let down = hotkey_from(false, true, false, false, "f7").unwrap();
        assert!(!down.hold, "a press names a key that is pressed");
        assert!(is_key(down, "f7"));
        assert!(!is_key(down, "f8"));
        assert!(!is_key(down, "alt"));
        assert!(!is_key(down, "backspace"));
        assert_eq!(down.held().to_string(), "Alt+F7 (Hold)");
    }

    #[test]
    fn a_pressed_key_that_is_also_the_other_held_says_it_acts_when_let_go() {
        let mut hotkeys = Hotkeys::default();
        let recording = about_hotkey(Key::Record, &hotkeys);
        assert_eq!(about_hotkey(Key::Clip, &hotkeys), "");
        hotkeys.record = hotkeys.clip.held();
        assert!(about_hotkey(Key::Clip, &hotkeys).contains("let go"));
        assert_eq!(about_hotkey(Key::Record, &hotkeys), recording);
        hotkeys.record = hotkeys.clip;
        hotkeys.clip = hotkeys.clip.held();
        assert_eq!(about_hotkey(Key::Clip, &hotkeys), "");
        let waits = about_hotkey(Key::Record, &hotkeys);
        assert!(waits.starts_with(recording) && waits.contains("let go"));
        hotkeys.record = hotkeys.clip;
        assert_eq!(about_hotkey(Key::Record, &hotkeys), recording);
    }

    #[test]
    fn a_key_that_is_the_other_hotkey_is_refused_unless_one_is_held() {
        let hotkeys = Hotkeys::default();
        let (clip, record) = (hotkeys.clip, hotkeys.record);
        assert_eq!(taken(Key::Clip, clip.held(), &hotkeys), None);
        assert_eq!(taken(Key::Record, record.held(), &hotkeys), None);
        assert_eq!(
            taken(Key::Record, clip, &hotkeys).as_deref(),
            Some("F7 is the clip hotkey already. Pick another key.")
        );
        assert_eq!(taken(Key::Record, clip.held(), &hotkeys), None);
        let held = Hotkeys {
            clip,
            record: record.held(),
        };
        assert_eq!(taken(Key::Clip, record, &held), None);
        assert_eq!(
            taken(Key::Clip, record.held(), &held).as_deref(),
            Some("Alt+F7 (Hold) is the recording hotkey already. Pick another key.")
        );
    }

    #[test]
    fn a_key_the_recorder_cannot_hear_is_no_hotkey() {
        assert!(hotkey_from(false, false, false, false, "backspace").is_none());
        assert!(hotkey_from(true, false, false, false, "control").is_none());
        assert!(hotkey_from(false, false, false, false, "").is_none());
    }

    #[test]
    fn the_sidebar_lists_the_sections_in_the_page_s_order() {
        for (place, section) in SECTIONS.into_iter().enumerate() {
            assert_eq!(section as usize, place, "{section:?}");
        }
        assert_eq!(SECTIONS[0], Section::Capture);
        assert_eq!(Section::System.title(), "System");
        assert_eq!(SECTIONS[SECTIONS.len() - 2], Section::Storage);
        assert_eq!(Section::Storage.title(), "Storage");
    }

    #[test]
    fn the_storage_limit_offers_no_limit_the_sizes_and_one_set_by_hand() {
        let sizes = |current| limits(current).into_iter().map(format::storage_limit);
        assert_eq!(
            sizes(None).collect::<Vec<_>>(),
            [
                "No limit", "50 GB", "100 GB", "250 GB", "500 GB", "1 TB", "2 TB"
            ]
        );
        assert_eq!(limits(Some(500)), limits(None));
        assert_eq!(
            sizes(Some(300)).collect::<Vec<_>>(),
            [
                "No limit", "50 GB", "100 GB", "250 GB", "300 GB", "500 GB", "1 TB", "2 TB"
            ]
        );
        assert_eq!(limits(Some(5000)).last(), Some(&Some(5000)));
    }

    #[test]
    fn a_limit_is_typed_in_digits_and_set_by_enter() {
        assert_eq!(typed("", "5"), Typed::Text("5".into()));
        assert_eq!(typed("5", "0"), Typed::Text("50".into()));
        assert_eq!(typed("50", "backspace"), Typed::Text("5".into()));
        assert_eq!(typed("", "backspace"), Typed::Text(String::new()));
        assert_eq!(typed("50", "enter"), Typed::Done);
        assert_eq!(typed("50", "escape"), Typed::Cancel);
        assert_eq!(typed("", "0"), Typed::Ignored);
        assert_eq!(typed("5", "a"), Typed::Ignored);
        assert_eq!(typed("5", "f5"), Typed::Ignored);
        assert_eq!(typed("5", "."), Typed::Ignored);
        assert_eq!(typed("999999", "9"), Typed::Ignored);
        assert_eq!(typed("99999", "9"), Typed::Text("999999".into()));
    }

    #[test]
    fn the_storage_bar_is_the_drive() {
        const GB: u64 = 1_000_000_000;
        let drive = Some(Drive {
            total: 1000 * GB,
            free: 400 * GB,
        });
        assert_eq!(bar_parts(100 * GB, drive), (0.1, 0.5));
        assert_eq!(bar_parts(0, drive), (0., 0.6));
        assert_eq!(bar_parts(100 * GB, None), (0., 0.));
        assert_eq!(bar_parts(900 * GB, drive), (0.6, 0.));
    }

    #[test]
    fn every_section_has_its_turn_as_the_page_goes_down() {
        // last two sections cannot reach viewport top
        let tops = [8., 250., 450., 700., 1000., 1300., 1600., 1750.];
        let (most, tall) = (1400., 700.);
        assert_eq!(section_at(&tops, 0., most, tall), 0);
        assert_eq!(section_at(&tops, 249.5, most, tall), 1);
        assert_eq!(section_at(&tops, most, most, tall), 7);
        for (section, top) in tops.iter().enumerate().take(6) {
            assert_eq!(section_at(&tops, *top, most, tall), section);
            if section < 5 {
                assert_eq!(section_at(&tops, top + 40., most, tall), section);
            }
        }
        assert_eq!(section_at(&tops, 1350., most, tall), 6);
        assert_eq!(section_at(&tops, 1390., most, tall), 7);
        let mut seen = vec![0];
        for down in 0..=1400 {
            let at = section_at(&tops, down as f32, most, tall);
            let last = *seen.last().unwrap();
            assert!(at == last || at == last + 1, "{last} then {at} at {down}");
            if at != last {
                seen.push(at);
            }
        }
        assert_eq!(seen, (0..tops.len()).collect::<Vec<_>>());
    }

    #[test]
    fn the_foot_says_the_version_as_the_workspace_has_it() {
        assert_eq!(version(), format!("v.{}", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn a_page_not_measured_or_all_in_view_is_at_its_first_section() {
        assert_eq!(section_at(&[], 0., 0., 0.), 0);
        assert_eq!(section_at(&[], 300., 1300., 700.), 0);
        assert_eq!(section_at(&[8., 250., 450.], 0., 0., 900.), 0);
        // transient overscroll after window resize
        assert_eq!(section_at(&[8., 250., 450.], 400., 300., 500.), 2);
        // max scroll lands exactly on a section top
        assert_eq!(section_at(&[8., 250., 450.], 250., 250., 300.), 1);
    }

    #[test]
    fn the_games_to_exclude_are_the_open_ones_then_the_ones_with_clips() {
        let named = |games: &[&str]| -> Vec<String> {
            games.iter().map(|game| (*game).to_owned()).collect()
        };
        let open = named(&["Call of Duty: Black Ops 7", "Mini Metro"]);
        // folder name strips invalid path chars
        let filed = named(&[
            "Battlefield 6",
            "Call of Duty Black Ops 7",
            "Desktop",
            "Wardogs",
        ]);
        assert_eq!(
            excludable(&open, &filed, &[]),
            [
                "Call of Duty: Black Ops 7",
                "Mini Metro",
                "Battlefield 6",
                "Wardogs"
            ]
        );
        assert_eq!(
            excludable(&open, &filed, &named(&["mini metro", "Wardogs"])),
            ["Call of Duty: Black Ops 7", "Battlefield 6"]
        );
        assert!(excludable(&[], &named(&["Desktop"]), &[]).is_empty());
    }

    #[test]
    fn a_value_written_by_hand_is_offered_in_its_place_among_the_usual_ones() {
        assert_eq!(offered(&[15, 30, 60], 30), [15, 30, 60]);
        assert_eq!(offered(&[15, 30, 60], 45), [15, 30, 45, 60]);
        assert_eq!(offered(&[15, 30, 60], 120), [15, 30, 60, 120]);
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
    fn the_bitrate_slider_moves_in_steps_of_five() {
        assert_eq!(bitrate_at(0.), 10);
        assert_eq!(bitrate_at(0.02), 10);
        assert_eq!(bitrate_at(0.04), 15);
        assert_eq!(bitrate_at(0.5), 55);
        assert_eq!(bitrate_at(1.), 100);
        assert_eq!(bitrate_at(15. / 90.), 25);
        assert_eq!(bitrate_at(40. / 90.), 50);
    }

    #[test]
    fn every_quality_offered_sets_a_bitrate_the_slider_has() {
        for height in qualities(Height::Source) {
            let bitrate = echo_core::config::Capture::bitrate_for(height)
                .expect("a bitrate for each quality");
            assert!((BITRATE_LEAST..=BITRATE_MOST).contains(&bitrate));
            assert_eq!((bitrate - BITRATE_LEAST) % BITRATE_STEP, 0);
        }
    }

    #[test]
    fn clip_length_warns_about_saving_time_from_two_minutes_up() {
        for seconds in [15, 30, 60, 119] {
            assert_eq!(about_clip_length(seconds), About::Plain(""));
        }
        for seconds in [120, 300, 1800] {
            assert_eq!(
                about_clip_length(seconds),
                About::Caution("Longer clips will take longer to save")
            );
        }
    }

    #[test]
    fn only_a_warning_under_a_setting_has_the_warning_colour() {
        assert_eq!(About::Caution("Careful").colour(), theme::caution());
        assert_eq!(About::from("What it does").colour(), theme::muted());
    }

    #[test]
    fn frame_rate_offers_the_five_rates_and_one_written_by_hand() {
        assert_eq!(offered(&FRAME_RATES, 60), [24, 30, 60, 120, 144]);
        assert_eq!(offered(&FRAME_RATES, 90), [24, 30, 60, 90, 120, 144]);
    }

    #[test]
    fn source_is_offered_last_after_any_height() {
        let lines = Height::Lines;
        let source = Height::Source;
        assert_eq!(
            qualities(source),
            [lines(720), lines(1080), lines(1440), source]
        );
        assert_eq!(
            qualities(lines(2160)),
            [lines(720), lines(1080), lines(1440), lines(2160), source]
        );
        assert_eq!(qualities(lines(1080)).len(), 4);
    }
}
