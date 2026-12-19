use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use echo_core::library::{ClipFile, Library};
use echo_core::mp4::Muted;
use echo_core::tracks;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    Anchor, Bounds, Context, CursorStyle, EventEmitter, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, RenderImage, ScrollDelta,
    ScrollEvent, SharedString, Subscription, Task, WeakEntity, Window, anchored, canvas, deferred,
    div, img, point, prelude::*, px, relative,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;

use crate::crop::{self, Area, Grip as CropGrip};
use crate::mutes::Settled;
use crate::sharing::SHARING_VIOLATION;
use crate::video::{Happened, Video};
use crate::volume::{self, Volume};
use crate::widgets::{
    ClipAction, Compression, button, button_off, checkbox, clip_menu, dots_in, icon, icon_by_words,
    list_box, toast,
};
use crate::zoom::Zoom;
use crate::{compress, favourites, files, filmstrip, format, mutes, theme, trim, work};

// trim bar height and handle width
const BAR: f32 = 56.;
const GRIP: f32 = 10.;
// time ruler height and gap
const RULER: f32 = 18.;
const RULER_GAP: f32 = 4.;
// playhead tab (width, height)
const TAB: (f32, f32) = (12., 15.);
// bookmark marker (line width, dot diameter)
const BOOKMARK: (f32, f32) = (2., 8.);
// track horizontal inset, padding plus both handles
const BAR_INSET: f32 = 2. * 16. + 2. * GRIP;
// fallback aspect ratio before metadata loads
const USUAL_SHAPE: f32 = 16. / 9.;
// handle grab hit slop in px
const REACH: f32 = 4.;
// min trim span in seconds
const SHORTEST: f64 = 0.5;
// edge snap epsilon in seconds
const UNMOVED: f64 = 0.05;
// timeout before treating pending seek as complete
const SEEK_PATIENCE: Duration = Duration::from_secs(1);

const PLAY: &str = "\u{e768}";
const PAUSE: &str = "\u{e769}";
const BACK: &str = "\u{e72b}";
// zoom glyph and baseline alignment offset
const ZOOM: &str = "\u{e8a3}";
const ZOOM_DROP: f32 = 1.5;
// fullscreen icon (size, arm, stroke)
const CORNERS: (f32, f32, f32) = (14., 5., 1.5);
// crop icon (size, overhang, stroke)
const CROP_ICON: (f32, f32, f32) = (17., 3., 1.5);
// fullscreen bar height, idle hide delay, seek knob size
const FULL_BAR: f32 = 48.;
const BAR_STAYS: Duration = Duration::from_millis(2500);
const SEEK_KNOB: f32 = 12.;
// crop edge grab slop in window px
const CROP_REACH: f32 = 10.;
// min drag distance in px before click becomes pan
const DRAG_FROM: f32 = 3.;
const CHEVRON_UP: &str = "\u{e70e}";
pub const SPEAKER: &str = "\u{e767}";
pub const SPEAKER_OFF: &str = "\u{e74f}";
pub const MICROPHONE: &str = "\u{e720}";
pub const MICROPHONE_OFF: &str = "\u{ec54}";
const CONTROLLER: &[u8] = include_bytes!("../assets/controller.svg");
const DISCORD: &[u8] = include_bytes!("../assets/discord.svg");
// crossed-circle overlay glyph for muted discord
const CROSSED: &str = "\u{e733}";

