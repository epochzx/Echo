//! The settings screen. Every change is written to the settings file as it is made, and a
//! running recorder is told to read the file again.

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

/// Seconds. Over 30 s, the older part of the buffer is kept on the capture folder's drive.
const CLIP_LENGTHS: [u32; 9] = [15, 30, 60, 120, 300, 600, 900, 1200, 1800];
const BUFFERS: [Buffer; 2] = [Buffer::Memory, Buffer::Disk];
/// Lines in the picture, offered before Source. Choosing one sets the bitrate that goes
/// with it (`Capture::set_quality`).
const RESOLUTIONS: [u32; 3] = [720, 1080, 1440];
/// Frame rates offered.
const FRAME_RATES: [u32; 5] = [24, 30, 60, 120, 144];
const CODECS: [Codec; 2] = [Codec::H264, Codec::H265];
const PC_AUDIO: [PcAudio; 3] = [PcAudio::All, PcAudio::Game, PcAudio::Off];
const CLIP_TARGETS: [ClipTarget; 3] = [ClipTarget::Game, ClipTarget::Hybrid, ClipTarget::Desktop];
/// Gigabytes the storage limit offers, after No limit and before Custom.
const STORAGE_LIMITS: [u32; 6] = [50, 100, 250, 500, 1000, 2000];
/// The most digits a custom limit is typed with: up to 999,999 GB.
const LIMIT_DIGITS: usize = 6;
/// How long after a first look finds no H.265 the second is taken, which H.264 is saved on.
const CODEC_WAIT: Duration = Duration::from_secs(30);
/// Megabits per second: the slider's ends and the steps between them.
const BITRATE_LEAST: u32 = 10;
const BITRATE_MOST: u32 = 100;
/// Fine enough that the slider can be put back on 25, which 1080p sets.
const BITRATE_STEP: u32 = 5;
const MIC_LEVEL_MOST: u32 = 100;
const SOUND_VOLUME_MOST: u32 = 100;
const SLIDER_WIDTH: f32 = 220.;
const SLIDER_KNOB: f32 = 14.;
const PAGE_WIDTH: f32 = 820.;
const SIDEBAR_WIDTH: f32 = 150.;
/// How many boxes the page holds before its first section: the one for what is wrong.
const BOXES_BEFORE: usize = 1;
/// The air over the page's first card at its top, where the scrollbar starts: the box
/// for what is wrong's `pt_2`, then the `pt_4` over a warning or a section (`placed`).
const TOP_AIR: f32 = 24.;
/// A list that drops down: how wide its button is, how wide the list may grow past the
/// button for a long line (a sound device's name), and how tall it gets before it
/// scrolls. The list is as wide as its button unless a line needs more.
const LIST_BUTTON_WIDTH: f32 = 240.;
const LIST_WIDTH_MOST: f32 = 420.;
const LIST_HEIGHT: f32 = 320.;
/// Windows' icon for a list that drops down.
const CHEVRON_DOWN: &str = "\u{e70d}";

/// The settings that are set by dragging.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Bitrate,
    Mic,
    Sounds,
}

/// The hotkeys that are set by pressing the key.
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

    /// What the other key is called, in a sentence.
    fn named(self) -> &'static str {
        match self {
            Self::Clip => "clip hotkey",
            Self::Record => "recording hotkey",
        }
    }
}

/// The settings that are picked from a list that drops down.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    Length,
    Quality,
    FrameRate,
    Monitor,
    Output,
    Input,
    /// Not a setting picked but the games that can be added to those excluded.
    Exclude,
    /// The storage limit, whose last line has a size typed instead.
    Limit,
}

/// How much of the clip folder's drive the clips take, as last read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Usage {
    /// Bytes every clip and recording takes together.
    clips: u64,
    /// The drive, where Windows could say.
    drive: Option<Drive>,
}

/// A key pressed in the box a custom limit is typed in.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    /// What the box now holds.
    Text(String),
    /// Enter: the limit is what the box holds.
    Done,
    /// Escape: the box goes and nothing changes.
    Cancel,
    /// A key that types nothing here.
    Ignored,
}

/// One line of such a list: how it reads, whether it is the one picked, and what picking
/// it does to the settings.
type Line = (SharedString, bool, Rc<dyn Fn(&mut Config)>);

/// The titled blocks the page is in.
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

/// The sections in the order they are down the page, which is the sidebar's. ⚠️ The same
/// order as `Section`'s: a section is gone to by its number (`go_to`).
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
    /// The settings as the file has them.
    saved: Config,
    /// Why the file could not be read. Nothing is saved over a file like that.
    unreadable: Option<SharedString>,
    /// The settings as the screen has them. The same as `saved` but while a slider is
    /// being dragged, or when the file could not be written.
    draft: Config,
    /// The hotkey that is waiting for the key it becomes.
    capturing: Option<Key>,
    /// The key that has gone down for it and not yet come up, as a key that is pressed,
    /// and the wait that makes it one that is held (`hotkey::HOLD`). Dropped, the wait
    /// is over.
    pressing: Option<(Hotkey, Task<()>)>,
    /// What hears that key: one for each hotkey, in `Key`'s order.
    keys: [FocusHandle; 2],
    /// Each of those losing the keyboard, which ends its wait.
    _blurred: [Subscription; 2],
    /// Where each slider is on screen, for turning a mouse position into a value.
    sliders: [Rc<Cell<Bounds<Pixels>>>; 3],
    /// The slider being dragged. Its setting is saved when it is let go.
    sliding: Option<Slider>,
    /// The displays connected when the monitor list was last opened.
    displays: Vec<Display>,
    /// The sound devices Windows had when the settings were last shown or a list of them
    /// last opened: the ones that play, and the ones that record.
    outputs: Devices,
    inputs: Devices,
    /// The games that can be excluded, as last read: the ones open now, the one played
    /// first, and the ones with a folder of clips.
    games: (Vec<String>, Vec<String>),
    /// The list that is dropped down.
    listing: Option<List>,
    /// Where the button that opens each list is: its list hangs from it, and a click on it
    /// is not also taken as a click away from the list.
    list_buttons: [Rc<Cell<Bounds<Pixels>>>; 8],
    /// What the clips take of their drive, once read.
    usage: Option<Usage>,
    /// What a custom storage limit is being typed as, in gigabytes, while its box is up.
    typing: Option<String>,
    /// What hears the keys typed into that box, and its losing them, which puts it away.
    limit_box: FocusHandle,
    _limit_blurred: Subscription,
    /// How far down the page is, and where each of its boxes lies in it.
    scroll: ScrollHandle,
    /// The scrollbar's handle being dragged.
    drag: Option<ScrollDrag>,
    /// The middle button held over the page, moving it.
    autoscroll: Option<Autoscroll>,
    /// The section last clicked in the sidebar, until the page is scrolled by hand: the
    /// one the sidebar marks, even where the page ends before it reaches the top.
    picked: Option<Section>,
    /// Whether Windows starts the viewer as the user signs in, as Windows' own list of
    /// what it starts had it when the settings were last shown. Not in the settings file.
    startup: bool,
    /// Why the last change was not saved.
    problem: Option<SharedString>,
    /// Whether this PC can record and play H.265. Until that is known, it can.
    h265: H265,
    /// Whether this copy of Windows can record a game window without a yellow border (Windows 11).
    borderless_capture: bool,
    /// Whether this copy of Windows can isolate a single program's sound (Windows 11).
    process_loopback: bool,
    /// Where Echo's updates stand, as the viewer last said.
    updates: Updates,
    _devices: Task<()>,
    _games: Task<()>,
    _codecs: Task<()>,
    _usage: Task<()>,
}

/// The settings file was written.
pub struct Saved(pub Config);

impl EventEmitter<Saved> for Settings {}

/// Where Echo's updates stand, as the viewer has them: Check for Updates shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Updates {
    /// Not looked for since the window opened, and none waiting.
    #[default]
    Unchecked,
    Checking,
    /// Looked for, and there is nothing newer.
    UpToDate,
    /// This version is downloaded and waiting to be applied.
    Waiting(SharedString),
    /// Being applied: the window is about to go.
    Updating,
}

impl Updates {
    /// Where things stand, from the viewer's own state: applying first, then looking, then
    /// a version waiting, then whether a check found nothing.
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