pub fn controller_icon(size: f32, color: impl Into<gpui::Hsla>) -> gpui::Svg {
    gpui::svg()
        .data(CONTROLLER)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

pub fn discord_logo(size: f32, color: impl Into<gpui::Hsla>) -> gpui::Svg {
    gpui::svg()
        .data(DISCORD)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

// behind masks logo corner under crossed badge
pub fn discord_off(
    size: f32,
    color: impl Into<gpui::Hsla>,
    behind: impl Into<gpui::Fill>,
) -> gpui::Div {
    let color = color.into();
    div()
        .relative()
        .flex_none()
        .child(discord_logo(size, color))
        .child(
            div()
                .absolute()
                .right(px(-size * 0.15))
                .bottom(px(-size * 0.15))
                .rounded_full()
                .bg(behind)
                .text_color(color)
                .child(icon(CROSSED).text_size(px(size * 0.55))),
        )
}
// retries for writing mute metadata while file handle closes
const WRITE_TRIES: u32 = 10;
const WRITE_WAIT: Duration = Duration::from_millis(50);
// retries waiting for file unlock before recycling
const FREE_TRIES: u32 = 10;
const FREE_WAIT: Duration = Duration::from_millis(100);
// fallback delay to reveal video if first-frame event never fires
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(250);
// poster overlap delay after video hwnd appears
const POSTER_STAYS: Duration = Duration::from_millis(100);
// retry delay when another process locks clip during mute write
const HELD_WAIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    All,
    Game,
    Mic,
    Discord,
}

impl Source {
    fn bit(self) -> u8 {
        match self {
            Source::All => tracks::PC,
            Source::Game => tracks::GAME,
            Source::Mic => tracks::MIC,
            Source::Discord => tracks::DISCORD,
        }
    }
}

// toggles source; pc audio and game-only are mutually exclusive when both exist
fn switched(mut muted: Muted, available: u8, source: Source) -> Muted {
    let both = available & (tracks::PC | tracks::GAME) == (tracks::PC | tracks::GAME);
    match source {
        Source::All => {
            if both {
                let on = !muted.game && !muted.game_only;
                muted.game = on;
                muted.game_only = false;
            } else {
                muted.game = !muted.game;
                muted.game_only = false;
            }
        }
        Source::Game => {
            if both {
                let on = !muted.game && muted.game_only;
                muted.game = on;
                muted.game_only = !on;
            } else {
                muted.game = !muted.game;
                muted.game_only = false;
            }
        }
        Source::Mic => muted.mic = !muted.mic,
        Source::Discord => muted.discord = !muted.discord,
    }
    muted
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Heard {
    // 0-based audio track indices
    Tracks(Vec<usize>),
    Nothing,
}

fn heard(held: &[u8], muted: u8) -> Heard {
    tracks::heard(held, muted).map_or(Heard::Nothing, Heard::Tracks)
}

// per-track source masks if clip has multiple audio tracks
fn held_apart(tracks: &[(bool, bool)], marked: Option<Vec<u8>>) -> Option<Vec<u8>> {
    let count = tracks.iter().filter(|(sound, _)| *sound).count();
    tracks::held(count, marked).filter(|held| held.len() > 1)
}

pub enum Event {
    Closed,
    // clip written, replaced, or deleted
    Changed(PathBuf),
    // clip closed with unwritten mute state
    Left(PathBuf, Muted),
    // mute state flushed to file while playing
    Muted(PathBuf),
    Compress(ClipFile, Muted),
    // clip, active mute state, and optional trim range
    SaveAudio(ClipFile, Muted, Option<(Duration, Duration)>),
    Favourited,
    // handled by root so crop survives closing player
    Crop(ClipFile, crop::Asked, compress::Stop),
    // handled by root so trim survives closing player
    Save(ClipFile, trim::Asked),
    // handled by root so restore survives closing player
    Restore(PathBuf),
}

// restore saved trim handles if they still fit duration
fn handles_in(kept: Option<(f64, f64)>, length: f64) -> (f64, f64) {
    match kept {
        Some((start, end)) if start < end && end <= length + UNMOVED => (start, end.min(length)),
        _ => (0., length),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grip {
    Start,
    End,
    Playhead,
}

pub struct Player {
    clip: ClipFile,
    library: Library,
    video: Option<Rc<Video>>,
    plays_when_ready: bool,
    // seconds, 0 until engine loads
    length: f64,
    // trim bounds in seconds
    start: f64,
    end: f64,
    // pending trim handles to restore after reopen
    handles: Option<(f64, f64)>,
    // playhead position in seconds
    at: f64,
    playing: bool,
    // per-track source bitmasks once loaded
    apart: Option<Vec<u8>>,
    // active mute state
    muted: Muted,
    // mute state last confirmed on disk
    said: Muted,
    // pending live flush of mute state to file
    unwritten: bool,
    // file lock preventing delete or replace while open
    kept: Option<mutes::Kept>,
    // active mute-write lease
    writing: Option<mutes::Leave>,
    // true once track layout read from engine's open file
    mapped: bool,
    compressed: bool,
    // true if trimmed, compressed, or cropped
    edited: bool,
    compressing: bool,
    compressing_elsewhere: bool,
    // clip-save timestamps in seconds for session recordings
    bookmarks: Vec<f64>,
    // engine confirmed playback active
    rolling: bool,
    // deferred track switch waiting for playback to start
    sound_due: bool,
    // timestamp of in-flight seek, engine handles one at a time
    seeking: Option<Instant>,
    // queued seek target while one is in flight
    wanted: Option<f64>,
    holding: Option<Grip>,
    // resume playback after releasing playhead drag
    plays_on: bool,
    track: Rc<Cell<Bounds<Pixels>>>,
    // filmstrip thumbnails along trim bar
    strip: Vec<Option<Arc<RenderImage>>>,
    // active filmstrip decoder holding file handle
    making: Option<filmstrip::Making>,
    saving: bool,
    deleting: bool,
    // video hwnd hidden while overlay covers it
    covered: bool,
    // video hwnd stays hidden until first frame renders
    first_frame: bool,
    // gallery thumbnail shown until first frame, owned by gallery so never dropped here
    poster: Option<Arc<RenderImage>>,
    // mp4 metadata duration in seconds, shown until engine loads
    said_length: f64,
    // fallback timer to show video if first frame never arrives
    _first_frame: Task<()>,
    // clears poster shortly after video hwnd appears
    _poster: Task<()>,
    menu: bool,
    menu_button: Rc<Cell<Bounds<Pixels>>>,
    // mutually exclusive with menu, video hwnd supports one cutout
    sounds_list: bool,
    sounds_button: Rc<Cell<Bounds<Pixels>>>,
    // playback-only volume, never written to clip
    volume: Volume,
    over_volume: bool,
    sliding: bool,
    slider: Rc<Cell<Bounds<Pixels>>>,
    // crop rect in source pixels
    crop: Option<Area>,
    // display dimensions from mp4 metadata, avoids coded padding rows
    picture_size: Option<(u32, u32)>,
    cropping: bool,
    // active crop drag: grip, initial area, mouse start
    crop_hold: Option<(CropGrip, Area, Point<Pixels>)>,
    crop_over: Option<CropGrip>,
    // video viewport bounds
    space: Rc<Cell<Bounds<Pixels>>>,
    // 0..1 progress and cancel token
    crop_saving: Option<(f32, compress::Stop)>,
    zoom: Zoom,
    // active pan drag: initial zoom, mouse start
    pan_hold: Option<(Zoom, Point<Pixels>)>,
    // suppresses play toggle after pan drag
    panned: bool,
    problem: Option<SharedString>,
    full: bool,
    // last mouse position and time for fullscreen bar auto-hide
    moved: Option<(Point<Pixels>, Instant)>,
    over_bar: bool,
    seek_line: Rc<Cell<Bounds<Pixels>>>,
    // modal dialog owns video cutout
    under_box: bool,
    keys: FocusHandle,
    _events: Task<()>,
    _pictures: Task<()>,
    _writing: Task<()>,
    _released: Subscription,
}

impl EventEmitter<Event> for Player {}

impl Player {
    // poster shown until first video frame renders
    pub fn new(
        clip: ClipFile,
        library: Library,
        poster: Option<Arc<RenderImage>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let about = echo_core::mp4::about(&clip.path);
        let said = about.muted;
        let mut player = Self {
            clip,
            library,
            video: None,
            // preview mode stays paused unless playing requested
            plays_when_ready: !looked_at() || crate::shown("playing"),
            length: 0.,
            start: 0.,
            end: 0.,
            handles: None,
            at: 0.,
            playing: false,
            apart: None,
            muted: said,
            said,
            unwritten: false,
            kept: None,
            writing: None,
            mapped: false,
            compressed: about.compressed,
            edited: about.edited(),
            compressing: false,
            compressing_elsewhere: false,
            bookmarks: Vec::new(),
            rolling: false,
            sound_due: false,
            seeking: None,
            wanted: None,
            holding: None,
            plays_on: false,
            track: Default::default(),
            strip: Vec::new(),
            making: None,
            saving: false,
            deleting: false,
            covered: false,
            first_frame: false,
            poster: None,
            said_length: 0.,
            _first_frame: Task::ready(()),
            _poster: Task::ready(()),
            menu: crate::shown("menu"),
            menu_button: Default::default(),
            sounds_list: crate::shown("tracks") && !crate::shown("menu"),
            sounds_button: Default::default(),
            volume: volume::now(),
            over_volume: crate::shown("volume"),
            sliding: false,
            slider: Default::default(),
            crop: None,
            picture_size: None,
            cropping: false,
            crop_hold: None,
            crop_over: None,
            space: Default::default(),
            crop_saving: None,
            zoom: Zoom::default(),
            pan_hold: None,
            panned: false,
            problem: None,
            full: false,
            moved: None,
            over_bar: false,
            seek_line: Default::default(),
            under_box: false,
            keys: cx.focus_handle(),
            _events: Task::ready(()),
            _pictures: Task::ready(()),
            _writing: Task::ready(()),
            _released: cx.on_release(|this: &mut Self, cx| {
                // flush unwritten mutes if window closes directly
                if let Some((clip, muted)) = this.leave() {
                    write_muted(&clip, muted);
                    mutes::settle_on_closing(&clip);
                }
                // gpui retains images until explicitly dropped
                for picture in this.strip.drain(..).flatten() {
                    cx.drop_image(picture, None);
                }
            }),
        };
        player.open_on(poster, window, cx);
        window.focus(&player.keys, cx);
        player
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // reopened file may differ, skip stale poster
        self.open_on(None, window, cx);
    }

    // reopen unchanged file preserving crop and trim handles
    fn open_as_it_was(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let crop = self.crop;
        // preserve pending handles if previous open had not loaded yet
        let handles = self
            .handles
            .or_else(|| self.trimmed().then_some((self.start, self.end)));
        self.open(window, cx);
        (self.crop, self.handles) = (crop, handles);
    }

    // keeps video hwnd hidden over poster until first frame
    fn open_on(
        &mut self,
        poster: Option<Arc<RenderImage>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_file();
        self.mapped = false;
        (self.length, self.start, self.end, self.at) = (0., 0., 0., 0.);
        self.handles = None;
        (self.playing, self.seeking, self.wanted, self.holding) = (false, None, None, None);
        self.plays_on = false;
        (self.rolling, self.sound_due) = (false, false);
        self.making = None;
        self._pictures = Task::ready(());
        for picture in self.strip.drain(..).flatten() {
            cx.drop_image(picture, Some(window));
        }
        self.close_crop(cx);
        self.crop = None;
        (self.zoom, self.pan_hold, self.panned) = (Zoom::default(), None, false);
        (self.first_frame, self.poster) = (poster.is_none(), poster);
        (self._first_frame, self._poster) = (Task::ready(()), Task::ready(()));
        self.picture_size = echo_core::mp4::streams(&self.clip.path).and_then(|holds| holds.size);
        let about = echo_core::mp4::about(&self.clip.path);
        self.compressed = about.compressed;
        self.edited = about.edited();
        self.bookmarks = echo_core::mp4::bookmarks(&self.clip.path)
            .iter()
            .map(|bookmark| bookmark.start.as_secs_f64())
            .collect();
        // start filmstrip early using mp4 duration and viewport width fallback
        self.said_length = about.duration.map_or(0., |length| length.as_secs_f64());
        if let Some(length) = about.duration {
            let drawn = f32::from(self.track.get().size.width);
            let width = if drawn > 0. {
                drawn
            } else {
                f32::from(window.viewport_size().width) - BAR_INSET
            };
            self.picture_the_clip(length.as_secs_f64(), width, cx);
        }

        let (events, mut happened) = mpsc::unbounded::<Happened>();
        self._events = cx.spawn(async move |this, cx| {
            while let Some(happened) = happened.next().await {
                if this
                    .update(cx, |this: &mut Self, cx| this.happened(happened, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        // start muted in preview mode or when all tracks are muted
        let muted = looked_at() || self.heard() == Heard::Nothing;
        let opened = own_window(window)
            .ok_or_else(|| "the window has no handle".to_owned())
            .and_then(|parent| {
                // lock file before opening so later metadata reads match engine's file
                let kept = mutes::Kept::new(&self.clip.path).map_err(|e| e.to_string())?;
                Video::open(parent, &self.clip.path, muted, self.volume.heard(), events)
                    .map(|video| (kept, video))
                    .map_err(|e| e.to_string())
            });
        match opened {
            Ok((kept, video)) => {
                self.kept = Some(kept);
                self.video = Some(Rc::new(video));
                self.show_picture();
            }
            Err(e) => {
                self.problem
                    .get_or_insert_with(|| format!("The clip could not be opened: {e}").into());
            }
        }
    }

    fn happened(&mut self, happened: Happened, cx: &mut Context<Self>) {
        let Some(video) = self.video.clone() else {
            return;
        };
        match happened {
            Happened::Loaded => {
                // read track map once while locked; engine keeps initial track indices after live rewrites
                let marked = echo_core::mp4::sounds(&self.clip.path);
                self.apart = held_apart(&video.tracks(), marked);
                self.mapped = true;
                self.sound(&video);
                // flush mutes queued before load
                self.write_sounds(cx);
                if let Some(length) = video.length() {
                    self.length = length;
                    (self.start, self.end) = handles_in(self.handles.take(), length);
                    // fallback if mp4 metadata lacked duration
                    let width = f32::from(self.track.get().size.width);
                    self.picture_the_clip(length, width, cx);
                    if crate::shown("trimmed") {
                        self.start = length * 0.25;
                        self.end = length * 0.75;
                        self.seek(self.start);
                    }
                }
            }
            Happened::Ready => {
                if std::mem::take(&mut self.plays_when_ready) {
                    video.play();
                    self.playing = true;
                }
                // fallback if first-frame callback never fires
                if !self.first_frame {
                    self._first_frame = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(FIRST_FRAME_WAIT).await;
                        let _ = this.update(cx, |this: &mut Self, cx| this.picture_came(cx));
                    });
                }
                if crate::shown("crop")
                    && self.crop.is_none()
                    && let Some(size) = self.crop_size()
                {
                    let whole = Area::whole(size);
                    let by = (whole.width as f32 * 0.15, whole.height as f32 * 0.12);
                    let moved = crop::dragged(whole, CropGrip::TopLeft, by, size);
                    self.crop = Some(crop::dragged(
                        moved,
                        CropGrip::BottomRight,
                        (-by.0, -by.1),
                        size,
                    ));
                    self.open_crop(cx);
                }
            }
            Happened::FirstFrame => self.picture_came(cx),
            Happened::Playing => {
                self.playing = true;
                self.rolling = true;
                // apply track switch deferred while paused
                if std::mem::take(&mut self.sound_due) {
                    self.sound(&video);
                }
            }
            Happened::Paused => {
                self.playing = false;
                self.rolling = false;
            }
            Happened::Ended => {
                self.rolling = false;
                self.playing = false;
                self.at = self.length;
            }
            Happened::Moved => {}
            Happened::Sought => {
                self.seeking = None;
                if let Some(wanted) = self.wanted.take() {
                    self.seek(wanted);
                }
            }
            Happened::Failed => {
                self.playing = false;
                self.problem = Some(
                    format!(
                        "The clip could not be played (error {}).",
                        video.error().unwrap_or(0)
                    )
                    .into(),
                );
            }
        }
        cx.notify();
    }

    // single-track clips always play track 0
    fn heard(&self) -> Heard {
        match &self.apart {
            Some(held) => heard(held, self.muted().byte()),
            None => Heard::Tracks(vec![0]),
        }
    }

    // single-track clips reflect file metadata unchanged
    fn muted(&self) -> Muted {
        if self.apart.is_some() {
            self.muted
        } else {
            self.said
        }
    }

    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    // releases file and returns pending mute state, none while saving or deleting
    pub fn leave(&mut self) -> Option<(PathBuf, Muted)> {
        let muted = self.muted();
        if (muted == self.said && !self.unwritten) || self.busy() {
            return None;
        }
        self.release_file();
        (self.said, self.unwritten) = (muted, false);
        Some((self.clip.path.clone(), muted))
    }

    // flushes mute state to file while playing so external apps see updated tracks
    fn write_sounds(&mut self, cx: &mut Context<Self>) {
        // skip while busy or modal reading track layout
        let spoken_for = self.busy() || self.compressing || self.under_box;
        if !self.unwritten || !self.mapped || spoken_for || self.writing.is_some() {
            return;
        }
        let Some(kept) = &self.kept else {
            return;
        };
        let leave = mutes::Leave::new(kept);
        self.writing = Some(leave.clone());
        let (clip, muted) = (self.clip.path.clone(), self.muted());
        self._writing = cx.spawn(async move |this, cx| {
            let settled = loop {
                let (file, given) = (clip.clone(), leave.clone());
                let settled = cx
                    .background_spawn(async move {
                        mutes::settle_played(&file, muted, &given).map_err(|e| e.to_string())
                    })
                    .await;
                // external reader holds file, retry
                if matches!(settled, Ok(Settled::Held)) && !leave.taken_back() {
                    cx.background_executor().timer(HELD_WAIT).await;
                    continue;
                }
                break settled;
            };
            let _ = this.update(cx, |this, cx| {
                if leave.taken_back() {
                    return;
                }
                this.writing = None;
                match settled {
                    Ok(Settled::Done | Settled::Never) => {
                        (this.said, this.unwritten) = (muted, false);
                        if let Ok(file) = std::fs::metadata(&clip) {
                            this.clip.size = file.len();
                        }
                    }
                    Ok(Settled::Held | Settled::Later) => {}
                    Err(e) => eprintln!(
                        "what is muted in {} was not written as it plays: {e}",
                        clip.display()
                    ),
                }
                cx.emit(Event::Muted(clip));
                cx.notify();
            });
        });
    }

    // revokes write lease, cancels live mute flush
    fn stop_writing(&mut self) {
        if let Some(leave) = self.writing.take() {
            leave.take_back();
        }
    }

    fn release_file(&mut self) {
        self.stop_writing();
        if let Some(video) = self.video.take() {
            video.close();
        }
        if let Some(kept) = self.kept.take() {
            kept.let_go();
        }
        self.making = None;
        self.playing = false;
    }

    // pauses for save or compress, releasing file if overwriting
    fn stand_still(&mut self, let_go: bool) {
        self.stop_writing();
        if let Some(video) = &self.video {
            video.pause();
        }
        if let_go {
            self.release_file();
        }
        self.playing = false;
        self.saving = true;
        self.problem = None;
    }

    fn sound(&self, video: &Video) {
        match self.heard() {
            Heard::Tracks(tracks) => {
                video.play_sound_tracks(&tracks);
                video.mute(looked_at());
            }
            Heard::Nothing => video.mute(true),
        }
    }

    fn switch(&mut self, source: Source, cx: &mut Context<Self>) {
        let available = self.apart.as_deref().map_or(0, tracks::sounds);
        self.muted = switched(self.muted, available, source);
        if let Some(video) = &self.video {
            if self.playing && self.rolling {
                self.sound(video);
            } else {
                // switching tracks while paused breaks engine seeks, defer until playback
                video.mute(true);
                self.sound_due = true;
            }
        }
        self.stop_writing();
        self.unwritten = true;
        self.write_sounds(cx);
        cx.notify();
    }

    // volume mute uses zero gain so engine mute stays reserved for track selection
    fn turn(&mut self, volume: Volume, cx: &mut Context<Self>) {
        if volume == self.volume {
            return;
        }
        self.volume = volume;
        volume::set(volume);
        if let Some(video) = &self.video {
            video.volume(volume.heard());
        }
        cx.notify();
    }

    fn mute(&mut self, cx: &mut Context<Self>) {
        self.turn(self.volume.clicked(), cx);
        self.keep_volume(cx);
    }

    fn slide_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let along = volume::fraction_at(f32::from(x - self.slider.get().origin.x));
        self.turn(self.volume.slid(along), cx);
    }

    fn stop_sliding(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sliding) {
            self.keep_volume(cx);
            cx.notify();
        }
    }

    // persists volume on release rather than during drag
    fn keep_volume(&self, cx: &mut Context<Self>) {
        let volume = self.volume;
        cx.background_spawn(async move {
            if let Err(e) = volume::keep(volume, &volume::file()) {
                eprintln!("the volume was not kept: {e}");
            }
        })
        .detach();
    }

    // starts background filmstrip decoding, visible slots prioritized
    fn picture_the_clip(&mut self, length: f64, width: f32, cx: &mut Context<Self>) {
        if self.making.is_some() || !self.strip.is_empty() {
            return;
        }
        let times = filmstrip::times(length);
        self.strip = vec![None; times.len()];
        let shown = filmstrip::across(width, BAR - 2., USUAL_SHAPE);
        let order = filmstrip::order(times.len(), shown);
        let (made, mut pictures) = mpsc::unbounded();
        self.making = Some(filmstrip::start(self.clip.path.clone(), times, order, made));
        self._pictures = cx.spawn(async move |this, cx| {
            while let Some((place, picture)) = pictures.next().await {
                let kept = this.update(cx, |this: &mut Self, cx| {
                    if let Some(slot) = this.strip.get_mut(place) {
                        *slot = Some(Arc::new(picture));
                        cx.notify();
                    }
                });
                if kept.is_err() {
                    return;
                }
            }
            // release decoder file handle once done
            let _ = this.update(cx, |this: &mut Self, _| this.making = None);
        });
    }

    // coalesces seeks to one in flight so dragging never queues
    fn seek(&mut self, seconds: f64) {
        let seconds = seconds.clamp(0., self.length);
        self.at = seconds;
        let Some(video) = &self.video else {
            return;
        };
        if self.seek_in_flight() {
            self.wanted = Some(seconds);
        } else {
            // discard stale queued target after seek timeout
            self.wanted = None;
            // stop short of eof so seek does not trigger ended
            video.seek(seconds.min((self.length - UNMOVED).max(0.)));
            self.seeking = Some(Instant::now());
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        let Some(video) = self.video.clone() else {
            return;
        };
        if self.length <= 0. {
            return;
        }
        // cancel pending resume if paused while scrubbing
        if std::mem::take(&mut self.plays_on) {
            cx.notify();
            return;
        }
        if self.playing {
            video.pause();
            self.playing = false;
        } else {
            if let Some(start) = starts_again_at(self.at, self.start, self.end, self.length) {
                self.seek(start);
            }
            video.play();
            self.playing = true;
        }
        cx.notify();
    }

    // syncs playhead and pauses on crossing end handle
    fn follow(&mut self) {
        let Some(video) = &self.video else {
            return;
        };
        if !self.playing || self.seek_in_flight() || self.holding.is_some() {
            return;
        }
        let before = std::mem::replace(&mut self.at, video.position());
        if runs_into(before, self.at, self.end) {
            video.pause();
            self.playing = false;
            // snap back overshoot past end handle
            self.seek(self.end);
        }
    }

    // hides video hwnd while top-bar dropdown covers it
    pub fn cover(&mut self, covered: bool) {
        self.covered = covered;
        self.show_picture();
    }

    // modal owns single video cutout, so close menus while open and clear cutout after
    pub fn boxed(&mut self, boxed: bool, cx: &mut Context<Self>) {
        self.under_box = boxed;
        if boxed {
            if self.menu || self.sounds_list {
                self.menu = false;
                self.sounds_list = false;
                cx.notify();
            }
        } else {
            if let Some(video) = &self.video {
                video.cut(None);
            }
            self.write_sounds(cx);
        }
    }

    fn show_picture(&self) {
        if let Some(video) = &self.video {
            video.show(self.first_frame && !self.covered);
        }
    }

    // reveals video hwnd on first frame and clears poster after brief overlap
    fn picture_came(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.first_frame, true) {
            return;
        }
        self.show_picture();
        if let Some(video) = &self.video {
            // force repaint in case initial paused frame drew while hidden
            video.paint_again();
        }
        if self.poster.is_some() {
            self._poster = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(POSTER_STAYS).await;
                let _ = this.update(cx, |this: &mut Self, cx| {
                    this.poster = None;
                    cx.notify();
                });
            });
        }
        cx.notify();
    }

    fn crop_size(&self) -> Option<(u32, u32)> {
        self.picture_size
            .or_else(|| self.video.as_ref().and_then(|video| video.size()))
    }

    fn cropped(&self) -> bool {
        match (self.crop, self.crop_size()) {
            (Some(crop), Some(size)) => !crop.is_whole(size),
            _ => false,
        }
    }

    fn open_crop(&mut self, cx: &mut Context<Self>) {
        let Some(size) = self.crop_size() else {
            return;
        };
        if self.busy() || self.length <= 0. || self.cropping {
            return;
        }
        self.menu = false;
        self.sounds_list = false;
        if let Some(video) = &self.video {
            video.cut(None);
            // show full frame while cropping
            if !self.zoom.is_whole() {
                video.show_part(Zoom::default().part());
            }
        }
        self.crop.get_or_insert(Area::whole(size));
        self.cropping = true;
        cx.notify();
    }

    // closes crop overlay, keeping selection and restoring zoom
    fn close_crop(&mut self, cx: &mut Context<Self>) {
        self.cropping = false;
        (self.crop_hold, self.crop_over) = (None, None);
        if let Some(video) = &self.video {
            video.frame(None);
            if !self.zoom.is_whole() {
                video.show_part(self.zoom.part());
            }
        }
        cx.notify();
    }

    fn reset_crop(&mut self, cx: &mut Context<Self>) {
        if let Some(size) = self.crop_size() {
            self.crop = Some(Area::whole(size));
        }
        cx.notify();
    }

    // fitted video rect in window px and source dimensions
    fn framed(&self) -> Option<(Bounds<Pixels>, (u32, u32))> {
        let size = self.crop_size()?;
        Some((laid_out(self.space.get(), size), size))
    }

    fn crop_grip_at(&self, at: Point<Pixels>) -> Option<CropGrip> {
        let (shown, size) = self.framed()?;
        let scale = size.0 as f32 / f32::from(shown.size.width).max(1.);
        let x = f32::from(at.x - shown.origin.x) * scale;
        let y = f32::from(at.y - shown.origin.y) * scale;
        crop::grip_at(self.crop?, (x, y), CROP_REACH * scale)
    }

    fn take_crop(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if !self.cropping {
            return;
        }
        if let (Some(grip), Some(crop)) = (self.crop_grip_at(event.position), self.crop) {
            self.crop_hold = Some((grip, crop, event.position));
            cx.notify();
        }
    }

    fn drag_crop(&mut self, to: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some((grip, held, from)), Some((shown, size))) = (self.crop_hold, self.framed())
        else {
            return;
        };
        let scale = size.0 as f32 / f32::from(shown.size.width).max(1.);
        let by = (
            f32::from(to.x - from.x) * scale,
            f32::from(to.y - from.y) * scale,
        );
        let moved = crop::dragged(held, grip, by, size);
        if self.crop != Some(moved) {
            self.crop = Some(moved);
            cx.notify();
        }
    }

    fn crop_cursor(&self) -> CursorStyle {
        let (grip, held) = match self.crop_hold {
            Some((grip, ..)) => (Some(grip), true),
            None => (self.crop_over, false),
        };
        match grip {
            Some(CropGrip::TopLeft | CropGrip::BottomRight) => CursorStyle::ResizeUpLeftDownRight,
            Some(CropGrip::TopRight | CropGrip::BottomLeft) => CursorStyle::ResizeUpRightDownLeft,
            Some(CropGrip::Left | CropGrip::Right) => CursorStyle::ResizeLeftRight,
            Some(CropGrip::Top | CropGrip::Bottom) => CursorStyle::ResizeUpDown,
            Some(CropGrip::Inside) if held => CursorStyle::ClosedHand,
            Some(CropGrip::Inside) => CursorStyle::OpenHand,
            None => CursorStyle::Arrow,
        }
    }

    fn zoom_by_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.cropping || self.video.is_none() {
            return;
        }
        // fixed step per event regardless of windows scroll multiplier
        let towards = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y),
        };
        if towards == 0. {
            return;
        }
        self.zoom_to(self.zoom.stepped(towards > 0.), cx);
    }

    fn zoom_to(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        if zoom != self.zoom {
            self.zoom = zoom;
            if let Some(video) = &self.video {
                video.show_part(zoom.part());
            }
            cx.notify();
        }
    }

    fn take_picture(&mut self, event: &MouseDownEvent) {
        self.panned = false;
        if !self.cropping && !self.zoom.is_whole() {
            self.pan_hold = Some((self.zoom, event.position));
        }
    }

    fn drag_picture(&mut self, to: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some((held, from)), Some((shown, _))) = (self.pan_hold, self.framed()) else {
            return;
        };
        let by = (f32::from(to.x - from.x), f32::from(to.y - from.y));
        if !self.panned && by.0.hypot(by.1) < DRAG_FROM {
            return;
        }
        self.panned = true;
        let (wide, high) = (
            f32::from(shown.size.width).max(1.),
            f32::from(shown.size.height).max(1.),
        );
        self.zoom_to(held.panned((by.0 / wide, by.1 / high)), cx);
        cx.notify();
    }

    // menu uses video hwnd cutout, cleared on close
    fn show_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        self.menu = open;
        if open {
            self.sounds_list = false;
        } else if let Some(video) = &self.video {
            video.cut(None);
        }
        cx.notify();
    }

    // sounds list shares single video cutout with menu
    fn show_sounds(&mut self, open: bool, cx: &mut Context<Self>) {
        self.sounds_list = open;
        if open {
            self.menu = false;
        } else if let Some(video) = &self.video {
            video.cut(None);
        }
        cx.notify();
    }

    fn asked(&mut self, action: ClipAction, window: &mut Window, cx: &mut Context<Self>) {
        self.show_menu(false, cx);
        match action {
            // compress runs one at a time, reopens modal if already compressing this clip
            ClipAction::Compress if self.compressing_elsewhere => {}
            ClipAction::Compress if !self.busy() || self.compressing => {
                if let Some(video) = &self.video {
                    video.pause();
                }
                self.playing = false;
                // stop live mute writes before modal reads file
                self.stop_writing();
                cx.emit(Event::Compress(self.clip.clone(), self.muted()));
            }
            ClipAction::Compress => {}
            // blocked while in-place write running
            ClipAction::SaveAudio | ClipAction::Delete | ClipAction::Restore
                if self.compressing || self.crop_saving.is_some() => {}
            ClipAction::Restore => self.restore(cx),
            ClipAction::SaveAudio => {
                if let Some(video) = &self.video {
                    video.pause();
                }
                self.playing = false;
                // stop live mute writes before modal reads tracks
                self.stop_writing();
                let kept = self.trimmed().then(|| {
                    (
                        Duration::from_secs_f64(self.start),
                        Duration::from_secs_f64(self.end),
                    )
                });
                cx.emit(Event::SaveAudio(self.clip.clone(), self.muted(), kept));
            }
            ClipAction::Favourite => {
                let root = self.library.root();
                let on = !favourites::is(root, &self.clip.path);
                match favourites::set(root, &self.clip.path, on, cx) {
                    Ok(()) => cx.emit(Event::Favourited),
                    Err(e) => {
                        self.problem =
                            Some(format!("Your favourites could not be read: {e}").into());
                        cx.notify();
                    }
                }
            }
            ClipAction::ShowInFolder => self.show_in_folder(cx),
            ClipAction::Delete => self.delete(window, cx),
        }
    }

    fn show_in_folder(&mut self, cx: &mut Context<Self>) {
        let clip = self.clip.path.clone();
        cx.spawn(async move |this, cx| {
            let shown = cx
                .background_spawn(async move { files::show_in_folder(&clip) })
                .await;
            if let Err(e) = shown {
                let _ = this.update(cx, |this, cx| {
                    this.problem = Some(format!("Explorer could not be opened: {e}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.release_file();
        self.deleting = true;
        self.problem = None;
        let clip = self.clip.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let file = clip.clone();
            let done = cx.background_spawn(async move { recycle(&file) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match done {
                    // keep deleting true so closing skips mute flush; emit changed before closed
                    Ok(()) => {
                        let _ = favourites::set(this.library.root(), &clip, false, cx);
                        cx.emit(Event::Changed(clip));
                        cx.emit(Event::Closed);
                    }
                    Err(e) => {
                        this.deleting = false;
                        this.problem = Some(format!("The clip was not deleted: {e}").into());
                        this.open_as_it_was(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        if self.busy() || !self.edited {
            return;
        }
        // mark saving so closing skips mute flush
        self.stand_still(true);
        cx.emit(Event::Restore(self.clip.path.clone()));
        cx.notify();
    }

    pub fn restore_ended(
        &mut self,
        done: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        match done {
            Ok(()) => {
                let clip = self.clip.path.clone();
                // adopt mute state from restored file
                let said = echo_core::mp4::about(&clip).muted;
                self.said = said;
                self.muted = said;
                self.unwritten = false;
                if let Ok(file) = std::fs::metadata(&clip) {
                    self.clip.size = file.len();
                    self.clip.saved = file.modified().unwrap_or(self.clip.saved);
                }
                cx.emit(Event::Changed(clip));
                self.open(window, cx);
            }
            Err(e) => {
                self.problem = Some(format!("The original was not restored: {e}").into());
                self.open_as_it_was(window, cx);
            }
        }
        cx.notify();
    }

    fn busy(&self) -> bool {
        self.saving || self.deleting
    }

    fn seek_in_flight(&self) -> bool {
        self.seeking
            .is_some_and(|since| since.elapsed() < SEEK_PATIENCE)
    }

    fn trimmed(&self) -> bool {
        self.length > 0. && (self.start > UNMOVED || self.end < self.length - UNMOVED)
    }

    fn marked(&self) -> Vec<f64> {
        marks(&self.bookmarks, self.length)
    }

    fn take_hold(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.length <= 0. || self.busy() {
            return;
        }
        let track = self.track.get();
        let width = f32::from(track.size.width);
        let x = f32::from(event.position.x - track.origin.x);
        // clicks above track in ruler always grab playhead
        let grip = if event.position.y < track.origin.y {
            Grip::Playhead
        } else {
            grip_at(
                x,
                (self.start / self.length) as f32 * width,
                (self.end / self.length) as f32 * width,
            )
        };
        if self.playing
            && let Some(video) = &self.video
        {
            // pause during drag to avoid audio stutter
            video.pause();
            self.playing = false;
            // only playhead drag resumes playback on release
            self.plays_on = grip == Grip::Playhead;
        }
        self.holding = Some(grip);
        // playhead jumps immediately, handles wait for drag
        if grip == Grip::Playhead {
            self.drag_to(event.position.x, cx);
        }
        cx.notify();
    }

    fn drag_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(grip) = self.holding else {
            return;
        };
        let line = if self.full {
            self.seek_line.get()
        } else {
            self.track.get()
        };
        let time = f64::from(along_line(x, line)) * self.length;
        match grip {
            Grip::Start => {
                self.start = time.min(self.end - SHORTEST).max(0.);
                self.seek(self.start);
            }
            Grip::End => {
                self.end = time.max(self.start + SHORTEST).min(self.length);
                self.seek(self.end);
            }
            Grip::Playhead => self.seek(time),
        }
        cx.notify();
    }

    fn take_seek_line(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.length <= 0. || self.busy() {
            return;
        }
        if self.playing
            && let Some(video) = &self.video
        {
            video.pause();
            self.playing = false;
            self.plays_on = true;
        }
        self.holding = Some(Grip::Playhead);
        self.drag_to(event.position.x, cx);
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        // ignore synthetic windows mouse-move when region changes without cursor movement
        if self.full && self.moved.is_none_or(|(at, _)| at != event.position) {
            let hidden = !self.bar_up();
            self.moved = Some((event.position, Instant::now()));
            if hidden {
                cx.notify();
            }
        }
        let pressed = event.pressed_button == Some(MouseButton::Left);
        // release drags if mouse-up happened outside window
        if self.sliding {
            if pressed {
                self.slide_to(event.position.x, cx);
            } else {
                self.stop_sliding(cx);
            }
        }
        if self.holding.is_some() {
            if pressed {
                self.drag_to(event.position.x, cx);
            } else {
                self.let_go(cx);
            }
        }
        if self.pan_hold.is_some() {
            if pressed {
                self.drag_picture(event.position, cx);
            } else {
                self.pan_hold = None;
                cx.notify();
            }
        }
        if self.crop_hold.is_some() {
            if pressed {
                self.drag_crop(event.position, cx);
            } else {
                self.crop_hold = None;
                cx.notify();
            }
        } else if self.cropping {
            let over = self.crop_grip_at(event.position);
            if over != self.crop_over {
                self.crop_over = over;
                cx.notify();
            }
        }
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        self.stop_sliding(cx);
        self.let_go(cx);
        if self.crop_hold.take().is_some() | self.pan_hold.take().is_some() {
            cx.notify();
        }
    }

    fn bar_up(&self) -> bool {
        bar_shows(
            self.playing,
            self.holding.is_some() || self.plays_on || self.over_bar || self.problem.is_some(),
            self.moved.map(|(_, at)| at.elapsed()),
        )
    }

    fn toggle_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_fullscreen() {
            // fullscreen bar needs single video cutout and has no crop control
            if self.menu {
                self.show_menu(false, cx);
            }
            if self.sounds_list {
                self.show_sounds(false, cx);
            }
            if self.cropping {
                self.close_crop(cx);
            }
        }
        window.toggle_fullscreen();
    }

    fn let_go(&mut self, cx: &mut Context<Self>) {
        if self.holding.take().is_none() {
            return;
        }
        if std::mem::take(&mut self.plays_on)
            && let Some(video) = &self.video
        {
            video.play();
            self.playing = true;
        }
        cx.notify();
    }

    fn save(&mut self, over: bool, cx: &mut Context<Self>) {
        // wait for pending handles before saving
        if self.busy() || self.handles.is_some() {
            return;
        }
        if self.cropped() {
            self.save_cropped(over, cx);
            return;
        }
        if !self.trimmed() {
            return;
        }
        let asked = trim::Asked {
            start: Duration::from_secs_f64(self.start),
            end: Duration::from_secs_f64(self.end),
            muted: self.muted(),
            over,
        };
        self.stand_still(over);
        cx.emit(Event::Save(self.clip.clone(), asked));
        cx.notify();
    }

    pub fn save_ended(
        &mut self,
        asked: trim::Asked,
        written: Result<PathBuf, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saved(asked.over, asked.muted, written, window, cx);
    }

    fn save_cropped(&mut self, over: bool, cx: &mut Context<Self>) {
        let Some(area) = self.crop else {
            return;
        };
        let part = self.trimmed().then(|| {
            (
                Duration::from_secs_f64(self.start),
                Duration::from_secs_f64(self.end),
            )
        });
        self.close_crop(cx);
        self.stand_still(over);
        let muted = self.muted();
        let asked = crop::Asked {
            area,
            part,
            muted,
            over,
        };
        let stop = compress::Stop::default();
        self.crop_saving = Some((0., stop.clone()));
        cx.emit(Event::Crop(self.clip.clone(), asked, stop));
        cx.notify();
    }

    pub fn crop_progress(&mut self, share: f32, cx: &mut Context<Self>) {
        if let Some((done, _)) = &mut self.crop_saving {
            *done = share;
            cx.notify();
        }
    }

    pub fn crop_ended(
        &mut self,
        asked: crop::Asked,
        written: Result<PathBuf, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.crop_saving = None;
        self.saved(asked.over, asked.muted, written, window, cx);
    }

    fn stop_saving_crop(&mut self) {
        if let Some((_, stop)) = &self.crop_saving {
            stop.stop();
        }
    }

    // called on open (let_go=false) and again when overwrite begins (let_go=true)
    pub fn compressing_began(&mut self, let_go: bool, cx: &mut Context<Self>) {
        self.stand_still(let_go);
        self.compressing = true;
        cx.notify();
    }

    pub fn compressing_elsewhere(&mut self, is: bool, cx: &mut Context<Self>) {
        if self.compressing_elsewhere != is {
            self.compressing_elsewhere = is;
            cx.notify();
        }
    }

    pub fn compressing_ended(
        &mut self,
        let_go: bool,
        muted: Muted,
        written: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compressing = false;
        match written {
            Some(clip) => self.saved(let_go, muted, Ok(clip), window, cx),
            None => {
                self.saving = false;
                if let_go {
                    self.open_as_it_was(window, cx);
                }
                self.write_sounds(cx);
                cx.notify();
            }
        }
    }

    fn saved(
        &mut self,
        over: bool,
        muted: Muted,
        written: Result<PathBuf, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saving = false;
        match written {
            Ok(cut) => {
                cx.emit(Event::Changed(cut.clone()));
                // flush pending mutes to original clip before switching to copy
                if !over && let Some((clip, muted)) = self.leave() {
                    cx.emit(Event::Left(clip, muted));
                }
                // sync saved mute state with newly written file
                (self.said, self.unwritten) = (muted, self.muted() != muted);
                let file = std::fs::metadata(&cut).ok();
                self.clip = ClipFile {
                    size: file.as_ref().map_or(self.clip.size, |file| file.len()),
                    saved: file
                        .and_then(|file| file.modified().ok())
                        .unwrap_or(self.clip.saved),
                    game: std::mem::take(&mut self.clip.game),
                    path: cut,
                };
                self.open(window, cx);
            }
            Err(e) => {
                self.problem = Some(format!("The clip was not saved: {e}").into());
                // overwrite released file handle, reopen it
                if over {
                    self.open_as_it_was(window, cx);
                }
                self.write_sounds(cx);
            }
        }
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let name: SharedString = self
            .clip
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
            .into();
        div()
            .h(px(52.))
            .px_4()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id("back")
                    .h(px(30.))
                    .px_3()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::raised())
                    .text_sm()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Event::Closed)))
                    .child(icon_by_words(BACK).text_size(px(12.)))
                    .child("Clips"),
            )
            // keep same font size across header items so baselines align
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(SharedString::from(self.clip.game.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(name),
            )
            .children(self.zoom_reset(cx))
            .child(self.zoom_level())
            .children(self.crop_controls(cx))
            .child(self.crop_button(cx))
            .child(full_screen_button(false, cx))
            .child(self.menu_button(cx))
            .when(self.menu, |header| header.child(self.menu_list(cx)))
    }

    fn zoom_level(&self) -> impl IntoElement + use<> {
        let zoomed = !self.zoom.is_whole();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .text_sm()
            .text_color(if zoomed && !self.cropping {
                theme::text()
            } else {
                theme::muted()
            })
            .when(self.cropping, |level| level.opacity(0.4))
            // nudge glyph down to match text baseline
            .child(icon(ZOOM).text_size(px(13.)).relative().top(px(ZOOM_DROP)))
            .child(format::zoom_level(self.zoom.scale()))
    }

    fn zoom_reset(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        (!self.zoom.is_whole() && !self.cropping).then(|| {
            div()
                .id("zoom-reset")
                .px_2()
                .h(px(26.))
                .flex()
                .flex_none()
                .items_center()
                .rounded_md()
                .text_sm()
                .text_color(theme::muted())
                .cursor_pointer()
                .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.pan_hold = None;
                    this.zoom_to(Zoom::default(), cx);
                }))
                .child("Reset zoom")
        })
    }

    fn crop_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let offered = !self.busy() && self.length > 0. && self.crop_size().is_some();
        let asked = self.cropped();
        div()
            .id("crop-button")
            .size(px(28.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .when(self.cropping, |button| button.bg(theme::accent()))
            .when(!offered, |button| button.opacity(0.4))
            .when(offered, |button| {
                button
                    .cursor_pointer()
                    .when(!self.cropping, |button| {
                        button.hover(|style| style.bg(theme::hover()))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.cropping {
                            this.close_crop(cx);
                        } else {
                            this.open_crop(cx);
                        }
                    }))
            })
            .child(crop_icon(if !self.cropping && asked {
                theme::accent()
            } else {
                theme::text()
            }))
    }

    fn crop_controls(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let crop = self.crop?;
        let asked = self.cropped();
        if !self.cropping && !asked {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .text_sm()
                .when(self.cropping && asked, |row| {
                    row.child(
                        div()
                            .id("crop-reset")
                            .px_2()
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .rounded_md()
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                            .on_click(cx.listener(|this, _, _, cx| this.reset_crop(cx)))
                            .child("Reset"),
                    )
                })
                .child(
                    div()
                        .text_color(if asked { theme::text() } else { theme::muted() })
                        .child(format::picture_size(crop.width, crop.height)),
                ),
        )
    }

    fn menu_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let place = self.menu_button.clone();
        let offered = !self.busy();
        div()
            .id("clip-menu-button")
            .relative()
            .size(px(28.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_md()
            .when(self.menu, |button| button.bg(theme::hover()))
            .when(!offered, |button| button.opacity(0.4))
            .when(offered, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.show_menu(!this.menu, cx)))
            })
            .child(
                canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(dots_in(theme::text()))
    }

    fn menu_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = self.menu_button.get();
        let button_place = self.menu_button.clone();
        let video = self.video.clone();
        deferred(
            anchored()
                .anchor(Anchor::TopRight)
                .position(point(button.right(), button.bottom() + px(4.)))
                .snap_to_window()
                .child(
                    // tight wrapper so cutout canvas matches menu bounds
                    div()
                        .relative()
                        .child(
                            clip_menu(
                                Compression::of(
                                    self.compressing,
                                    self.compressed,
                                    self.compressing_elsewhere || self.crop_saving.is_some(),
                                ),
                                self.compressing || self.crop_saving.is_some(),
                                self.edited,
                                favourites::is(self.library.root(), &self.clip.path),
                                cx.listener(|this, action: &ClipAction, window, cx| {
                                    this.asked(*action, window, cx);
                                }),
                            )
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &MouseDownEvent, _, cx| {
                                    // button click toggles closed itself
                                    if !button_place.get().contains(&event.position) {
                                        this.show_menu(false, cx);
                                    }
                                },
                            )),
                        )
                        .child(hole(video)),
                ),
        )
        .with_priority(1)
    }

    fn sounds_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let place = self.sounds_button.clone();
        div()
            .id("audio-tracks")
            .relative()
            .h(px(30.))
            .px_3()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(if self.sounds_list {
                theme::hover()
            } else {
                theme::raised()
            })
            .text_sm()
            .cursor_pointer()
            .hover(|style| style.bg(theme::hover()))
            .on_click(cx.listener(|this, _, _, cx| this.show_sounds(!this.sounds_list, cx)))
            .child(
                canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            )
            .child("Audio tracks")
            .child(icon(CHEVRON_UP).text_size(px(10.)))
    }

    fn sounds_list(&self, sounds: u8, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = self.sounds_button.get();
        let button_place = self.sounds_button.clone();
        let wanted = tracks::wanted(sounds, self.muted.byte());
        let has_pc = sounds & tracks::PC != 0;
        let has_game = sounds & tracks::GAME != 0;
        let has_voices = sounds & (tracks::MIC | tracks::DISCORD) != 0;
        let mut lines: Vec<gpui::AnyElement> = Vec::new();
        if has_pc {
            lines.push(
                self.sound_line(Source::All, wanted & tracks::PC != 0, true, cx)
                    .into_any_element(),
            );
            lines.push(
                self.sound_line(Source::Game, wanted & tracks::GAME != 0, has_game, cx)
                    .into_any_element(),
            );
            if has_voices {
                lines.push(
                    div()
                        .h(px(1.))
                        .mx_2()
                        .my_1()
                        .bg(theme::border())
                        .into_any_element(),
                );
            }
        } else if has_game {
            lines.push(
                self.sound_line(Source::Game, wanted & tracks::GAME != 0, true, cx)
                    .into_any_element(),
            );
        }
        for source in [Source::Mic, Source::Discord] {
            if sounds & source.bit() != 0 {
                lines.push(
                    self.sound_line(source, wanted & source.bit() != 0, true, cx)
                        .into_any_element(),
                );
            }
        }
        deferred(
            anchored()
                .anchor(Anchor::BottomLeft)
                .position(point(button.left(), button.top() - px(4.)))
                .snap_to_window()
                .child(
                    div()
                        .relative()
                        .child(
                            list_box("audio-tracks-list")
                                .w(px(180.))
                                .children(lines)
                                .on_mouse_down_out(cx.listener(
                                    move |this, event: &MouseDownEvent, _, cx| {
                                        // button click toggles closed itself
                                        if !button_place.get().contains(&event.position) {
                                            this.show_sounds(false, cx);
                                        }
                                    },
                                )),
                        )
                        .child(hole(self.video.clone())),
                ),
        )
        .with_priority(1)
    }

    fn sound_line(
        &self,
        source: Source,
        on: bool,
        available: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let glyph = |glyph| {
            icon_by_words(glyph)
                .text_size(px(14.))
                .text_color(theme::muted())
                .into_any_element()
        };
        let (id, mark, label) = match source {
            Source::All => ("all-sound", glyph(SPEAKER), "PC audio"),
            Source::Game => (
                "game-sound",
                controller_icon(15., theme::muted()).into_any_element(),
                "Game only",
            ),
            Source::Mic => ("mic-sound", glyph(MICROPHONE), "Mic"),
            Source::Discord => (
                "discord-sound",
                discord_logo(14., theme::muted()).into_any_element(),
                "Discord",
            ),
        };
        div()
            .id(id)
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded_sm()
            .text_sm()
            .when(!available, |row| row.opacity(0.4).cursor_default())
            .when(available, |row| {
                row.cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(move |this, _, _, cx| this.switch(source, cx)))
            })
            .child(checkbox(available && on))
            .child(mark)
            .child(label)
    }

    fn picture(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let video = self.video.clone();
        let place = self.space.clone();
        let frame = self.crop.zip(self.crop_size()).filter(|_| self.cropping);
        div()
            .id("picture")
            .flex_1()
            .min_h_0()
            .when(!self.full, |space| space.mx_4().rounded_md())
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black())
            .text_sm()
            .text_color(theme::muted())
            .on_click(cx.listener(|this, _, _, cx| {
                if !this.cropping && !this.panned {
                    this.toggle(cx);
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.zoom_by_wheel(event, cx);
            }))
            .when(!self.cropping, |space| {
                space
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, _| this.take_picture(event)),
                    )
                    .when(!self.zoom.is_whole(), |space| {
                        space.cursor(if self.panned && self.pan_hold.is_some() {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                    })
            })
            .when(self.cropping, |space| {
                space.cursor(self.crop_cursor()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.take_crop(event, cx);
                    }),
                )
            })
            .child(
                canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
            )
            // poster aligned to exact video hwnd rect until first frame
            .when_some(self.poster.clone(), |space, poster| {
                let own = poster.size(0);
                let shape = self
                    .video
                    .as_ref()
                    .and_then(|video| video.size())
                    .or(self.picture_size)
                    .unwrap_or((own.width.0.max(1) as u32, own.height.0.max(1) as u32));
                space.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let scale = window.scale_factor();
                            let (left, top, width, height) = fitted(bounds, shape, scale);
                            let at = Bounds::new(
                                point(px(left as f32 / scale), px(top as f32 / scale)),
                                gpui::size(px(width as f32 / scale), px(height as f32 / scale)),
                            );
                            let _ = window.paint_image(
                                at,
                                at,
                                gpui::Corners::default(),
                                poster.clone(),
                                0,
                                false,
                            );
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
            })
            .when(self.saving && self.video.is_none(), |space| {
                space.child("Saving\u{2026}")
            })
            .when(self.deleting, |space| space.child("Deleting\u{2026}"))
            // sync video hwnd and crop overlay bounds to fitted rect
            .child(
                canvas(
                    move |bounds, window, _| {
                        if let Some(video) = &video
                            && let Some(size) = video.size()
                        {
                            let scale = window.scale_factor();
                            let (left, top, width, height) = fitted(bounds, size, scale);
                            video.place(left, top, width, height);
                            video.frame(
                                frame.map(|(area, size)| crop::Frame::of(area, size, scale)),
                            );
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }

    // single container avoids hover gap between icon and slider
    fn volume_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let along = self.volume.along();
        let place = self.slider.clone();
        div()
            .id("volume")
            .h(px(30.))
            .flex()
            .flex_none()
            .items_center()
            // hover tracked on wrapper, clickable elements drop hover while pressed
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                this.over_volume = *over;
                cx.notify();
            }))
            .child(
                div()
                    .id("volume-icon")
                    .size(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .text_color(if self.volume.sounds() {
                        theme::text()
                    } else {
                        theme::faint()
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.mute(cx)))
                    .child(icon(self.volume.glyph()).text_size(px(16.))),
            )
            .when(self.over_volume || self.sliding, |control| {
                control.child(
                    div()
                        .id("volume-slider")
                        .relative()
                        .ml_1()
                        .mr_2()
                        .w(px(volume::SLIDER))
                        .h_full()
                        .flex()
                        .flex_none()
                        .items_center()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.sliding = true;
                                this.slide_to(event.position.x, cx);
                                cx.notify();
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
                                        .w(px(along * volume::SLIDER))
                                        .rounded_full()
                                        .bg(theme::text()),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(along * (volume::SLIDER - volume::KNOB)))
                                .size(px(volume::KNOB))
                                .rounded_full()
                                .bg(theme::text()),
                        ),
                )
            })
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.length > 0. && !self.busy();
        let can_save = ready && (self.trimmed() || self.cropped());
        let times = format!(
            "{} / {}",
            format::moment(self.at),
            format::moment(shown_length(self.length, self.said_length))
        );
        div()
            .h(px(52.))
            .px_4()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .child(
                div()
                    .id("play")
                    .size(px(32.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::raised())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
                    .child(
                        icon(if self.playing || self.plays_on {
                            PAUSE
                        } else {
                            PLAY
                        })
                        .text_size(px(13.)),
                    ),
            )
            .child(div().flex_none().text_sm().child(times))
            // last before spacer so expanding slider shifts nothing
            .child(self.volume_control(cx))
            .child(div().flex_1())
            .when_some(self.crop_saving.as_ref(), |row, (done, _)| {
                row.child(
                    div()
                        .flex_none()
                        .text_sm()
                        .text_color(theme::muted())
                        .child(format!("Cropping {}%", (done * 100.).round() as u32)),
                )
                .child(button("stop-crop", "Cancel", false).on_click(cx.listener(
                    |this, _, _, _| {
                        this.stop_saving_crop();
                    },
                )))
            })
            .when_some(self.apart.as_deref().map(tracks::sounds), |row, sounds| {
                row.child(self.sounds_button(cx))
                    .when(self.sounds_list, |row| {
                        row.child(self.sounds_list(sounds, cx))
                    })
                    .child(div().flex_none().w(px(1.)).h(px(20.)).bg(theme::border()))
            })
            .child(if can_save {
                button("save-copy", "Save copy", false).on_click(cx.listener(|this, _, _, cx| {
                    this.save(false, cx);
                }))
            } else {
                button_off("save-copy", "Save copy", false)
            })
            .child(if can_save {
                button("save", "Save", true).on_click(cx.listener(|this, _, _, cx| {
                    this.save(true, cx);
                }))
            } else {
                button_off("save", "Save", true)
            })
    }

    // fullscreen bottom bar, cuts region out of video hwnd
    fn full_screen_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let video = self.video.clone();
        let place = self.seek_line.clone();
        let along = (self.at / self.length.max(f64::MIN_POSITIVE)).clamp(0., 1.) as f32;
        let times = format!(
            "{} / {}",
            format::moment(self.at),
            format::moment(shown_length(self.length, self.said_length))
        );
        let held = self.holding.is_some();
        div()
            .id("full-screen-bar")
            .occlude()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(FULL_BAR))
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .bg(theme::panel())
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                this.over_bar = *over;
                cx.notify();
            }))
            // occlude blocks parent handlers too, so forward move and up events
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.mouse_moved(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.mouse_up(cx)),
            )
            .child(
                canvas(
                    move |bounds, window, _| {
                        if let Some(video) = &video {
                            video.cut(Some(in_pixels(bounds, 0., window.scale_factor())));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(
                div()
                    .id("full-screen-play")
                    .size(px(28.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
                    .child(
                        icon(if self.playing || self.plays_on {
                            PAUSE
                        } else {
                            PLAY
                        })
                        .text_size(px(13.)),
                    ),
            )
            .child(div().flex_none().text_sm().child(times))
            .child(
                div()
                    .id("seek-line")
                    .relative()
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.take_seek_line(event, cx);
                        }),
                    )
                    .child(
                        canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(if held || self.over_bar { 5. } else { 3. }))
                            .rounded_full()
                            .bg(theme::hover())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(along))
                                    .rounded_full()
                                    .bg(theme::accent()),
                            ),
                    )
                    .when(held || self.over_bar, |line| {
                        line.child(
                            div()
                                .absolute()
                                .left(relative(along))
                                .top(relative(0.5))
                                .ml(px(-SEEK_KNOB / 2.))
                                .mt(px(-SEEK_KNOB / 2.))
                                .size(px(SEEK_KNOB))
                                .rounded_full()
                                .bg(theme::text()),
                        )
                    }),
            )
            // inline error since video hwnd covers toasts in fullscreen
            .when_some(self.problem.clone(), |bar, problem| {
                bar.child(
                    div()
                        .id("full-screen-problem")
                        .flex_none()
                        .max_w(px(420.))
                        .truncate()
                        .text_sm()
                        .text_color(theme::muted())
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.problem = None;
                            cx.notify();
                        }))
                        .child(problem),
                )
            })
            .child(full_screen_button(true, cx))
    }

    fn pictures(&self) -> impl IntoElement {
        let track = self.track.get().size;
        let shape = self
            .video
            .as_ref()
            .and_then(|video| video.size())
            .map_or(USUAL_SHAPE, |(width, height)| {
                width as f32 / height.max(1) as f32
            });
        let shown = if self.strip.is_empty() {
            0
        } else {
            filmstrip::across(f32::from(track.width), f32::from(track.height), shape)
        };
        div()
            .absolute()
            .size_full()
            .flex()
            .overflow_hidden()
            .children((0..shown).map(|place| {
                let picture = self
                    .strip
                    .get(filmstrip::picture_for(place, shown, self.strip.len()))
                    .cloned()
                    .flatten();
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .when_some(picture, |space, picture| {
                        space.child(
                            img(picture)
                                .absolute()
                                .size_full()
                                .object_fit(ObjectFit::Cover),
                        )
                    })
            }))
    }

    fn trim_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let length = self.length.max(f64::MIN_POSITIVE);
        let along = |seconds: f64| relative((seconds / length).clamp(0., 1.) as f32);
        let dimmed = || div().absolute().h_full().bg(gpui::black().opacity(0.62));
        let (from, to) = kept(self.start, self.end, self.length);
        let (from, to, across) = (relative(from), relative(to), relative(to - from));
        let place = self.track.clone();
        div().px_4().pb_4().flex_none().child(
            div()
                .id("trim")
                .relative()
                .flex()
                .flex_col()
                .gap(px(RULER_GAP))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.take_hold(event, cx);
                    }),
                )
                .child(div().relative().mx(px(GRIP)).h(px(RULER)).children(
                    ticks(self.length).into_iter().map(|tick| {
                        div()
                            .absolute()
                            .left(along(tick))
                            .h_full()
                            .pl_1()
                            .border_l_1()
                            .border_color(theme::border())
                            .text_xs()
                            .line_height(relative(1.))
                            .text_color(theme::faint())
                            .child(format::length(Duration::from_secs_f64(tick)))
                    }),
                ))
                .child(
                    div()
                        .h(px(BAR))
                        .rounded_md()
                        .bg(theme::panel())
                        .border_1()
                        .border_color(theme::border())
                        .child(
                            div()
                                .relative()
                                .mx(px(GRIP))
                                .h_full()
                                .child(
                                    canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                                        .absolute()
                                        .size_full(),
                                )
                                .child(self.pictures())
                                .child(dimmed().left_0().w(from))
                                .child(dimmed().left(to).right_0())
                                // bookmarks drawn above dimming so markers outside trim stay visible
                                .children(self.marked().into_iter().flat_map(|seconds| {
                                    [
                                        div()
                                            .absolute()
                                            .left(along(seconds))
                                            .ml(px(-BOOKMARK.0 / 2.))
                                            .w(px(BOOKMARK.0))
                                            .h_full()
                                            .bg(theme::bookmark()),
                                        div()
                                            .absolute()
                                            .top(px(-BOOKMARK.1 / 2.))
                                            .left(along(seconds))
                                            .ml(px(-BOOKMARK.1 / 2.))
                                            .size(px(BOOKMARK.1))
                                            .rounded_full()
                                            .bg(theme::bookmark()),
                                    ]
                                }))
                                .child(
                                    div()
                                        .absolute()
                                        .left(from)
                                        .w(across)
                                        .h_full()
                                        .border_t_2()
                                        .border_b_2()
                                        .border_color(theme::accent()),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .left(from)
                                        .ml(px(-GRIP))
                                        .w(px(GRIP))
                                        .h_full()
                                        .rounded_l_md()
                                        .bg(theme::accent())
                                        .cursor_col_resize(),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .left(to)
                                        .w(px(GRIP))
                                        .h_full()
                                        .rounded_r_md()
                                        .bg(theme::accent())
                                        .cursor_col_resize(),
                                ),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(GRIP))
                        .right(px(GRIP))
                        .child(
                            div()
                                .absolute()
                                .left(along(self.at))
                                .ml(px(-1.))
                                .w(px(2.))
                                .h_full()
                                .bg(theme::text()),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(along(self.at))
                                .ml(px(-TAB.0 / 2.))
                                .w(px(TAB.0))
                                .h(px(TAB.1))
                                .rounded_t(px(3.))
                                .rounded_b(px(TAB.0 / 2.))
                                .bg(theme::text()),
                        ),
                ),
        )
    }
}