    /// What Check for Updates' button says, and what a press on it asks: nothing while
    /// it looks or applies.
    fn button(&self) -> (SharedString, Option<UpdateAsked>) {
        match self {
            // Pressed again, it looks again.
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

/// Release notes pressed, at the page's foot: the viewer shows them in a box over it.
pub struct ReadNotes;

impl EventEmitter<ReadNotes> for Settings {}

/// A press on Check for Updates, for the viewer, which looks and applies.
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
        // A box that loses the keyboard, as to another window, stops waiting: a key that
        // went down in it would never be heard coming up, and would be taken for one that
        // is held. A click elsewhere on the page takes no keyboard: the box hears that
        // itself (`hotkey_row`).
        let _blurred = [Key::Clip, Key::Record].map(|key| {
            cx.on_blur(&keys[key as usize], window, move |this, _, cx| {
                if this.capturing == Some(key) {
                    this.capturing = None;
                    this.pressing = None;
                    cx.notify();
                }
            })
        });
        // So does the box a limit is typed in, which gives up what is typed (`limit_box`).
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
            // `ECHO_SHOW=monitors` opens with that list already down, for a look.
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

    /// Where Echo's updates stand now: the viewer says, as they change.
    pub fn show_updates(&mut self, updates: Updates, cx: &mut Context<Self>) {
        if self.updates != updates {
            self.updates = updates;
            cx.notify();
        }
    }

    /// Adds up what the clips take and asks how full their drive is, off the window's
    /// thread: the clip folder's disk may be asleep. The bar shows what it knew until the
    /// answer comes.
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

    /// Asks the graphics card's driver and Windows whether this PC can record and play
    /// H.265, off the window's thread. A PC that cannot has H.264 picked for it: the
    /// recorder falls back to H.264 anyway, and the settings then say what it records. It
    /// is shown at once, and saved only once a second look, a while later, has said the
    /// same: a driver being restarted or replaced has no encoder either, for a moment.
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

    /// Finds the games that can be excluded, off the window's thread: the clip folder's
    /// disk may be asleep. The list shows what it knew until the answer comes.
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

    /// The page is about to be shown: what it says of Windows may be out of date. The
    /// default sound device may be another by now, and starting with Windows may have
    /// been switched off in Windows' own settings.
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        // The page opens at its top.
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.picked = None;
        self.startup = system::starts_with_windows();
        self.read_devices(cx);
        self.read_codecs(cx);
        // Clips saved or deleted since change what they take.
        self.read_usage(cx);
    }

    /// Has Windows start the viewer as the user signs in, or no longer. The switch then
    /// shows what Windows' list says, whether or not the change was made.
    fn start_with_windows(&mut self, on: bool, cx: &mut Context<Self>) {
        self.problem = system::start_with_windows(on)
            .err()
            .map(|e| format!("Automatic startup was not changed: {e}").into());
        self.startup = system::starts_with_windows();
        cx.notify();
    }

    /// Asks Windows what sound devices there are, off the window's thread. The page shows
    /// what it knew until the answer comes.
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

    /// Drops a list down, or closes it if it is the one that is down.
    fn toggle_list(&mut self, which: List, cx: &mut Context<Self>) {
        self.listing = (self.listing != Some(which)).then_some(which);
        // What is connected may have changed since the list was last down.
        match self.listing {
            Some(List::Monitor) => self.displays = displays::connected(),
            Some(List::Output | List::Input) => self.read_devices(cx),
            Some(List::Exclude) => self.read_games(cx),
            Some(List::Length | List::Quality | List::FrameRate | List::Limit) | None => {}
        }
        cx.notify();
    }

    /// Brings a section to the top of the page, at once, or as near the top as the page's
    /// end lets it come. The first goes to the very top, which shows what is wrong too.
    fn go_to(&mut self, section: Section, cx: &mut Context<Self>) {
        // A list that is down hangs from where its button was.
        self.listing = None;
        self.picked = Some(section);
        self.scroll.scroll_to_top_of_item(match section {
            Section::Capture => 0,
            section => BOXES_BEFORE + section as usize,
        });
        cx.notify();
    }

    /// The page's scrollbar, as the page was last laid out, running from the first card's
    /// top down. `None` when it all fits.
    fn scrollbar(&self) -> Option<Scrollbar> {
        Scrollbar::new(
            self.scroll.bounds().size.height - px(TOP_AIR),
            -self.scroll.offset().y,
            self.scroll.max_offset().y,
        )
    }

    /// Moves the page with the scrollbar's handle. That is scrolling by hand, which
    /// `on_scroll` does not hear: what it does is done here.
    fn drag_scrollbar(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go somewhere the window did not see.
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

    /// The middle button going down over the page, which moves it while it is held. Not
    /// while a hotkey box waits, which takes the button, or while something is dragged.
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

    /// Moves the page while the middle button is held, by the time since the last frame.
    /// That is scrolling by hand, which `on_scroll` does not hear: what it does is done here.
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

    /// The section the sidebar marks: the one clicked, and once the page has been
    /// scrolled by hand the one it is at.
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

    /// The sections by name, down the window's left: a click brings the page to one.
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
        if self.unreadable.is_some() {
            return;
        }
        // Put back to what the file says: there is no change left that was not saved.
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

    /// A key going down while waiting for the new hotkey. Escape gives up; a key the
    /// recorder cannot listen for is ignored, so the wait goes on (`press`).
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
        // The key repeating as it is kept down is the press already heard, and one that
        // was down before the box was clicked is not a press at all.
        if event.is_held {
            return;
        }
        self.press(pressed.modifiers, &pressed.key, cx);
    }

    /// A mouse button going down, anywhere, while the box of `key` waits for the new
    /// hotkey: one a hotkey can be on is taken as a key is (`key_pressed`), and kept from
    /// moving the keyboard to whatever it went down on, which would end the wait. The
    /// left button and the right are left to the page.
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

    /// A key, or a mouse button, named `name` going down with `held` while waiting for
    /// the new hotkey. Not the hotkey yet: let go it is one that is pressed (`release`),
    /// and still down after `hotkey::HOLD` it is one that is held.
    fn press(&mut self, held: gpui::Modifiers, name: &str, cx: &mut Context<Self>) {
        let Some(hotkey) = hotkey_from(held.control, held.alt, held.shift, held.platform, name)
        else {
            return;
        };
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(hotkey::HOLD).await;
            let _ = this.update(cx, |this, cx| this.set_hotkey(hotkey.held(), cx));
        });
        // A key going down while another is still down takes its place.
        self.pressing = Some((hotkey, wait));
        cx.notify();
    }

    /// A key coming up while waiting for the new hotkey (`release`).
    fn key_released(&mut self, event: &KeyUpEvent, cx: &mut Context<Self>) {
        if self.pressing.is_some() {
            cx.stop_propagation();
        }
        self.release(&event.keystroke.key, cx);
    }

    /// A mouse button coming up, anywhere, while the box of `key` waits (`release`). The
    /// window has the mouse from when the button went down in it, so it is heard even
    /// let go outside it.
    fn mouse_released(&mut self, key: Key, button: MouseButton, cx: &mut Context<Self>) {
        if self.capturing != Some(key) {
            return;
        }
        if let Some(name) = mouse_key(button) {
            self.release(name, cx);
        }
    }

    /// A key or a mouse button named `name` coming up while waiting for the new hotkey:
    /// the one that went down for it, let go before it had been held, is the hotkey as one
    /// that is pressed.
    fn release(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some((hotkey, _)) = &self.pressing else {
            return;
        };
        // Told by the key alone: the modifiers may have been let go first.
        if is_key(*hotkey, name) {
            let hotkey = *hotkey;
            self.set_hotkey(hotkey, cx);
        }
    }

    /// Ends the wait with the hotkey it was for set to this, pressed or held. One that
    /// is the other hotkey already is refused (`taken`).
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
            Slider::Mic | Slider::Sounds => {
                let (most, level) = level_of(slider);
                let wanted = (along * most as f32).round() as u32;
                if wanted != *level(&mut self.draft) {
                    self.change(cx, |draft| *level(draft) = wanted);
                }
            }
        }
    }

    /// A slider with its knob `along` the way from 0 to 1, and what it is set to before it,
    /// so the slider itself ends where every other row's control ends.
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
            // The key that is down, until it is let go or has been held.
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
            // A mouse button is heard wherever it goes down and comes up (`mouse_pressed`).
            .capture_any_mouse_down(cx.listener(move |this, event, window, cx| {
                this.mouse_pressed(key, event, window, cx);
            }))
            .on_mouse_down_out(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if mouse_key(event.button).is_some() {
                        this.mouse_pressed(key, event, window, cx);
                    } else if this.capturing == Some(key) {
                        // A click away gives up. It still does what it does where it landed.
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

    /// What the clips take, over a bar across the section that is their drive: the clips,
    /// what else is on it, and what is free, whatever the limit. Under it, a key to the
    /// bar's colours on the left, what the drive has free on the right, and under those a
    /// word when the clips are past the limit.
    fn storage_bar(&self) -> impl IntoElement {
        // A dot of the bar's colour before what it stands for.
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
                // On the track that is the free part, everything used as one rounded
                // bar from the left, and the clips' rounded bar laid over its start.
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

    /// The box a storage limit is typed in, in gigabytes, where the list's button was.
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
            // A click away puts the box away, and what is typed with it: a size only
            // counts once Enter is pressed, so one half typed is never set.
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

    /// A setting picked from a list that drops down: a button saying what is picked and,
    /// while the list is down, the lines to pick from. The list hangs from the button's
    /// right end, over everything else, and is moved up where the window has no room
    /// under the button.
    fn list(
        &self,
        which: List,
        label: String,
        lines: Vec<Line>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.list_with(which, label, lines, false, cx)
    }

    /// A list that drops down, as `list` makes one, with a last line "Custom…" when
    /// `custom`: picking it puts up the box a storage limit is typed in.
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
                                        // A click on the button closes the list itself.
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

    /// Puts up the box a storage limit is typed in, in the list's place, empty and
    /// taking the keys.
    fn type_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.listing = None;
        self.typing = Some(String::new());
        window.focus(&self.limit_box, cx);
        cx.notify();
    }

    /// A key pressed in the box a storage limit is typed in (`typed`). Enter sets the
    /// limit to what is typed; Enter with nothing typed, or Escape, puts the box away.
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
                // The primary display is kept as "the primary one", so the setting
                // follows it if Windows is told to use another.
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

    /// The playback device or the microphone that is recorded: Windows' default, named,
    /// or one of the devices that can be used now.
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

    /// A level out of a hundred, on a slider: the microphone's, or the sounds'.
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

    /// The games that are never taken for games: a list of the ones that can be added to
    /// them. The ones excluded follow it, a row each ([`excluded_row`]).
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
            // Picking it changes nothing, so nothing is saved.
            lines.push(("No games to add".into(), false, Rc::new(|_| {})));
        }
        row(
            "Excluded games",
            "Never detects these as games. They will still appear normally in clips or recordings",
            self.list(List::Exclude, "Add a game".to_owned(), lines, cx),
        )
    }

    /// One of the settings that is on or off, and whether it is on. `flip` turns it on or
    /// off in the settings.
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

    /// Looks for an update when pressed, and applies the one it finds: the viewer does both
    /// ([`UpdateAsked`]), and says where they stand ([`Settings::show_updates`]).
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
        // A list that is down before its button has ever been drawn has nowhere to hang
        // from yet: drawn again next frame, it has.
        if self
            .listing
            .is_some_and(|list| self.list_buttons[list as usize].get().size.width <= px(0.))
        {
            window.request_animation_frame();
        }
        // The bar is worked out from where the page was last laid out. Laying it out can
        // move it after that (the first frame, a jump from the sidebar, which GPUI makes
        // then, a resize): `moved` sees it and has the page drawn again. The middle button
        // held moves it first.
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
                        // Let go somewhere the window did not see.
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
                    // A list that is down hangs from where its button was: it is closed
                    // when the page moves under it. The sidebar goes back to marking the
                    // section the page is at.
                    .on_scroll(cx.listener(|this, _, _, cx| {
                        this.listing = None;
                        this.picked = None;
                        cx.notify();
                    }))
                    // ⚠️ The sidebar goes to a section by its place among these boxes:
                    // what is wrong first (`BOXES_BEFORE`), there even when nothing is,
                    // then a box a section in `SECTIONS`' order.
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
                        // What holds for clips and recordings alike.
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
                    // The page's foot: which version of Echo this is, a link to every
                    // version's notes, and the air under it.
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
            // After the scrolling box, so it is laid out by the time this looks.
            .child(moved)
            // Over the page's right edge, which is the window's, from the first card's top
            // down: outside the scrolling box, so it neither scrolls away nor counts among
            // its boxes.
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
    // The window's names for keys are never one that is held: that is told by the wait.
    Hotkey::parse(&written).ok().map(Hotkey::keys)
}

/// The mouse buttons a hotkey can be on, as the window tells of them.
const MOUSE_BUTTONS: [MouseButton; 3] = [
    MouseButton::Middle,
    MouseButton::Navigate(gpui::NavigationDirection::Back),
    MouseButton::Navigate(gpui::NavigationDirection::Forward),
];

/// The name a hotkey is written with for a mouse button the window tells of. `None` for
/// the left and the right, which are never a hotkey.
fn mouse_key(button: MouseButton) -> Option<&'static str> {
    match button {
        MouseButton::Middle => Some("Mouse3"),
        MouseButton::Navigate(gpui::NavigationDirection::Back) => Some("Mouse4"),
        MouseButton::Navigate(gpui::NavigationDirection::Forward) => Some("Mouse5"),
        MouseButton::Left | MouseButton::Right => None,
    }
}

/// Whether a key the window names is the hotkey's own key, whatever modifiers go with it.
fn is_key(hotkey: Hotkey, key: &str) -> bool {
    hotkey_from(false, false, false, false, key).is_some_and(|named| named.key == hotkey.key)
}

/// What Clip length says under its name: nothing under two minutes, and a word that
/// longer clips take longer to save from two minutes up.
fn about_clip_length(seconds: u32) -> About {
    if seconds >= 120 {
        About::Caution("Longer clips will take longer to save")
    } else {
        About::Plain("")
    }
}