// writes mute metadata and promotes matching track, retrying while file unlocks
pub fn write_muted(clip: &Path, muted: Muted) {
    let _work = work::begin();
    for attempt in 1..=WRITE_TRIES {
        match echo_core::mp4::mark_muted(clip, muted) {
            Ok(()) => {
                if let Err(e) = tracks::lead(clip) {
                    eprintln!("other players play what is muted in the clip: {e}");
                }
                return;
            }
            Err(e) if attempt == WRITE_TRIES => {
                eprintln!(
                    "what is muted in {} was not written into it: {e}",
                    clip.display()
                );
            }
            Err(_) => std::thread::sleep(WRITE_WAIT),
        }
    }
}

// waits for unlock then recycles once; retrying would re-prompt oversized-file dialog
fn recycle(clip: &Path) -> std::io::Result<()> {
    free(clip, FREE_TRIES, FREE_WAIT);
    files::recycle(clip)
}

// polls exclusive open until file is no longer held
fn free(file: &Path, tries: u32, wait: Duration) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    for attempt in 1..=tries {
        // share_mode(0) fails while any handle is open
        match std::fs::File::options().read(true).share_mode(0).open(file) {
            Ok(_) => return true,
            Err(e) if e.raw_os_error() != Some(SHARING_VIOLATION) => return false,
            Err(_) if attempt < tries => std::thread::sleep(wait),
            Err(_) => {}
        }
    }
    false
}