/// What a hotkey's row says under its name. One that is pressed while its keys, held,
/// are the other hotkey says that it acts as the key is let go (`Hotkey::waits_for`).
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

/// Why a hotkey cannot be set to this: it is the other hotkey already, and the recorder
/// would hear it as the clip key alone. The other's keys held, or pressed where the
/// other is held, are not the other: the recorder tells them apart as the key comes up.
fn taken(key: Key, hotkey: Hotkey, hotkeys: &Hotkeys) -> Option<String> {
    let other = key.other();
    (other.of(hotkeys) == hotkey).then(|| {
        format!(
            "{hotkey} is the {} already. Pick another key.",
            other.named()
        )
    })
}

/// For a slider of a level out of a hundred: the most it goes to, and the setting it sets.
fn level_of(slider: Slider) -> (u32, fn(&mut Config) -> &mut u32) {
    match slider {
        Slider::Sounds => (SOUND_VOLUME_MOST, |draft| &mut draft.sounds.volume),
        Slider::Mic => (MIC_LEVEL_MOST, |draft| &mut draft.audio.mic_volume),
        Slider::Bitrate => unreachable!("the bitrate is no level out of a hundred"),
    }
}

/// The qualities the Quality row offers: the usual heights, one written into the file by
/// hand among them, and Source last.
fn qualities(current: Height) -> Vec<Height> {
    let lines = match current {
        Height::Lines(lines) => offered(&RESOLUTIONS, lines),
        Height::Source => RESOLUTIONS.to_vec(),
    };
    let mut all: Vec<Height> = lines.into_iter().map(Height::Lines).collect();
    all.push(Height::Source);
    all
}

/// The values a row offers: the `usual` ones, and `current` among them in its place if
/// it is none of those. A value written into the file by hand is shown too, so it can be
/// seen and kept.
fn offered(usual: &[u32], current: u32) -> Vec<u32> {
    let mut all = usual.to_vec();
    if !all.contains(&current) {
        all.push(current);
        all.sort_unstable();
    }
    all
}

/// The storage limits the list offers: No limit, the usual sizes, and one typed or
/// written into the file by hand among them. "Custom…" follows them (`list_with`).
fn limits(current: Option<u32>) -> Vec<Option<u32>> {
    let sizes = match current {
        Some(gb) => offered(&STORAGE_LIMITS, gb),
        None => STORAGE_LIMITS.to_vec(),
    };
    std::iter::once(None)
        .chain(sizes.into_iter().map(Some))
        .collect()
}

/// What a key, as the window names it, does in the box a storage limit is typed in,
/// which holds `text`: digits only, no more than `LIMIT_DIGITS`, never a 0 first.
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

/// How much of the storage bar, which is the clips' drive, is the clips, and how much the
/// rest of what is on it, each from 0 to 1. The storage limit has no part in it. Neither
/// without a drive.
fn bar_parts(clips: u64, drive: Option<Drive>) -> (f32, f32) {
    let Some(drive) = drive else {
        return (0., 0.);
    };
    let part = |of: u64| (of as f64 / drive.total.max(1) as f64).min(1.) as f32;
    let used = drive.total.saturating_sub(drive.free);
    let clips = clips.min(used);
    (part(clips), part(used - clips))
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

/// The titles of the games the running recorder says are open, the one played first.
fn open_games() -> Vec<String> {
    link::look().flatten().map_or_else(Vec::new, |status| {
        status.games.into_iter().map(|game| game.title).collect()
    })
}

/// The games that can be added to those excluded: the ones open now, then every game
/// with a folder of clips. None twice, none that is excluded already, and not the
/// desktop, which clips of the whole display are filed under and which is no game.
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

/// One of the games excluded, and the button that has it be a game again.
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

/// Which section the page is at: scrolled `down` of the `most` it can go, in a window
/// `tall`, with the sections' boxes starting at `tops` down the page. It is the section
/// at the window's top, which is the one a click in the sidebar has just brought there.
/// Past the last section the page can bring to the top, the rest have their turn on
/// what is left of the way down: the last section begun above a line that goes from the
/// window's top to its foot over that stretch. The first where nothing is known yet.
fn section_at(tops: &[f32], down: f32, most: f32, tall: f32) -> usize {
    // As far down as the page is when the last section it can bring to the top is there.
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
    // A pixel's grace: a section brought to the top may lie a hair under it.
    tops.iter().rposition(|top| *top <= line + 1.).unwrap_or(0)
}

/// Something wrong, said at the top of the page.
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

/// A section in its place down the page: in the middle, no wider than the page, with the
/// air over it inside its own box, so that brought to the window's top it keeps that air.
fn placed(section: gpui::Div) -> gpui::Div {
    div()
        .mx_auto()
        .w_full()
        .max_w(px(PAGE_WIDTH))
        .px_6()
        .pt_4()
        .child(section)
}

/// What Automatic Updates says under its name, on and off.
const UPDATES_ON: &str = "Echo will automatically update on launch";
const UPDATES_OFF: &str = concat!(
    "You will stay on v",
    env!("CARGO_PKG_VERSION"),
    " until you choose to update"
);

/// Which version of Echo this is, as the page's foot says it.
fn version() -> String {
    format!("v.{}", env!("CARGO_PKG_VERSION"))
}

/// A titled block of settings.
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

/// The line under a setting's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum About {
    /// What the setting does, or a tip.
    Plain(&'static str),
    /// A warning: something this PC cannot do, or what the choice made costs.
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

/// One setting: what it is on the left, the control on the right. `about` is a line under
/// the name, left out when empty.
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

/// Whether this PC can record and play H.265.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum H265 {
    /// Both a hardware encoder and a Windows decoder are present.
    Available,
    /// The graphics card has no hardware H.265 encoder.
    NoEncoder,
    /// The card can encode H.265, but Windows has no H.265 decoder installed.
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

/// The codec the settings are to say, given the one they say and whether this PC can
/// record and play H.265.
fn codec_supported(said: Codec, h265: H265) -> Codec {
    if h265.available() { said } else { Codec::H264 }
}

/// What Codec says under its name.
fn about_codec(h265: H265) -> About {
    match h265 {
        H265::Available => About::Plain(
            "H.265 provides the best quality. Only use H.264 if you have compatibility issues",
        ),
        H265::NoEncoder => About::Caution("Your graphics card can't record H.265"),
        H265::NoDecoder => About::Caution("Windows has no H.265 decoder installed"),
    }
}

/// The capture target the settings are to say, given the one they say and whether this
/// copy of Windows supports borderless window capture (Windows 11).
fn target_windows_supports(said: ClipTarget, borderless_capture: bool) -> ClipTarget {
    if borderless_capture {
        said
    } else {
        ClipTarget::Desktop
    }
}

/// What Capture target says under its name.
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

/// The PC audio mode the settings are to say, given the one they say and whether this
/// copy of Windows supports per-process loopback (Windows 11).
fn pc_audio_windows_supports(said: PcAudio, process_loopback: bool) -> PcAudio {
    if process_loopback || said != PcAudio::Game {
        said
    } else {
        PcAudio::All
    }
}

/// What Record Audio says under its name.
fn about_pc_audio(current: PcAudio, process_loopback: bool) -> About {
    if !process_loopback {
        About::Caution("Game only audio requires Windows 11")
    } else if current == PcAudio::All {
        About::Plain("You can switch clips to game only audio in the editor")
    } else {
        About::Plain("")
    }
}

/// Shown in the top bar beside the hotkey.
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
        // The greyed-out button is built without a window, and without GPUI refusing a
        // second hover style.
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
        // Applying outranks looking, which outranks a version waiting.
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
        // Up to date looks again when pressed.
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
        // Whatever has become of the modifiers by then.
        assert!(is_key(down, "f7"));
        assert!(!is_key(down, "f8"));
        assert!(!is_key(down, "alt"));
        assert!(!is_key(down, "backspace"));
        // Kept down, it is the same keys with the mark after them.
        assert_eq!(down.held().to_string(), "Alt+F7 (Hold)");
    }

    #[test]
    fn a_pressed_key_that_is_also_the_other_held_says_it_acts_when_let_go() {
        let mut hotkeys = Hotkeys::default();
        let recording = about_hotkey(Key::Record, &hotkeys);
        assert_eq!(about_hotkey(Key::Clip, &hotkeys), "");
        // F7 clips, and held it records: only the clip key's row says more.
        hotkeys.record = hotkeys.clip.held();
        assert!(about_hotkey(Key::Clip, &hotkeys).contains("let go"));
        assert_eq!(about_hotkey(Key::Record, &hotkeys), recording);
        // And the other way round.
        hotkeys.record = hotkeys.clip;
        hotkeys.clip = hotkeys.clip.held();
        assert_eq!(about_hotkey(Key::Clip, &hotkeys), "");
        let waits = about_hotkey(Key::Record, &hotkeys);
        assert!(waits.starts_with(recording) && waits.contains("let go"));
        // Both held, or other keys, neither waits.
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
        // The other's keys held are another hotkey, and so are they pressed where
        // the other is held.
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
        // A section is gone to by its number, so the list must count as the sections do.
        for (place, section) in SECTIONS.into_iter().enumerate() {
            assert_eq!(section as usize, place, "{section:?}");
        }
        assert_eq!(SECTIONS[0], Section::Capture);
        assert_eq!(Section::System.title(), "System");
        // Storage comes just before System, which stays last.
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
        // A size typed or written by hand is shown in its place, so it can be seen.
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
        // Nothing but digits, never a 0 first, never past six.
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
        // The clips and then the rest of what is on the drive, whatever the limit.
        assert_eq!(bar_parts(100 * GB, drive), (0.1, 0.5));
        assert_eq!(bar_parts(0, drive), (0., 0.6));
        assert_eq!(bar_parts(100 * GB, None), (0., 0.));
        // Clips that count for more than the drive says is used fill no more than that.
        assert_eq!(bar_parts(900 * GB, drive), (0.6, 0.));
    }

    #[test]
    fn every_section_has_its_turn_as_the_page_goes_down() {
        // A page 2100 tall in a window 700 tall: the last two sections start further
        // down than the page can go, and are never at the window's top.
        let tops = [8., 250., 450., 700., 1000., 1300., 1600., 1750.];
        let (most, tall) = (1400., 700.);
        assert_eq!(section_at(&tops, 0., most, tall), 0);
        assert_eq!(section_at(&tops, 249.5, most, tall), 1);
        assert_eq!(section_at(&tops, most, most, tall), 7);
        // A section a click brought to the top is the one marked, and still is a turn
        // of the wheel later, but for the last of them: the rest follow it closely.
        for (section, top) in tops.iter().enumerate().take(6) {
            assert_eq!(section_at(&tops, *top, most, tall), section);
            if section < 5 {
                assert_eq!(section_at(&tops, top + 40., most, tall), section);
            }
        }
        // The two the page ends too soon for share what is left of the way down.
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
        // The whole page shows: there is nowhere to go.
        assert_eq!(section_at(&[8., 250., 450.], 0., 0., 900.), 0);
        // Scrolled past the end for a moment, as a window made taller leaves it.
        assert_eq!(section_at(&[8., 250., 450.], 400., 300., 500.), 2);
        // The page ends with a section at the very top: there is no way left for the
        // ones under it, which are marked only when clicked.
        assert_eq!(section_at(&[8., 250., 450.], 250., 250., 300.), 1);
    }

    #[test]
    fn the_games_to_exclude_are_the_open_ones_then_the_ones_with_clips() {
        let named = |games: &[&str]| -> Vec<String> {
            games.iter().map(|game| (*game).to_owned()).collect()
        };
        let open = named(&["Call of Duty: Black Ops 7", "Mini Metro"]);
        // A game's folder of clips has lost what Windows forbids in a name.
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
        // One excluded already is not offered again, however it is spelled.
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
        // Both of the bitrates a display starts with are on it.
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