fn looked_at() -> bool {
    std::env::var_os("ECHO_SHOW").is_some()
}

pub fn own_window(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

// cutout corner radii matching rounded_md and rounded_lg
const LIST_CORNER: f32 = 6.;
const BOX_CORNER: f32 = 8.;

// cuts video hwnd region so popup list shows through
fn hole(video: Option<Rc<Video>>) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            if let Some(video) = &video {
                video.cut(Some(in_pixels(bounds, LIST_CORNER, window.scale_factor())));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

// cuts video hwnd region for modal, inset -1px to cover border, re-reads video on render
pub fn box_hole(player: Option<WeakEntity<Player>>) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let video = player
                .and_then(|player| player.upgrade())
                .and_then(|player| player.read(cx).video.clone());
            if let Some(video) = video {
                video.cut(Some(in_pixels(bounds, BOX_CORNER, window.scale_factor())));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top(px(-1.))
    .left(px(-1.))
    .right(px(-1.))
    .bottom(px(-1.))
}

// converts bounds and corner radius to outward-rounded physical pixels
fn in_pixels(space: Bounds<Pixels>, corner: f32, scale: f32) -> crate::video::Hole {
    (
        (
            (f32::from(space.left()) * scale).floor() as i32,
            (f32::from(space.top()) * scale).floor() as i32,
            (f32::from(space.right()) * scale).ceil() as i32,
            (f32::from(space.bottom()) * scale).ceil() as i32,
        ),
        (corner * scale).round() as i32,
    )
}

fn shown_length(length: f64, said: f64) -> f64 {
    if length > 0. { length } else { said }
}

// aspect-fitted rect in physical pixels (left, top, width, height)
fn fitted(space: Bounds<Pixels>, picture: (u32, u32), scale: f32) -> (i32, i32, i32, i32) {
    let (left, top) = (
        f32::from(space.origin.x) * scale,
        f32::from(space.origin.y) * scale,
    );
    let (wide, high) = (
        f32::from(space.size.width) * scale,
        f32::from(space.size.height) * scale,
    );
    let shape = picture.0 as f32 / picture.1.max(1) as f32;
    let (width, height) = if wide / high.max(1.) > shape {
        (high * shape, high)
    } else {
        (wide, wide / shape)
    };
    (
        (left + (wide - width) / 2.).round() as i32,
        (top + (high - height) / 2.).round() as i32,
        width.round() as i32,
        height.round() as i32,
    )
}

// aspect-fitted rect in logical window pixels
fn laid_out(space: Bounds<Pixels>, picture: (u32, u32)) -> Bounds<Pixels> {
    let (wide, high) = (f32::from(space.size.width), f32::from(space.size.height));
    let shape = picture.0 as f32 / picture.1.max(1) as f32;
    let (width, height) = if wide / high.max(1.) > shape {
        (high * shape, high)
    } else {
        (wide, wide / shape)
    };
    Bounds::new(
        point(
            space.origin.x + px((wide - width) / 2.),
            space.origin.y + px((high - height) / 2.),
        ),
        gpui::size(px(width), px(height)),
    )
}

// hit-tests handles lying outside start..end, else playhead
fn grip_at(x: f32, start: f32, end: f32) -> Grip {
    let on_start = x >= start - GRIP - REACH && x <= start + REACH;
    let on_end = x >= end - REACH && x <= end + GRIP + REACH;
    match (on_start, on_end) {
        // pick nearer handle when hit areas overlap
        (true, true) if (x - start).abs() <= (x - end).abs() => Grip::Start,
        (true, true) | (false, true) => Grip::End,
        (true, false) => Grip::Start,
        (false, false) => Grip::Playhead,
    }
}

// restarts from start handle if resting at end handle or eof
fn starts_again_at(at: f64, start: f64, end: f64, length: f64) -> Option<f64> {
    ((at - end).abs() < UNMOVED || at >= length - UNMOVED).then_some(start)
}

// true only on crossing end handle, not when already past
fn runs_into(before: f64, now: f64, end: f64) -> bool {
    before < end && now >= end
}

// normalized 0..1 trim span, full bar while duration unknown so filmstrip is undimmed
fn kept(start: f64, end: f64, length: f64) -> (f32, f32) {
    if length <= 0. {
        return (0., 1.);
    }
    let along = |seconds: f64| (seconds / length).clamp(0., 1.) as f32;
    (along(start), along(end))
}

fn marks(bookmarks: &[f64], length: f64) -> Vec<f64> {
    bookmarks
        .iter()
        .copied()
        .filter(|seconds| length > 0. && *seconds <= length)
        .collect()
}

// ruler tick intervals up to ~10 ticks, omitting near-end overflow
fn ticks(length: f64) -> Vec<f64> {
    const STEPS: [f64; 10] = [1., 2., 5., 10., 15., 30., 60., 120., 300., 600.];
    if length <= 0. {
        return Vec::new();
    }
    let step = STEPS
        .into_iter()
        .find(|step| length / step <= 10.)
        .unwrap_or(1800.);
    (0..)
        .map(|tick| f64::from(tick) * step)
        .take_while(|tick| *tick <= length - step * 0.4 || *tick == 0.)
        .collect()
}

fn bar_shows(playing: bool, kept: bool, since_moved: Option<Duration>) -> bool {
    !playing || kept || since_moved.is_some_and(|since| since < BAR_STAYS)
}

fn along_line(x: Pixels, line: Bounds<Pixels>) -> f32 {
    (f32::from(x - line.origin.x) / f32::from(line.size.width).max(1.)).clamp(0., 1.)
}

fn full_screen_button(full: bool, cx: &mut Context<Player>) -> impl IntoElement {
    div()
        .id("full-screen-button")
        .size(px(28.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_md()
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(cx.listener(|this, _, window, cx| this.toggle_full_screen(window, cx)))
        .child(corners(full))
}

// two bordered boxes, a font glyph mismatches stroke weight and overshoots corners
fn crop_icon(colour: gpui::Rgba) -> impl IntoElement {
    let (side, arm, thick) = CROP_ICON;
    crop_icon_sized(side, arm, thick, colour)
}

pub fn crop_icon_sized(side: f32, arm: f32, thick: f32, colour: gpui::Rgba) -> gpui::Div {
    let angle = |left: f32, top: f32| {
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .size(px(side - arm))
            .border_color(colour)
    };
    div()
        .relative()
        .flex_none()
        .size(px(side))
        .child(angle(arm, 0.).border_l(px(thick)).border_b(px(thick)))
        .child(angle(0., arm).border_t(px(thick)).border_r(px(thick)))
}

// custom fullscreen icon, font lacks borderless corners
fn corners(turned_in: bool) -> impl IntoElement {
    let (side, arm, thick) = CORNERS;
    let corner = |top: bool, left: bool| {
        let (top_arm, left_arm) = (top != turned_in, left != turned_in);
        div()
            .absolute()
            .size(px(arm))
            .when(top, |c| c.top_0())
            .when(!top, |c| c.bottom_0())
            .when(left, |c| c.left_0())
            .when(!left, |c| c.right_0())
            .border_color(theme::text())
            .when(top_arm, |c| c.border_t(px(thick)))
            .when(!top_arm, |c| c.border_b(px(thick)))
            .when(left_arm, |c| c.border_l(px(thick)))
            .when(!left_arm, |c| c.border_r(px(thick)))
    };
    div()
        .relative()
        .size(px(side))
        .child(corner(true, true))
        .child(corner(true, false))
        .child(corner(false, true))
        .child(corner(false, false))
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow();
        if self.playing {
            // tick every frame for playhead and fullscreen bar hide timer
            window.request_animation_frame();
        }
        // gpui toggles fullscreen asynchronously, sync state here
        let full = window.is_fullscreen();
        if full != self.full {
            self.full = full;
            self.over_bar = false;
            // briefly show bar on entering fullscreen
            self.moved = full.then(|| (window.mouse_position(), Instant::now()));
            if let Some(video) = self.video.as_ref().filter(|_| !self.under_box) {
                video.cut(None);
            }
        }
        // modal owns video cutout when open
        let bar = full && !self.under_box && self.bar_up();
        // clear hover since hidden bar misses mouse-leave
        if !bar {
            self.over_bar = false;
        }
        if full
            && !bar
            && !self.under_box
            && let Some(video) = &self.video
        {
            video.cut(None);
        }
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.keys)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "space" => this.toggle(cx),
                    "escape" if this.menu => this.show_menu(false, cx),
                    "escape" if this.sounds_list => this.show_sounds(false, cx),
                    "escape" if this.cropping => this.close_crop(cx),
                    "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
                    "escape" => cx.emit(Event::Closed),
                    _ => {}
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.mouse_moved(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.mouse_up(cx)),
            )
            .when(!full, |player| player.child(self.header(cx)))
            .child(self.picture(cx))
            .when(!full, |player| {
                player.child(self.controls(cx)).child(self.trim_bar(cx))
            })
            .when(bar, |player| player.child(self.full_screen_bar(cx)))
            // toast sits over trim bar, fullscreen shows errors in bar instead
            .when_some(self.problem.clone().filter(|_| !full), |player, problem| {
                player.child(toast(
                    problem,
                    cx.listener(|this, _, _, cx| {
                        this.problem = None;
                        cx.notify();
                    }),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn a_clip_opened_again_as_it_was_has_its_handles_where_they_were() {
        assert_eq!(handles_in(Some((2., 8.)), 10.), (2., 8.));
        assert_eq!(handles_in(Some((2., 10.01)), 10.), (2., 10.));
        assert_eq!(handles_in(None, 10.), (0., 10.));
        assert_eq!(handles_in(Some((2., 8.)), 5.), (0., 5.));
    }

    #[test]
    fn the_picture_fits_inside_its_space_and_keeps_its_shape() {
        let space = Bounds::new(point(px(10.), px(20.)), size(px(800.), px(600.)));
        assert_eq!(fitted(space, (1600, 900), 1.), (10, 95, 800, 450));
        assert_eq!(fitted(space, (600, 900), 1.), (210, 20, 400, 600));
        assert_eq!(fitted(space, (1600, 900), 1.5), (15, 143, 1200, 675));
    }

    #[test]
    fn the_full_screen_bar_goes_only_while_the_clip_plays_and_the_mouse_is_still() {
        let moved = |ms| Some(Duration::from_millis(ms));
        assert!(bar_shows(false, false, None));
        assert!(bar_shows(false, false, moved(60_000)));
        assert!(bar_shows(true, false, moved(100)));
        assert!(!bar_shows(true, false, moved(2_500)));
        assert!(!bar_shows(true, false, None));
        assert!(bar_shows(true, true, moved(60_000)));
    }

    #[test]
    fn a_press_on_the_seek_line_is_how_far_along_it_it_lies() {
        let line = Bounds::new(point(px(100.), px(0.)), size(px(400.), px(48.)));
        assert_eq!(along_line(px(100.), line), 0.);
        assert_eq!(along_line(px(300.), line), 0.5);
        assert_eq!(along_line(px(500.), line), 1.);
        assert_eq!(along_line(px(40.), line), 0.);
        assert_eq!(along_line(px(900.), line), 1.);
    }

    #[test]
    fn a_box_in_the_screens_pixels_takes_in_every_pixel_it_touches() {
        let space = Bounds::new(point(px(10.), px(20.)), size(px(210.), px(106.)));
        assert_eq!(in_pixels(space, 8., 1.), ((10, 20, 220, 126), 8));
        // 125% scale: 12.5..275 and 25..157.5 round outward
        assert_eq!(in_pixels(space, 6., 1.25), ((12, 25, 275, 158), 8));
    }

    #[test]
    fn a_press_takes_the_handle_it_is_on_or_moves_play() {
        assert_eq!(grip_at(95., 100., 300.), Grip::Start);
        assert_eq!(grip_at(87., 100., 300.), Grip::Start);
        assert_eq!(grip_at(305., 100., 300.), Grip::End);
        assert_eq!(grip_at(200., 100., 300.), Grip::Playhead);
        assert_eq!(grip_at(40., 100., 300.), Grip::Playhead);
        assert_eq!(grip_at(360., 100., 300.), Grip::Playhead);
        assert_eq!(grip_at(101., 100., 104.), Grip::Start);
        assert_eq!(grip_at(103.5, 100., 104.), Grip::End);
    }

    #[test]
    fn bookmarks_are_marked_once_the_length_is_known() {
        let saved = [0., 12.5, 3600., 7300.];
        assert!(marks(&saved, 0.).is_empty());
        assert_eq!(marks(&saved, 7200.), [0., 12.5, 3600.]);
        assert!(marks(&[], 30.).is_empty());
    }

    #[test]
    fn the_time_reads_the_files_length_until_the_engine_has_its_own() {
        assert_eq!(shown_length(0., 30.), 30.);
        assert_eq!(shown_length(29.97, 30.), 29.97);
        assert_eq!(shown_length(0., 0.), 0.);
    }

    #[test]
    fn muting_picks_the_track_that_holds_what_is_left() {
        use tracks::{DISCORD, GAME, MIC, PC};
        let three = tracks::layout(PC | MIC);
        assert_eq!(heard(&three, 0), Heard::Tracks(vec![0]));
        assert_eq!(heard(&three, MIC), Heard::Tracks(vec![1]));
        assert_eq!(heard(&three, PC), Heard::Tracks(vec![2]));
        assert_eq!(heard(&three, PC | MIC), Heard::Nothing);
        let four = tracks::layout(PC | MIC | DISCORD);
        assert_eq!(heard(&four, 0), Heard::Tracks(vec![0]));
        assert_eq!(heard(&four, DISCORD), Heard::Tracks(vec![1, 2]));
        assert_eq!(heard(&four, PC | MIC | DISCORD), Heard::Nothing);
        let five = tracks::layout(PC | GAME | MIC | DISCORD);
        assert_eq!(heard(&five, 0), Heard::Tracks(vec![0]));
        assert_eq!(heard(&five, GAME), Heard::Tracks(vec![2, 3, 4]));
        assert_eq!(heard(&five, GAME | MIC | DISCORD), Heard::Tracks(vec![2]));
        assert_eq!(heard(&five, PC), Heard::Tracks(vec![3, 4]));
        assert_eq!(heard(&five, PC | MIC | DISCORD), Heard::Nothing);
    }

    #[test]
    fn all_audio_and_game_only_behave_as_linked_checkboxes() {
        use tracks::{DISCORD, GAME, MIC, PC};
        let both = PC | GAME | MIC | DISCORD;
        let default = Muted::default();
        let game_only = switched(default, both, Source::Game);
        assert_eq!((game_only.game, game_only.game_only), (false, true));
        assert_eq!(tracks::wanted(both, game_only.byte()), GAME | MIC | DISCORD);
        let neither = switched(game_only, both, Source::Game);
        assert_eq!((neither.game, neither.game_only), (true, false));
        assert_eq!(tracks::wanted(both, neither.byte()), MIC | DISCORD);
        let back = switched(game_only, both, Source::All);
        assert_eq!(back, default);
        assert_eq!(switched(neither, both, Source::All), default);
        assert_eq!(switched(default, both, Source::All), neither);
        assert_eq!(switched(neither, both, Source::Game), game_only);
        let only_game = GAME | MIC;
        let muted = switched(default, only_game, Source::Game);
        assert_eq!((muted.game, muted.game_only), (true, false));
        assert_eq!(switched(muted, only_game, Source::Game), default);
    }

    #[test]
    fn a_file_is_free_once_nothing_holds_it_open() {
        // per-pid name avoids parallel test contention
        let file = std::env::temp_dir().join(format!("echo-free-test-{}.txt", std::process::id()));
        std::fs::write(&file, "a test file from Echo, safe to delete").unwrap();
        let wait = Duration::from_millis(5);
        let held = std::fs::File::open(&file).unwrap();
        assert!(!free(&file, 3, wait));
        drop(held);
        // generous timeout in case av scans fresh file
        assert!(free(&file, 200, wait));
        std::fs::remove_file(&file).unwrap();
        assert!(!free(&file, 1000, Duration::from_secs(1)));
    }

    #[test]
    fn a_clip_holds_its_sounds_apart_with_more_than_one_track() {
        use tracks::{DISCORD, GAME, MIC, PC};
        let (picture, sound) = ((false, true), (true, false));
        // legacy 3-track layout without metadata
        assert_eq!(
            held_apart(&[picture, sound, sound, sound], None),
            Some(tracks::layout(PC | MIC))
        );
        let four = tracks::layout(PC | MIC | DISCORD);
        assert_eq!(
            held_apart(&[&[picture][..], &[sound; 4]].concat(), Some(four.clone())),
            Some(four)
        );
        let five = tracks::layout(PC | GAME | MIC | DISCORD);
        assert_eq!(
            held_apart(&[&[picture][..], &[sound; 5]].concat(), Some(five.clone())),
            Some(five)
        );
        let two = tracks::layout(PC | GAME);
        assert_eq!(
            held_apart(&[picture, sound, sound], Some(two.clone())),
            Some(two)
        );
        assert_eq!(held_apart(&[picture, sound], Some(vec![PC])), None);
        assert_eq!(held_apart(&[picture], None), None);
        assert_eq!(held_apart(&[picture, sound, sound], None), None);
        assert_eq!(held_apart(&[], None), None);
    }

    #[test]
    fn a_clip_not_loaded_yet_is_shown_whole() {
        assert_eq!(kept(0., 0., 0.), (0., 1.));
        assert_eq!(kept(0., 30., 30.), (0., 1.));
        assert_eq!(kept(7.5, 22.5, 30.), (0.25, 0.75));
        assert_eq!(kept(-1., 40., 30.), (0., 1.));
    }

    #[test]
    fn play_starts_where_the_line_is_and_stops_at_the_end_handle_it_runs_into() {
        assert_eq!(starts_again_at(12., 5., 20., 30.), None);
        assert_eq!(starts_again_at(2., 5., 20., 30.), None);
        assert_eq!(starts_again_at(26., 5., 20., 30.), None);
        assert_eq!(starts_again_at(20., 5., 20., 30.), Some(5.));
        assert_eq!(starts_again_at(30., 5., 20., 30.), Some(5.));
        assert_eq!(starts_again_at(30., 0., 30., 30.), Some(0.));

        assert!(runs_into(19.99, 20.01, 20.));
        assert!(!runs_into(12., 12.02, 20.));
        assert!(!runs_into(2., 2.02, 20.));
        assert!(!runs_into(26., 26.02, 20.));
    }

    #[test]
    fn the_bar_is_marked_at_round_times() {
        assert_eq!(ticks(4.), vec![0., 1., 2., 3.]);
        assert_eq!(ticks(30.3), vec![0., 5., 10., 15., 20., 25.]);
        assert_eq!(ticks(120.), vec![0., 15., 30., 45., 60., 75., 90., 105.]);
        assert_eq!(ticks(0.3), vec![0.]);
        assert!(ticks(0.).is_empty());
    }
}
