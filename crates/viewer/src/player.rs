//! One clip, played in the window, over the bar that trims it: two handles for where the
//! clip should start and end, and the place play has reached between them.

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
use futures::channel::{mpsc, oneshot};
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

/// Height of the trim bar, and width of each of its two handles.
const BAR: f32 = 56.;
const GRIP: f32 = 10.;
/// Height of the row of times over the bar, and the gap between the two.
const RULER: f32 = 18.;
const RULER_GAP: f32 = 4.;
/// Width and height of the tab on top of the line where play is.
const TAB: (f32, f32) = (12., 15.);
/// Width of the line where a clip was saved in a recording, and of the dot on top of it.
const BOOKMARK: (f32, f32) = (2., 8.);
/// How much narrower than the window the bar's track is: the player's edges and the two
/// handles' room.
const BAR_INSET: f32 = 2. * 16. + 2. * GRIP;
/// The shape pictures along the bar are taken to have until the clip's own is known.
const USUAL_SHAPE: f32 = 16. / 9.;
/// A press this close to a handle takes hold of it.
const REACH: f32 = 4.;
/// The two handles are never closer together than this many seconds.
const SHORTEST: f64 = 0.5;
/// Handles this close to the clip's ends count as not moved.
const UNMOVED: f64 = 0.05;
/// A seek the engine has not answered after this long is taken as done.
const SEEK_PATIENCE: Duration = Duration::from_secs(1);

/// Windows' icons for play, pause and back.
const PLAY: &str = "\u{e768}";
const PAUSE: &str = "\u{e769}";
const BACK: &str = "\u{e72b}";
/// Windows' magnifying glass with a plus in it, before how far the picture is zoomed,
/// and how far under the middle of the header it is drawn to sit level with the text.
const ZOOM: &str = "\u{e8a3}";
const ZOOM_DROP: f32 = 1.5;
/// The full screen button's corners: the side of the square they mark, how long each
/// arm is and how thick.
const CORNERS: (f32, f32, f32) = (14., 5., 1.5);
/// The crop button's icon: its whole size, how far each line runs past the square, and
/// how thick, as the corners are.
const CROP_ICON: (f32, f32, f32) = (17., 3., 1.5);
/// How tall the full screen bar is, how long it stays after the mouse last moved while
/// the clip plays, and the side of the knob on its line.
const FULL_BAR: f32 = 48.;
const BAR_STAYS: Duration = Duration::from_millis(2500);
const SEEK_KNOB: f32 = 12.;
/// A press this close to the crop's frame, in the window's pixels, takes hold of its edge.
const CROP_REACH: f32 = 10.;
/// The crop's corner marks: how long each arm is and how thick, and an edge's mark.
const CROP_CORNER: (f32, f32) = (22., 3.);
const CROP_EDGE: f32 = 26.;
/// How much of the picture outside the crop is dimmed.
const CROP_DIM: f32 = 0.62;
/// A press on the zoomed picture that moves this many of the window's pixels drags it,
/// and plays nothing.
const DRAG_FROM: f32 = 3.;
/// The still the frame is drawn over fits inside this.
const STILL_WITHIN: (u32, u32) = (1920, 1080);
/// A list that drops up.
const CHEVRON_UP: &str = "\u{e70e}";
/// A speaker and a microphone, and each crossed out.
pub const SPEAKER: &str = "\u{e767}";
pub const SPEAKER_OFF: &str = "\u{e74f}";
pub const MICROPHONE: &str = "\u{e720}";
pub const MICROPHONE_OFF: &str = "\u{ec54}";
/// A game controller outline, for a clip's isolated game audio.
const CONTROLLER: &[u8] = include_bytes!("../assets/controller.svg");
/// Discord's mark, one colour, for what Discord played (Simple Icons' drawing of it). It
/// names Discord's sound, beside the font's own icons for the others.
const DISCORD: &[u8] = include_bytes!("../assets/discord.svg");
/// A circle crossed through, laid over the mark's corner when Discord is muted, as the
/// microphone's own crossed-out icon has it.
const CROSSED: &str = "\u{e733}";

/// A game controller icon, `size` a side, in `color`.
pub fn controller_icon(size: f32, color: impl Into<gpui::Hsla>) -> gpui::Svg {
    gpui::svg()
        .data(CONTROLLER)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// Discord's mark, `size` a side, in `color`: a drawing takes no colour from what it is
/// in.
pub fn discord_logo(size: f32, color: impl Into<gpui::Hsla>) -> gpui::Svg {
    gpui::svg()
        .data(DISCORD)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// Discord's mark crossed out, `size` a side, in `color`: a smaller crossed circle over
/// its lower right corner, on `behind` so the mark stops short of it.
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
/// How many times a mute is written into a clip's file, and how long between: whatever
/// was reading the clip may take a moment to have let go of it.
const WRITE_TRIES: u32 = 10;
const WRITE_WAIT: Duration = Duration::from_millis(50);
/// How many times, and how far apart, a clip that was open here is looked at for whether
/// it has been let go of, before it is sent to the Recycle Bin: a thread making a
/// picture of it finishes that one first.
const FREE_TRIES: u32 = 10;
const FREE_WAIT: Duration = Duration::from_millis(100);
/// How long after the engine says a clip is ready its picture is shown, should the
/// engine never say its first picture is: that usually comes well within this.
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(250);
/// How long the card's picture stays drawn under the engine's once that is on the window.
const POSTER_STAYS: Duration = Duration::from_millis(100);
/// How long until a clip another program is reading is tried again, to write what was
/// muted in it here.
const HELD_WAIT: Duration = Duration::from_secs(1);

/// The sounds a clip can hold apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    All,
    Game,
    Mic,
    Discord,
}

impl Source {
    /// Its bit in what a sound track holds and in what is muted.
    fn bit(self) -> u8 {
        match self {
            Source::All => tracks::PC,
            Source::Game => tracks::GAME,
            Source::Mic => tracks::MIC,
            Source::Discord => tracks::DISCORD,
        }
    }
}

/// What `muted` becomes when `source` is clicked in a clip holding `available` sounds.
/// When a clip holds both all PC audio and the game's own sound, clicking either ticks it
/// and unticks the other; clicking the one already ticked unticks both.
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

/// What of a clip's sound plays.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Heard {
    /// Some of its sound tracks, counted from 0, together.
    Tracks(Vec<usize>),
    Nothing,
}

/// What plays with `muted` sounds left out of a clip whose sound tracks hold these: the
/// track ready mixed of what is left, or the tracks of each sound left alone, which the
/// engine mixes as it plays them.
fn heard(held: &[u8], muted: u8) -> Heard {
    tracks::heard(held, muted).map_or(Heard::Nothing, Heard::Tracks)
}

/// What each sound track of a clip holds, when it holds sounds that can be muted apart:
/// more than one track. `tracks` are the clip's tracks as `Video::tracks` gives them (each:
/// is it sound), and `marked` what its file says they hold.
fn held_apart(tracks: &[(bool, bool)], marked: Option<Vec<u8>>) -> Option<Vec<u8>> {
    let count = tracks.iter().filter(|(sound, _)| *sound).count();
    tracks::held(count, marked).filter(|held| held.len() > 1)
}

/// What the player tells the window.
pub enum Event {
    /// The player was left.
    Closed,
    /// The clip at this path was written (a new one, or one cut down under its old name)
    /// or was deleted.
    Changed(PathBuf),
    /// The player has let go of the clip at this path for another, and this is to be
    /// written into its file (`write_muted`): which of its sounds are muted.
    Left(PathBuf, Muted),
    /// Which of the clip's sounds are muted was written into its file as it plays.
    Muted(PathBuf),
    /// Compress was picked from the clip's menu. What comes of it is to be muted as the
    /// clip is here.
    Compress(ClipFile, Muted),
    /// Save audio was picked from the clip's menu: the box opens with the sounds heard
    /// here ticked, and saves the part kept between the handles if they were moved.
    SaveAudio(ClipFile, Muted, Option<(Duration, Duration)>),
    /// The clip was made a favourite, or no longer one, from its menu.
    Favourited,
    /// Save or Save copy was pressed with a crop asked for. The window crops the clip, so
    /// that it goes on with the player left, and tells the player how far along it is
    /// (`crop_progress`) and when it is done (`crop_ended`); the stop is the player's
    /// Cancel.
    Crop(ClipFile, crop::Asked, compress::Stop),
    /// Save or Save copy was pressed with the handles moved and no crop asked for. The
    /// window cuts the clip down, for the same reason, and says when it is done
    /// (`save_ended`).
    Save(ClipFile, trim::Asked),
    /// Restore original was picked from the clip's menu. The window does it, for the same
    /// reason, and says when it is done (`restore_ended`).
    Restore(PathBuf),
}

/// Where the handles of a clip opened again go: where they were, in a clip that is as it
/// was, and at its ends with none kept.
fn handles_in(kept: Option<(f64, f64)>, length: f64) -> (f64, f64) {
    match kept {
        Some((start, end)) if start < end && end <= length + UNMOVED => (start, end.min(length)),
        _ => (0., length),
    }
}

/// What on the trim bar the mouse has hold of.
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
    /// Whether the clip starts playing as soon as it is ready.
    plays_when_ready: bool,
    /// The clip's length in seconds; nothing until the engine has read it.
    length: f64,
    /// Where the trimmed clip starts and ends, in seconds from the start of this one.
    start: f64,
    end: f64,
    /// Where the handles go once the clip, opened again as it was, says how long it is.
    handles: Option<(f64, f64)>,
    /// Where play is, or is on its way to.
    at: f64,
    playing: bool,
    /// What each of the clip's sound tracks holds, when it holds its sounds apart so that
    /// any can be muted; not known until the engine has read the clip.
    apart: Option<Vec<u8>>,
    /// Which sounds are muted or switched to game only: as the clip's file says when it is
    /// opened, then as the Audio tracks list leaves it.
    muted: Muted,
    /// Which of them the clip's file says are muted.
    said: Muted,
    /// One was muted or let be heard here, and that is not yet all written into the
    /// clip's file, whatever `said` is: it is, as it plays (`write_sounds`).
    unwritten: bool,
    /// The clip's file, kept from being deleted or replaced while it is open here.
    kept: Option<mutes::Kept>,
    /// Leave to write into it, while that is being done.
    writing: Option<mutes::Leave>,
    /// What the clip's tracks hold (`apart`) was read of the file the engine has open.
    /// Until then their places in it are not to change.
    mapped: bool,
    /// The clip's file says it was compressed already, and its menu does not offer it.
    compressed: bool,
    /// The viewer has cut, compressed or cropped the clip, and its menu offers its
    /// original back.
    edited: bool,
    /// The window is compressing the clip, or waiting to: its menu brings the box back.
    compressing: bool,
    /// The window is compressing another clip, or waiting to: this one's menu does not
    /// offer it until that is over.
    compressing_elsewhere: bool,
    /// Where in a recording each clip saved during it starts, in seconds. None in a clip.
    bookmarks: Vec<f64>,
    /// The engine has said it is playing, and not since that it stopped.
    rolling: bool,
    /// One of them was muted or let be heard while the clip stood still, and the engine
    /// has yet to be told.
    sound_due: bool,
    /// When the seek still in flight was asked for. The engine takes one at a time.
    seeking: Option<Instant>,
    /// The place to seek to once the one in flight lands.
    wanted: Option<f64>,
    holding: Option<Grip>,
    /// The clip was playing when the line where play is was taken hold of, and plays on
    /// from where the line is let go.
    plays_on: bool,
    /// Where the trim bar's track is on the window.
    track: Rc<Cell<Bounds<Pixels>>>,
    /// Pictures of the clip along its length, each there once it has been made.
    strip: Vec<Option<Arc<RenderImage>>>,
    /// Holds the clip's file open while they are being made.
    making: Option<filmstrip::Making>,
    saving: bool,
    /// The clip is on its way to the Recycle Bin, or is there.
    deleting: bool,
    /// The picture is off the window, for something of the window's own to show there.
    covered: bool,
    /// The engine has the clip's first picture. Its window is kept off this one until
    /// then: it has nothing of the clip to show.
    first_frame: bool,
    /// The clip's picture as its card showed it, drawn where the clip will show until
    /// the engine's own is there, so that opening a clip is never a black space. The
    /// gallery's own picture: never dropped from GPUI here.
    poster: Option<Arc<RenderImage>>,
    /// How long the clip's file says it is, in seconds: what the time reads until the
    /// engine has read the clip. Nothing in a file that does not say.
    said_length: f64,
    /// Shows the picture if the engine never says its first one is ready.
    _first_frame: Task<()>,
    /// Stops drawing the card's picture once the engine's is over it.
    _poster: Task<()>,
    /// The clip's menu is open, and shows through a hole cut in the picture.
    menu: bool,
    /// Where the button that opens the menu is on the window.
    menu_button: Rc<Cell<Bounds<Pixels>>>,
    /// The list of the clip's sounds to tick, dropped up from its button, is open, and
    /// shows through a hole cut in the picture as the menu does. Never both at once: the
    /// picture has one hole.
    sounds_list: bool,
    /// Where the button that opens that list is on the window.
    sounds_button: Rc<Cell<Bounds<Pixels>>>,
    /// How loud the clip plays here. No part of the clip: its file is never told.
    volume: Volume,
    /// The mouse is over the volume's icon or its slider, which shows the slider.
    over_volume: bool,
    /// The mouse has hold of the volume's slider.
    sliding: bool,
    /// Where the volume's slider is on the window.
    slider: Rc<Cell<Bounds<Pixels>>>,
    /// The part of the picture kept, in the picture's own pixels: nothing until the crop
    /// is first opened, then all of it until its frame is moved.
    crop: Option<Area>,
    /// The picture's size as the clip's file says, read when it is opened: the engine's
    /// can count rows the picture does not show.
    picture_size: Option<(u32, u32)>,
    /// The crop is open: its frame is drawn over a still of the clip, to be moved.
    cropping: bool,
    /// That still, once made. The picture is off the window while it shows.
    still: Option<Arc<RenderImage>>,
    /// What on the crop's frame the mouse has hold of, the frame then, and where it was
    /// taken.
    crop_hold: Option<(CropGrip, Area, Point<Pixels>)>,
    /// What on the crop's frame the mouse is over, for the cursor.
    crop_over: Option<CropGrip>,
    /// Where the space kept for the picture is on the window.
    space: Rc<Cell<Bounds<Pixels>>>,
    /// How far along a crop being saved is, from 0 to 1, and what stops it.
    crop_saving: Option<(f32, compress::Stop)>,
    /// How far in the picture is zoomed, by the wheel, and where.
    zoom: Zoom,
    /// The zoomed picture is held to be dragged: the zoom then, and where it was taken.
    pan_hold: Option<(Zoom, Point<Pixels>)>,
    /// The last press on the picture dragged it, so its click plays nothing.
    panned: bool,
    problem: Option<SharedString>,
    /// The window is full screen, as last drawn: only the picture shows, with a bar over
    /// its foot while the mouse moves or the clip stands still.
    full: bool,
    /// Where the mouse last moved to over the window, and when.
    moved: Option<(Point<Pixels>, Instant)>,
    /// The mouse is over the full screen bar.
    over_bar: bool,
    /// Where the full screen bar's line is on the window.
    seek_line: Rc<Cell<Bounds<Pixels>>>,
    /// A box (Compress, Save audio) stands over the player, and has the picture's hole.
    under_box: bool,
    keys: FocusHandle,
    _events: Task<()>,
    _pictures: Task<()>,
    _still: Task<()>,
    _writing: Task<()>,
    _released: Subscription,
}

impl EventEmitter<Event> for Player {}

impl Player {
    /// Opens `clip` to be played. `poster` is its picture as its card showed it, if the
    /// gallery had it: it is drawn where the clip will show until the clip does.
    pub fn new(
        clip: ClipFile,
        library: Library,
        poster: Option<Arc<RenderImage>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A clip is opened as it was left: with what was muted in it still muted.
        let about = echo_core::mp4::about(&clip.path);
        let said = about.muted;
        let mut player = Self {
            clip,
            library,
            video: None,
            // A window opened to be looked at plays only if asked to.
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
            // `ECHO_SHOW=player,menu` opens with the menu showing, for a look.
            menu: crate::shown("menu"),
            menu_button: Default::default(),
            // `ECHO_SHOW=player,tracks` opens with the sounds' list showing, for a look.
            sounds_list: crate::shown("tracks") && !crate::shown("menu"),
            sounds_button: Default::default(),
            // As the last clip left it, or the last opening of the window.
            volume: volume::now(),
            // `ECHO_SHOW=player,volume` opens with the slider showing, for a look.
            over_volume: crate::shown("volume"),
            sliding: false,
            slider: Default::default(),
            crop: None,
            picture_size: None,
            cropping: false,
            still: None,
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
            _still: Task::ready(()),
            _writing: Task::ready(()),
            _released: cx.on_release(|this: &mut Self, cx| {
                // Closed with the window and not left: what was muted is written here.
                if let Some((clip, muted)) = this.leave() {
                    write_muted(&clip, muted);
                    mutes::settle_on_closing(&clip);
                }
                // GPUI keeps a drawn picture until told to drop it.
                for picture in this.strip.drain(..).flatten().chain(this.still.take()) {
                    cx.drop_image(picture, None);
                }
            }),
        };
        player.open_on(poster, window, cx);
        window.focus(&player.keys, cx);
        player
    }

    /// Opens the clip's file afresh, paused at its start with the handles at its ends.
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A clip opened again is another file, or this one changed: the card's picture
        // is of the file as it was.
        self.open_on(None, window, cx);
    }

    /// Opens the clip's file again after it was let go of to be written over and was not:
    /// it is as it was, so the handles and the crop asked for stand.
    fn open_as_it_was(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let crop = self.crop;
        // Opened again before it had loaded, they are where they were still to go.
        let handles = self
            .handles
            .or_else(|| self.trimmed().then_some((self.start, self.end)));
        self.open(window, cx);
        (self.crop, self.handles) = (crop, handles);
    }

    /// Opens the clip's file as `open` does. With `poster`, the clip's picture as its
    /// card showed it, that is drawn where the clip will show until the engine has the
    /// clip's first picture, and the engine's window is kept off this one until then.
    /// With none there is nothing to show meanwhile, and the window is on this one from
    /// the start.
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
        // The clip's sound is set as it loads, whatever was waiting to be.
        (self.rolling, self.sound_due) = (false, false);
        // The pictures along the bar are of the file as it was.
        self.making = None;
        self._pictures = Task::ready(());
        for picture in self.strip.drain(..).flatten() {
            cx.drop_image(picture, Some(window));
        }
        // A crop is of the file as it was: a saved one is the whole of the new picture.
        self.close_crop(cx);
        self.crop = None;
        // A new engine shows the whole picture.
        (self.zoom, self.pan_hold, self.panned) = (Zoom::default(), None, false);
        // Over the card's picture, the engine's window waits for the clip's first one.
        (self.first_frame, self.poster) = (poster.is_none(), poster);
        (self._first_frame, self._poster) = (Task::ready(()), Task::ready(()));
        self.picture_size = echo_core::mp4::streams(&self.clip.path).and_then(|holds| holds.size);
        // Read each time: the file may be another, compressed since or a cut of this one.
        let about = echo_core::mp4::about(&self.clip.path);
        self.compressed = about.compressed;
        self.edited = about.edited();
        // And a cut saved over the file has only the bookmarks still in it.
        self.bookmarks = echo_core::mp4::bookmarks(&self.clip.path)
            .iter()
            .map(|bookmark| bookmark.start.as_secs_f64())
            .collect();
        // Started here, not when the engine has loaded the clip: the file says how long
        // it is at once. The bar has not been drawn the first time, so its width is
        // taken from the window's; it only decides which pictures are made first.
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
        // Without sound from before the clip is given: a window opened to be looked at
        // makes none, nor does a clip opened again after a save with both sounds muted.
        let muted = looked_at() || self.heard() == Heard::Nothing;
        let opened = own_window(window)
            .ok_or_else(|| "the window has no handle".to_owned())
            .and_then(|parent| {
                // Kept first: nothing can take the file's place from here on, so what is
                // read of it later is of the file the engine has.
                let kept = mutes::Kept::new(&self.clip.path).map_err(|e| e.to_string())?;
                Video::open(parent, &self.clip.path, muted, self.volume.heard(), events)
                    .map(|video| (kept, video))
                    .map_err(|e| e.to_string())
            });
        match opened {
            Ok((kept, video)) => {
                self.kept = Some(kept);
                self.video = Some(Rc::new(video));
                // Made hidden: on this window now, unless it waits for its first picture
                // or something of the window's own shows where it is.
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
                // Read now that the clip is held open, and once: its tracks change places
                // when what is muted in it does, which nothing but this player can do from
                // here on, and the engine goes on counting them as they were when it
                // opened it.
                let marked = echo_core::mp4::sounds(&self.clip.path);
                self.apart = held_apart(&video.tracks(), marked);
                self.mapped = true;
                self.sound(&video);
                // Muted before the clip was this far, or as it was being saved.
                self.write_sounds(cx);
                if let Some(length) = video.length() {
                    self.length = length;
                    (self.start, self.end) = handles_in(self.handles.take(), length);
                    // Only for a clip whose file did not say how long it is.
                    let width = f32::from(self.track.get().size.width);
                    self.picture_the_clip(length, width, cx);
                    // `ECHO_SHOW=trimmed` opens with the handles moved in, for a look.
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
                // The engine says its first picture is ready a few hundredths of a
                // second after this. Should it never, the picture is shown all the same.
                if !self.first_frame {
                    self._first_frame = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(FIRST_FRAME_WAIT).await;
                        let _ = this.update(cx, |this: &mut Self, cx| this.picture_came(cx));
                    });
                }
                // `ECHO_SHOW=crop` opens with the crop's frame moved in, for a look.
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
                // A mute made while the clip stood still is made now.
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

    /// What of the clip's sound plays. A clip that does not hold its sounds apart plays
    /// its first track whatever was muted in it before a save.
    fn heard(&self) -> Heard {
        match &self.apart {
            Some(held) => heard(held, self.muted().byte()),
            None => Heard::Tracks(vec![0]),
        }
    }

    /// Which of the clip's sounds are muted now. A clip that does not hold them apart has
    /// no buttons to change what its file says.
    fn muted(&self) -> Muted {
        if self.apart.is_some() {
            self.muted
        } else {
            self.said
        }
    }

    /// Takes the keyboard back, after something over the player had it.
    pub fn take_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.keys, cx);
    }

    /// Lets go of the clip's file for good, and gives what is then to be written into it
    /// (`write_muted`): which of its sounds are muted, if that was not all written as it
    /// played. Nothing while a save is under way: the cut is written muted as the clip is
    /// here.
    pub fn leave(&mut self) -> Option<(PathBuf, Muted)> {
        let muted = self.muted();
        // Nor for a clip that is being deleted: there is no file left to write it into.
        if (muted == self.said && !self.unwritten) || self.busy() {
            return None;
        }
        self.release_file();
        (self.said, self.unwritten) = (muted, false);
        Some((self.clip.path.clone(), muted))
    }

    /// Writes into the clip's file which of its sounds are muted, as it plays, and has
    /// other players play it without them (`mutes::settle_played`): it can be sent
    /// somewhere or opened elsewhere with the player still open. What cannot be done as
    /// it plays is done once it is left (`leave`).
    fn write_sounds(&mut self, cx: &mut Context<Self>) {
        // Not a clip something of ours is reading, or about to: its tracks would change
        // places under it.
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
                // Another program is reading it: again once it may have done.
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

    /// Stops what is muted being written into the clip's file. Whatever is left of it is
    /// still to be written. Nothing changes the file after this.
    fn stop_writing(&mut self) {
        if let Some(leave) = self.writing.take() {
            leave.take_back();
        }
    }

    /// Lets go of the clip's file: it cannot be moved or replaced while it is held open
    /// to play.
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

    /// Stands still while the clip is saved or compressed, letting go of its file if
    /// that is to replace it.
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

    /// Has the engine play that, once the clip is loaded. A window opened to be looked at
    /// stays without sound.
    fn sound(&self, video: &Video) {
        match self.heard() {
            Heard::Tracks(tracks) => {
                video.play_sound_tracks(&tracks);
                video.mute(looked_at());
            }
            Heard::Nothing => video.mute(true),
        }
    }

    /// Mutes a sound, lets it be heard again, or switches between all audio and game only.
    fn switch(&mut self, source: Source, cx: &mut Context<Self>) {
        let available = self.apart.as_deref().map_or(0, tracks::sounds);
        self.muted = switched(self.muted, available, source);
        if let Some(video) = &self.video {
            if self.playing && self.rolling {
                self.sound(video);
            } else {
                // ⚠️ Not while the clip stands still: the engine changes track, and then
                // drops the moves asked of it (it answers, and stays where it was). The
                // change waits for play, without sound until it is made, so nothing of
                // what was muted is heard first.
                video.mute(true);
                self.sound_due = true;
            }
        }
        // What was being written is of the sounds as they were before this.
        self.stop_writing();
        self.unwritten = true;
        self.write_sounds(cx);
        cx.notify();
    }

    /// Plays this loud from here on, this clip and the ones after it. The engine's own
    /// mute is left to which of the clip's sounds play: a volume muted is a level of
    /// nothing, which no change of track undoes.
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

    /// Mutes the clip with the volume's icon, or lets it be heard again.
    fn mute(&mut self, cx: &mut Context<Self>) {
        self.turn(self.volume.clicked(), cx);
        self.keep_volume(cx);
    }

    /// Takes the volume's slider to where the mouse is along it.
    fn slide_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let along = volume::fraction_at(f32::from(x - self.slider.get().origin.x));
        self.turn(self.volume.slid(along), cx);
    }

    /// Lets go of the volume's slider, if the mouse had hold of it.
    fn stop_sliding(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sliding) {
            self.keep_volume(cx);
            cx.notify();
        }
    }

    /// Writes the volume down for the next opening of the window: once when the slider
    /// is let go, not along the way.
    fn keep_volume(&self, cx: &mut Context<Self>) {
        let volume = self.volume;
        cx.background_spawn(async move {
            if let Err(e) = volume::keep(volume, &volume::file()) {
                eprintln!("the volume was not kept: {e}");
            }
        })
        .detach();
    }

    /// Starts making the pictures shown along the trim bar of a clip `length` seconds
    /// long, if they are not made or being made already. The ones that fit a bar `width`
    /// wide are made first; each shows as it arrives.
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
            // All made: the clip's file is no longer held for them.
            let _ = this.update(cx, |this: &mut Self, _| this.making = None);
        });
    }

    /// Moves to `seconds` into the clip. The engine is asked for one place at a time, and
    /// for the latest one wanted when that lands, so dragging never queues up seeks.
    fn seek(&mut self, seconds: f64) {
        let seconds = seconds.clamp(0., self.length);
        self.at = seconds;
        let Some(video) = &self.video else {
            return;
        };
        if self.seek_in_flight() {
            self.wanted = Some(seconds);
        } else {
            // One wanted before this, while a seek that was waited out was in flight, is
            // wanted no more.
            self.wanted = None;
            // Short of the very end, which would count as playing the clip out.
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
        // The crop is framed on a still: playing closes it, keeping what was asked for.
        if self.cropping {
            self.close_crop(cx);
        }
        // While the line is held the clip stands still, to play on when it is let go:
        // the button shows that as playing, and stops it.
        if std::mem::take(&mut self.plays_on) {
            cx.notify();
            return;
        }
        if self.playing {
            video.pause();
            self.playing = false;
        } else {
            // From where the line is, on the part kept or not.
            if let Some(start) = starts_again_at(self.at, self.start, self.end, self.length) {
                self.seek(start);
            }
            video.play();
            self.playing = true;
        }
        cx.notify();
    }

    /// Follows play while it runs, and stops it at the end handle when it runs into it.
    /// Play begun past the handle runs to the clip's end.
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
            // Play runs a few frames on before it hears the pause: back to the handle.
            self.seek(self.end);
        }
    }

    /// Takes the picture off the window while something of the window's own has to show
    /// where it is (a list dropped down from the top bar), and puts it back after. The
    /// picture is a window of its own, over anything drawn under it.
    pub fn cover(&mut self, covered: bool) {
        self.covered = covered;
        self.show_picture();
    }

    /// Says whether a box (Compress, Save audio) stands over the player. While it does,
    /// the box cuts its own hole in the picture (`box_hole`), so the clip's menu and its
    /// sounds list are closed, as the picture has one hole: a failed compress brings its
    /// box back unasked. Once it has gone the picture is made whole again.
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
            // What was muted just before the box came up.
            self.write_sounds(cx);
        }
    }

    /// Has the picture on the window unless a list of the top bar's shows where it is, or
    /// the crop's frame is drawn there over a still of it.
    fn show_picture(&self) {
        if let Some(video) = &self.video {
            video.show(self.first_frame && !self.covered && self.still.is_none());
        }
    }

    /// The engine has the clip's first picture: its window, kept off this one while it
    /// had nothing of the clip to show, goes on it. The card's picture stays drawn under
    /// it for a moment more, so that the space is never empty between the two, and is
    /// then let go of: left there, it would show wherever the picture is taken off or
    /// has a hole.
    fn picture_came(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.first_frame, true) {
            return;
        }
        self.show_picture();
        if let Some(video) = &self.video {
            // A clip standing still is painted once, perhaps before its window showed.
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

    /// The size of the picture the crop's frame is in, once it is known.
    fn crop_size(&self) -> Option<(u32, u32)> {
        self.picture_size
            .or_else(|| self.video.as_ref().and_then(|video| video.size()))
    }

    /// Whether a crop has been asked for: the frame moved off the picture's edges.
    fn cropped(&self) -> bool {
        match (self.crop, self.crop_size()) {
            (Some(crop), Some(size)) => !crop.is_whole(size),
            _ => false,
        }
    }

    /// Opens the crop: the clip stands still, and its frame is drawn over a still of the
    /// picture where play is, made off the window's thread. Until that comes the picture
    /// itself shows, standing still, with no frame over it: it is a window of its own,
    /// over anything drawn here, and has no part that lets what is under it through.
    fn open_crop(&mut self, cx: &mut Context<Self>) {
        let Some(size) = self.crop_size() else {
            return;
        };
        if self.busy() || self.length <= 0. || self.cropping {
            return;
        }
        if let Some(video) = &self.video {
            video.pause();
        }
        (self.playing, self.plays_on) = (false, false);
        self.menu = false;
        self.sounds_list = false;
        if let Some(video) = &self.video {
            video.cut(None);
        }
        self.crop.get_or_insert(Area::whole(size));
        self.cropping = true;
        let (made, still) = oneshot::channel();
        let time = Duration::from_secs_f64(self.at.max(0.));
        filmstrip::still(self.clip.path.clone(), time, STILL_WITHIN, made);
        self._still = cx.spawn(async move |this, cx| {
            let Ok(Some(still)) = still.await else {
                // No still, no frame: the crop closes and says so.
                let _ = this.update(cx, |this: &mut Self, cx| {
                    if this.cropping {
                        this.close_crop(cx);
                        this.problem = Some("No picture of the clip to crop could be made.".into());
                    }
                });
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| {
                let still = Arc::new(still);
                if this.cropping {
                    this.still = Some(still);
                    this.show_picture();
                    cx.notify();
                } else {
                    cx.drop_image(still, None);
                }
            });
        });
        cx.notify();
    }

    /// Closes the crop, keeping what was asked for: the picture comes back, and what was
    /// asked for stands until it is saved or the clip is opened again.
    fn close_crop(&mut self, cx: &mut Context<Self>) {
        self.cropping = false;
        (self.crop_hold, self.crop_over) = (None, None);
        self._still = Task::ready(());
        if let Some(still) = self.still.take() {
            cx.drop_image(still, None);
        }
        self.show_picture();
        cx.notify();
    }

    /// Puts the crop's frame back round the whole picture.
    fn reset_crop(&mut self, cx: &mut Context<Self>) {
        if let Some(size) = self.crop_size() {
            self.crop = Some(Area::whole(size));
        }
        cx.notify();
    }

    /// Where the picture lies on the window, at its own shape in the middle of the space
    /// kept for it, and the size of the picture the crop's frame is in.
    fn framed(&self) -> Option<(Bounds<Pixels>, (u32, u32))> {
        let size = self.crop_size()?;
        Some((laid_out(self.space.get(), size), size))
    }

    /// What on the crop's frame is at this place on the window.
    fn crop_grip_at(&self, at: Point<Pixels>) -> Option<CropGrip> {
        let (shown, size) = self.framed()?;
        let scale = size.0 as f32 / f32::from(shown.size.width).max(1.);
        let x = f32::from(at.x - shown.origin.x) * scale;
        let y = f32::from(at.y - shown.origin.y) * scale;
        crop::grip_at(self.crop?, (x, y), CROP_REACH * scale)
    }

    /// Takes hold of the crop's frame where it is pressed, if it is.
    fn take_crop(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.still.is_none() {
            return;
        }
        if let (Some(grip), Some(crop)) = (self.crop_grip_at(event.position), self.crop) {
            self.crop_hold = Some((grip, crop, event.position));
            cx.notify();
        }
    }

    /// Moves what of the crop's frame the mouse has hold of to follow it.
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

    /// The cursor over the picture: what pressing there would take of the crop's frame.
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

    /// Zooms the picture a notch in, or out, about the middle of what shows. Not while
    /// the crop is open: its frame is drawn over the whole picture.
    fn zoom_by_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.cropping || self.video.is_none() {
            return;
        }
        // A notch at a time, whatever Windows says a notch scrolls.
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

    /// Takes hold of the zoomed picture where it is pressed, to drag it.
    fn take_picture(&mut self, event: &MouseDownEvent) {
        self.panned = false;
        if !self.cropping && !self.zoom.is_whole() {
            self.pan_hold = Some((self.zoom, event.position));
        }
    }

    /// Moves the zoomed picture with the mouse. Moved more than a little, the press is a
    /// drag and its click plays nothing.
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

    /// Opens the clip's menu, or closes it. ⚠️ It hangs over the picture, which is a
    /// window of its own over anything drawn here: while the menu is open the picture has
    /// a hole the menu's size cut in it (`menu_list`), and is made whole again here.
    fn show_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        self.menu = open;
        if open {
            self.sounds_list = false;
        } else if let Some(video) = &self.video {
            video.cut(None);
        }
        cx.notify();
    }

    /// Opens the list of the clip's sounds, or closes it: cut out of the picture the way
    /// the menu is (`show_menu`), and closing the menu, as the picture has one hole.
    fn show_sounds(&mut self, open: bool, cx: &mut Context<Self>) {
        self.sounds_list = open;
        if open {
            self.menu = false;
        } else if let Some(video) = &self.video {
            video.cut(None);
        }
        cx.notify();
    }

    /// Does what a line of the clip's menu asks.
    fn asked(&mut self, action: ClipAction, window: &mut Window, cx: &mut Context<Self>) {
        self.show_menu(false, cx);
        match action {
            // The window asks how, and does it.
            // Asked again of a clip that is being compressed, its box comes back.
            // Not while another clip is: they are done one at a time.
            ClipAction::Compress if self.compressing_elsewhere => {}
            ClipAction::Compress if !self.busy() || self.compressing => {
                // The box lies where the picture is, so the clip stands still under it.
                if let Some(video) = &self.video {
                    video.pause();
                }
                self.playing = false;
                // The box reads what the clip holds.
                self.stop_writing();
                cx.emit(Event::Compress(self.clip.clone(), self.muted()));
            }
            ClipAction::Compress => {}
            // Not while the clip is being written in its own place.
            ClipAction::SaveAudio | ClipAction::Delete | ClipAction::Restore
                if self.compressing || self.crop_saving.is_some() => {}
            ClipAction::Restore => self.restore(cx),
            ClipAction::SaveAudio => {
                // The box lies where the picture is, so the clip stands still under it.
                if let Some(video) = &self.video {
                    video.pause();
                }
                self.playing = false;
                // The box reads what the clip's tracks hold, and then the tracks.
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

    /// Opens Explorer on the clip's folder with the clip selected.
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

    /// Sends the clip to the Recycle Bin and goes back to the clips. If it cannot be
    /// sent, the clip is opened again and the reason shown.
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
                    // It stays `deleting`, so that leaving writes nothing into a file
                    // that is gone. Told after the change: leaving is the last thing the
                    // window hears from here.
                    Ok(()) => {
                        // The clip is gone either way.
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

    /// Has the window put the clip back as it was recorded, from the Recycle Bin, with its
    /// edit going there. It goes on with the player left.
    fn restore(&mut self, cx: &mut Context<Self>) {
        if self.busy() || !self.edited {
            return;
        }
        // Saving, so leaving writes nothing of what is muted here into either file.
        self.stand_still(true);
        cx.emit(Event::Restore(self.clip.path.clone()));
        cx.notify();
    }

    /// The restore this player asked for has ended: the clip as it was recorded plays from
    /// the start. It is opened again either way, and a failure says why.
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
                // It is muted as it was when it went to the bin.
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

    /// A save or a deletion is under way, and the clip is not to be touched meanwhile.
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

    /// Where on the bar a clip saved during this recording is marked, in seconds.
    fn marked(&self) -> Vec<f64> {
        marks(&self.bookmarks, self.length)
    }

    fn take_hold(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.length <= 0. || self.busy() {
            return;
        }
        // Moving play shows the picture moving: the crop's still would not.
        if self.cropping {
            self.close_crop(cx);
        }
        let track = self.track.get();
        let width = f32::from(track.size.width);
        let x = f32::from(event.position.x - track.origin.x);
        // Over the bar, among the times, a press only ever moves play: that is where the
        // tab on the line is taken hold of, handle under it or not.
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
            // Still while it is held, so the picture is the one under the mouse and no
            // sound comes between one place and the next.
            video.pause();
            self.playing = false;
            // Moving play does not stop it; taking hold of a handle does.
            self.plays_on = grip == Grip::Playhead;
        }
        self.holding = Some(grip);
        // A press between the handles moves play there at once; a press on a handle moves
        // nothing until it is dragged.
        if grip == Grip::Playhead {
            self.drag_to(event.position.x, cx);
        }
        cx.notify();
    }

    fn drag_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(grip) = self.holding else {
            return;
        };
        // Full screen, the trim bar is not drawn, and the line held is the bar's.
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

    /// Takes hold of the full screen bar's line: play moves there, and with the mouse as
    /// it is dragged, as the trim bar's line does. Never a handle, which this bar has not.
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

    /// The mouse moved over the player: whatever it has hold of follows it. Heard on the
    /// player and on the full screen bar, which keeps the mouse from what lies under it.
    fn mouse_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        // Windows sends a move with the mouse still when a window's shape changes under
        // it, as the bar's hole going does: only a move that went somewhere brings the
        // bar back.
        if self.full && self.moved.is_none_or(|(at, _)| at != event.position) {
            let hidden = !self.bar_up();
            self.moved = Some((event.position, Instant::now()));
            if hidden {
                cx.notify();
            }
        }
        let pressed = event.pressed_button == Some(MouseButton::Left);
        // Each not pressed is let go somewhere the window did not see.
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

    /// The left button let go over the player or the full screen bar: whatever it had
    /// hold of is let go.
    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        self.stop_sliding(cx);
        self.let_go(cx);
        if self.crop_hold.take().is_some() | self.pan_hold.take().is_some() {
            cx.notify();
        }
    }

    /// Whether the full screen bar shows: while the clip stands still or something of it
    /// is held, the mouse is over it, there is a problem to read, or for a while after
    /// the mouse last moved.
    fn bar_up(&self) -> bool {
        bar_shows(
            self.playing,
            self.holding.is_some() || self.plays_on || self.over_bar || self.problem.is_some(),
            self.moved.map(|(_, at)| at.elapsed()),
        )
    }

    /// The window full screen with only the clip in it, or back.
    fn toggle_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_fullscreen() {
            // The bar takes the picture's one hole, and the crop's still would stand in
            // for the clip.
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

    /// Lets go of whatever on the bar the mouse had hold of. A clip that was playing when
    /// its line was taken plays on from where the line was left.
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

    /// Has the window write the part between the handles, cropped if a crop was asked for:
    /// over the clip itself, or as a new clip. It goes on with the player left.
    fn save(&mut self, over: bool, cx: &mut Context<Self>) {
        // Not until handles that are to go back where they were have: the clip would be
        // saved whole.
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
            // The cut is muted as the clip is here.
            muted: self.muted(),
            over,
        };
        self.stand_still(over);
        cx.emit(Event::Save(self.clip.clone(), asked));
        cx.notify();
    }

    /// The cut this player asked for has ended: what was written plays from here on.
    /// `asked` is what was asked of it.
    pub fn save_ended(
        &mut self,
        asked: trim::Asked,
        written: Result<PathBuf, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.saved(asked.over, asked.muted, written, window, cx);
    }

    /// Has the window write the clip cropped, and cut down to the part between the handles
    /// if they were moved: the picture is encoded again (`crop::save`), which takes a
    /// while, so how far along it is shows beside the controls, with a button that stops
    /// it. It goes on with the player left.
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
        // The saved clip is muted as the clip is here.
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

    /// How far along the crop this player asked for is, from 0 to 1.
    pub fn crop_progress(&mut self, share: f32, cx: &mut Context<Self>) {
        if let Some((done, _)) = &mut self.crop_saving {
            *done = share;
            cx.notify();
        }
    }

    /// The crop this player asked for has ended: what was written plays from here on, as
    /// after any save. `asked` is what was asked of it.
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

    /// Stops a crop being saved. The clip is as it was.
    fn stop_saving_crop(&mut self) {
        if let Some((_, stop)) = &self.crop_saving {
            stop.stop();
        }
    }

    /// The window is to compress the clip. Nothing here touches the clip until that has
    /// ended (`compressing_ended`). It is told once when Compress is pressed, with
    /// `let_go` false, and again as the work begins on a clip that is to be replaced:
    /// the clip is then let go of as for a Save, since it cannot be replaced while it is
    /// held open to play or pictures are being made of it.
    pub fn compressing_began(&mut self, let_go: bool, cx: &mut Context<Self>) {
        self.stand_still(let_go);
        self.compressing = true;
        cx.notify();
    }

    /// Says whether the window is compressing another clip than this one, which is then
    /// not offered it.
    pub fn compressing_elsewhere(&mut self, is: bool, cx: &mut Context<Self>) {
        if self.compressing_elsewhere != is {
            self.compressing_elsewhere = is;
            cx.notify();
        }
    }

    /// Compressing has ended. `written` is the compressed clip, which plays from here on
    /// as a cut does after a save: the clip under its own name, or the new clip in place
    /// of the one it was made of. With none written the clip is as it was, and the window
    /// has said why. `let_go` is whether the clip was let go of for it.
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

    /// A save has ended. The cut is what plays from here on: the clip cut down under its
    /// own name, or the copy in place of the clip it was made of. `muted` is what the cut
    /// was written with.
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
                // The clip a copy was made of is let go of as it is when the player is
                // left: what was muted in it here is written into its file.
                if !over && let Some((clip, muted)) = self.leave() {
                    cx.emit(Event::Left(clip, muted));
                }
                // The cut's file says what the cut was given.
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
                // The clip was let go of to be written over, and a copy's is still open.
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
            // ⚠️ The button's label, the game and the file's name are one size of text, so
            // that all three sit on one line of writing: text of two sizes, each in the
            // middle of the bar, does not.
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(SharedString::from(self.clip.game.clone())),
            )
            // The name takes the room left over, which puts the menu's button at the
            // header's right end.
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

    /// How far in the picture is zoomed, after a magnifying glass, always there so the
    /// zoom is seen to be: `1x` muted, brighter once zoomed in, and dimmed while the crop
    /// is open, which shows the whole picture.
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
            // Drawn high beside the letters, as the font's icons are, so moved down.
            .child(icon(ZOOM).text_size(px(13.)).relative().top(px(ZOOM_DROP)))
            .child(format::zoom_level(self.zoom.scale()))
    }

    /// Left of the zoom level while the picture is zoomed in: Reset zoom, which shows
    /// all of it again. Not while the crop is open, which shows all of it anyway.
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

    /// The button that opens the crop and closes it again: filled while it is open, and
    /// its icon blue while a crop is asked for and the crop is closed.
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

    /// Beside the crop's button while a crop is asked for or the crop is open: the size
    /// the picture will be, and while it is open, Reset, which gives back the whole
    /// picture.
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

    /// The button that opens the clip's menu: the one a card has.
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

    /// The clip's menu, hung from its button's right end.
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
                    // A box the menu's own size, with nothing round it to measure past.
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
                                    // A press on the button closes the menu itself.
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

    /// The button that drops up the list of the clip's sounds.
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

    /// The clip's sounds, `sounds` of `tracks`, each ticked while it is heard, hung
    /// upwards from their button's left end. A click ticks or unticks one and leaves the
    /// list open. When a clip has All audio, Game only sits right below it above a thin
    /// divider — linked when the clip holds a game-only track, or grayed out when it does
    /// not.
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
                                        // A press on the button closes the list itself.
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

    /// One of the clip's sounds in its list: a box ticked while it is heard, its icon and
    /// its name. When not `available`, it is shown grayed out and takes no click.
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
        div()
            .id("picture")
            .flex_1()
            .min_h_0()
            // Full screen, it is the whole screen.
            .when(!self.full, |space| space.mx_4().rounded_md())
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black())
            .text_sm()
            .text_color(theme::muted())
            // With the crop open a press moves its frame, and plays nothing; nor does a
            // press that dragged the zoomed picture.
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
            // Until the engine's own picture is on the window, the card's, where that
            // one will be and as big.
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
            .children(self.crop_frame())
            .when(self.saving && self.video.is_none(), |space| {
                space.child("Saving\u{2026}")
            })
            .when(self.deleting, |space| space.child("Deleting\u{2026}"))
            // The picture itself is a window of the engine's, laid over this space and
            // sized to the picture's own shape. This only says where.
            .child(
                canvas(
                    move |bounds, window, _| {
                        if let Some(video) = &video
                            && let Some(size) = video.size()
                        {
                            let (left, top, width, height) =
                                fitted(bounds, size, window.scale_factor());
                            video.place(left, top, width, height);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }

    /// The crop's frame over the still of the picture, while the crop is open and the
    /// still has come: the picture outside the frame dimmed, a line round the frame and
    /// two each way across it, marking it in thirds, and marks on its corners and the
    /// middles of its edges, which are what it is taken by. While it is dragged, the size
    /// it leaves in its middle.
    fn crop_frame(&self) -> Option<impl IntoElement + use<>> {
        let still = self.still.clone().filter(|_| self.cropping)?;
        let crop = self.crop?;
        let (shown, size) = self.framed()?;
        let space = self.space.get();
        let (wide, high) = (size.0 as f32, size.1 as f32);
        let left = relative(crop.left as f32 / wide);
        let top = relative(crop.top as f32 / high);
        let right = relative((crop.left + crop.width) as f32 / wide);
        let bottom = relative((crop.top + crop.height) as f32 / high);
        let across = relative(crop.width as f32 / wide);
        let down = relative(crop.height as f32 / high);
        let line = gpui::white().opacity(0.9);
        let thirds = gpui::white().opacity(0.35);
        let dimmed = || div().absolute().bg(gpui::black().opacity(CROP_DIM));
        let (arm, thick) = CROP_CORNER;
        // Each mark lies over the frame's line, reaching a little outside it.
        let out = px(-(thick - 1.));
        let mark = || div().absolute().rounded_full().bg(gpui::white());
        let corner = |vertical: bool| {
            if vertical {
                mark().w(px(thick)).h(px(arm))
            } else {
                mark().w(px(arm)).h(px(thick))
            }
        };
        let frame = div()
            .absolute()
            .left(left)
            .top(top)
            .w(across)
            .h(down)
            .border_1()
            .border_color(line)
            // Thirds, each way.
            .children([1. / 3., 2. / 3.].map(|at| {
                div()
                    .absolute()
                    .left(relative(at))
                    .top_0()
                    .w(px(1.))
                    .h_full()
                    .bg(thirds)
            }))
            .children([1. / 3., 2. / 3.].map(|at| {
                div()
                    .absolute()
                    .top(relative(at))
                    .left_0()
                    .h(px(1.))
                    .w_full()
                    .bg(thirds)
            }))
            // The corners: two arms each.
            .child(corner(false).top(out).left(out))
            .child(corner(true).top(out).left(out))
            .child(corner(false).top(out).right(out))
            .child(corner(true).top(out).right(out))
            .child(corner(false).bottom(out).left(out))
            .child(corner(true).bottom(out).left(out))
            .child(corner(false).bottom(out).right(out))
            .child(corner(true).bottom(out).right(out))
            // The edges' middles.
            .child(
                mark()
                    .top(out)
                    .left(relative(0.5))
                    .ml(px(-CROP_EDGE / 2.))
                    .w(px(CROP_EDGE))
                    .h(px(thick)),
            )
            .child(
                mark()
                    .bottom(out)
                    .left(relative(0.5))
                    .ml(px(-CROP_EDGE / 2.))
                    .w(px(CROP_EDGE))
                    .h(px(thick)),
            )
            .child(
                mark()
                    .left(out)
                    .top(relative(0.5))
                    .mt(px(-CROP_EDGE / 2.))
                    .h(px(CROP_EDGE))
                    .w(px(thick)),
            )
            .child(
                mark()
                    .right(out)
                    .top(relative(0.5))
                    .mt(px(-CROP_EDGE / 2.))
                    .h(px(CROP_EDGE))
                    .w(px(thick)),
            )
            .when(self.crop_hold.is_some(), |frame| {
                frame.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .bg(theme::badge())
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(format::picture_size(crop.width, crop.height)),
                        ),
                )
            });
        Some(
            div()
                .absolute()
                .left(shown.origin.x - space.origin.x)
                .top(shown.origin.y - space.origin.y)
                .w(shown.size.width)
                .h(shown.size.height)
                .child(
                    img(still)
                        .absolute()
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                )
                // What is cut off: above the frame, below it, and either side of it.
                .child(dimmed().left_0().top_0().w_full().h(top))
                .child(dimmed().left_0().top(bottom).w_full().bottom_0())
                .child(dimmed().left_0().top(top).w(left).h(down))
                .child(dimmed().left(right).top(top).right_0().h(down))
                .child(frame),
        )
    }

    /// The volume: an icon that mutes, and beside it, while the mouse is over either or
    /// has hold of it, a slider. One box holds both with nothing between them, so the
    /// mouse stays over it on the way from the icon to the slider.
    fn volume_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let along = self.volume.along();
        let place = self.slider.clone();
        div()
            .id("volume")
            .h(px(30.))
            .flex()
            .flex_none()
            .items_center()
            // ⚠️ Hover is heard here and not on the icon: a box with a click of its own
            // counts as not hovered while it is pressed.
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
            // Last on the left, so that the slider coming and going moves nothing but the
            // room left over.
            .child(self.volume_control(cx))
            .child(div().flex_1())
            // A crop being saved: how far along, and a button that stops it.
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
            // On the right, a line between it and the saves.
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

    /// Full screen, over the foot of the picture: play, the time, a line to move play
    /// along, and the way back to the window. The picture is a window of its own, so the
    /// bar is cut out of it (`Video::cut`) and covers what it lies over.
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
            // ⚠️ The bar keeps the mouse from the picture under it, so a click on it plays
            // nothing twice, and from the player round both: it hears the moves and the
            // let go the player would.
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
                    // A knob where play is, while the line can be taken.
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
            // A problem has nowhere else to show: anything drawn outside the bar is under
            // the picture. A click on it puts it away.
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

    /// The pictures of the clip that lie along the trim bar, side by side at the clip's
    /// own shape, each showing where in the clip its place starts.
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

    /// The times along the top of the trim bar, and under them the bar: pictures of the
    /// clip along it, the part kept framed between its two handles, the rest dimmed, and
    /// over both a line with a tab on top where play is.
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
                                // What is cut off at either end.
                                .child(dimmed().left_0().w(from))
                                .child(dimmed().left(to).right_0())
                                // Where a clip was saved while this was recorded: a line
                                // down the bar with a dot on its top edge. Over the
                                // dimming, so one outside the part kept is still seen.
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
                                // The part kept.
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
                                // Its two handles, outside it at either end.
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
                // Where play is: a line down through the times and the bar, as wide a
                // run as the bar's track, with a tab on top to take hold of.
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

/// Writes into a clip's file which of its sounds are muted, once nothing holds the clip
/// open: it is tried again for half a second while something does. Where the clip has a
/// track of just the sounds left, other players play that one from here on; a clip that
/// has to be given one is left to the gallery (`mutes::settle`), as that takes longer.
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

/// Sends a clip that was open in the player to the Recycle Bin, once whatever was
/// reading it has let go, which is waited for up to a second. ⚠️ Windows is asked once
/// only: where it asks the user itself before deleting (a clip too big for the bin), a
/// "no" is an error like any other, and trying again would put the question again.
fn recycle(clip: &Path) -> std::io::Result<()> {
    free(clip, FREE_TRIES, FREE_WAIT);
    files::recycle(clip)
}

/// Waits until nothing holds `file` open, looking `tries` times, `wait` apart. Whether
/// it came free: not if it is still held at the last look, or cannot be opened at all.
fn free(file: &Path, tries: u32, wait: Duration) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    for attempt in 1..=tries {
        // Opened sharing nothing, which Windows refuses while any other has it open.
        match std::fs::File::options().read(true).share_mode(0).open(file) {
            Ok(_) => return true,
            Err(e) if e.raw_os_error() != Some(SHARING_VIOLATION) => return false,
            Err(_) if attempt < tries => std::thread::sleep(wait),
            Err(_) => {}
        }
    }
    false
}

/// Whether the window was opened to be looked at (`ECHO_SHOW`), not to be used.
fn looked_at() -> bool {
    std::env::var_os("ECHO_SHOW").is_some()
}

/// The viewer's own window, as Windows knows it.
pub fn own_window(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// How round a list box's corners are (`rounded_md`), and a box's (`rounded_lg`): a hole
/// cut for one is as round, so the clip shows round its corners.
const LIST_CORNER: f32 = 6.;
const BOX_CORNER: f32 = 8.;

/// Laid over a list that hangs over the picture, the size of the list. The picture is a
/// window over this one, so the list shows only through a hole cut in it: where the list
/// has come to lie.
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

/// Laid over a box that stands over the player (Compress, Save audio), the box's size
/// with its border: the picture has a hole cut where the box lies, so the clip still
/// shows around it. A child laid out on its own goes inside its parent's border, so this
/// reaches out over the box's (`border_1`). The picture is looked up as the box is drawn,
/// as the clip is opened again under the box once a compressed one replaces it. `None`
/// over the gallery or the settings.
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

/// A box drawn in the window with corners `corner` round as left, top, right and bottom
/// in the screen's own pixels, taking in every pixel the box touches, and its corners in
/// them.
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

/// The length the time reads, in seconds: the engine's once it has read the clip
/// (`length`), and until then what the clip's file says (`said`), so that a clip just
/// opened does not read as no time long.
fn shown_length(length: f64, said: f64) -> f64 {
    if length > 0. { length } else { said }
}

/// The largest box of the picture's shape inside `space`, in the middle of it, as left,
/// top, width and height in the screen's own pixels.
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

/// The largest box of the picture's shape inside `space`, in the middle of it, in the
/// window's own pixels: where the picture shows, and the crop's frame is drawn over it.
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

/// What a press at `x` along the track takes hold of, with the handles' inner edges at
/// `start` and `end`. Each handle lies outside the part kept; a press anywhere else moves
/// play.
fn grip_at(x: f32, start: f32, end: f32) -> Grip {
    let on_start = x >= start - GRIP - REACH && x <= start + REACH;
    let on_end = x >= end - REACH && x <= end + GRIP + REACH;
    match (on_start, on_end) {
        // With the handles together, the nearer one.
        (true, true) if (x - start).abs() <= (x - end).abs() => Grip::Start,
        (true, true) | (false, true) => Grip::End,
        (true, false) => Grip::Start,
        (false, false) => Grip::Playhead,
    }
}

/// Where play goes back to before it starts, with the line at `at`: the start handle,
/// when the line rests on the end handle (where play stopped, so the part kept plays
/// again) or at the clip's end. From anywhere else, on the part kept or not, play starts
/// where the line is.
fn starts_again_at(at: f64, start: f64, end: f64, length: f64) -> Option<f64> {
    ((at - end).abs() < UNMOVED || at >= length - UNMOVED).then_some(start)
}

/// Whether play has run into the end handle since it was last looked at: it was before
/// the handle and is now on or past it. Play that was past it already goes on.
fn runs_into(before: f64, now: f64, end: f64) -> bool {
    before < end && now >= end
}

/// Where along the bar the part kept starts and ends, each from 0 to 1. A clip whose
/// length is not known yet is shown whole: its pictures come before the engine has
/// loaded it, and must not come in dimmed.
fn kept(start: f64, end: f64, length: f64) -> (f32, f32) {
    if length <= 0. {
        return (0., 1.);
    }
    let along = |seconds: f64| (seconds / length).clamp(0., 1.) as f32;
    (along(start), along(end))
}

/// The bookmarks to draw on a bar for a recording of `length` seconds. None until the
/// length is known, when there is nowhere to put them, and none past its end.
fn marks(bookmarks: &[f64], length: f64) -> Vec<f64> {
    bookmarks
        .iter()
        .copied()
        .filter(|seconds| length > 0. && *seconds <= length)
        .collect()
}

/// The times marked along a bar for a clip of `length` seconds: at most ten or so, at a
/// round number of seconds apart, none so near the end that its label would run off.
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

/// Whether the full screen bar shows: always while the clip stands still or `kept` up
/// (something of it held, the mouse over it, a problem on it), and while it plays for
/// `BAR_STAYS` after the mouse last moved.
fn bar_shows(playing: bool, kept: bool, since_moved: Option<Duration>) -> bool {
    !playing || kept || since_moved.is_some_and(|since| since < BAR_STAYS)
}

/// How far along `line` the mouse at `x` is, from 0 at its left end to 1 at its right,
/// and no further either way.
fn along_line(x: Pixels, line: Bounds<Pixels>) -> f32 {
    (f32::from(x - line.origin.x) / f32::from(line.size.width).max(1.)).clamp(0., 1.)
}

/// Left of the menu's button, and at the right end of the full screen bar: the window full
/// screen with only the clip in it, and back. Leaving the clip leaves it (`Viewer::show`).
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

/// Windows' crop icon drawn in the full screen button's lines, which sits beside it: the
/// font's, made big enough to match, has thicker lines than the icons round it. Two
/// angles, each running on past the square they make, in `colour`.
///
/// ⚠️ Each angle is one box with two of its borders drawn, as the corners are. Two boxes
/// would each be put on whole pixels apart from the other, and at 1.5 px one can run a
/// pixel past the corner they meet at.
fn crop_icon(colour: gpui::Rgba) -> impl IntoElement {
    let (side, arm, thick) = CROP_ICON;
    crop_icon_sized(side, arm, thick, colour)
}

/// Crop icon drawn as two angled borders of equal thickness, `side` square, with each line
/// running `arm` past the square in `colour`.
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
        // Down the left from above the square, then along its foot and on past it.
        .child(angle(arm, 0.).border_l(px(thick)).border_b(px(thick)))
        // Along the top from left of the square, then down its right and on below it.
        .child(angle(0., arm).border_t(px(thick)).border_r(px(thick)))
}

/// Four corners of a square, drawn: Windows' icon font has none without a box round them.
/// Turned in, for full screen, they are the way back to a window.
fn corners(turned_in: bool) -> impl IntoElement {
    let (side, arm, thick) = CORNERS;
    let corner = |top: bool, left: bool| {
        // Turned in, each corner's arms run along the far sides of its own little square.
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
            // Drawn again every frame while it plays, so the line moves with it, and the
            // full screen bar goes once the mouse has been still long enough.
            window.request_animation_frame();
        }
        // GPUI goes full screen and back on a task of its own, and three things ask it
        // to: the change is seen here.
        let full = window.is_fullscreen();
        if full != self.full {
            self.full = full;
            self.over_bar = false;
            // Going full screen shows the bar a while, as a move of the mouse does.
            self.moved = full.then(|| (window.mouse_position(), Instant::now()));
            if let Some(video) = self.video.as_ref().filter(|_| !self.under_box) {
                video.cut(None);
            }
        }
        // The bar takes the picture's one hole only while no box has it.
        let bar = full && !self.under_box && self.bar_up();
        // A bar taken away under the mouse never hears it leave.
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
                    // Escape closes a list that is open, and leaves the clip if none is.
                    "escape" if this.menu => this.show_menu(false, cx),
                    "escape" if this.sounds_list => this.show_sounds(false, cx),
                    // Then the crop, keeping what was asked for.
                    "escape" if this.cropping => this.close_crop(cx),
                    // Then full screen.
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
            // Full screen, only the picture, and the bar over its foot.
            .when(!full, |player| player.child(self.header(cx)))
            .child(self.picture(cx))
            .when(!full, |player| {
                player.child(self.controls(cx)).child(self.trim_bar(cx))
            })
            .when(bar, |player| player.child(self.full_screen_bar(cx)))
            // Over the trim bar, clear of the picture, which is a window over this one.
            // Full screen, the bar says it.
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
        // The engine's length may fall a little short of where the last one was.
        assert_eq!(handles_in(Some((2., 10.01)), 10.), (2., 10.));
        assert_eq!(handles_in(None, 10.), (0., 10.));
        // Not in a clip they do not fit.
        assert_eq!(handles_in(Some((2., 8.)), 5.), (0., 5.));
    }

    #[test]
    fn the_picture_fits_inside_its_space_and_keeps_its_shape() {
        let space = Bounds::new(point(px(10.), px(20.)), size(px(800.), px(600.)));
        // Wider than the space: full width, bars above and below.
        assert_eq!(fitted(space, (1600, 900), 1.), (10, 95, 800, 450));
        // Taller than the space: full height, bars at the sides.
        assert_eq!(fitted(space, (600, 900), 1.), (210, 20, 400, 600));
        // On a display scaled to 150% every number is in its pixels.
        assert_eq!(fitted(space, (1600, 900), 1.5), (15, 143, 1200, 675));
    }

    #[test]
    fn the_full_screen_bar_goes_only_while_the_clip_plays_and_the_mouse_is_still() {
        let moved = |ms| Some(Duration::from_millis(ms));
        // Standing still, it always shows.
        assert!(bar_shows(false, false, None));
        assert!(bar_shows(false, false, moved(60_000)));
        // Playing, for a while after the mouse moved.
        assert!(bar_shows(true, false, moved(100)));
        assert!(!bar_shows(true, false, moved(2_500)));
        assert!(!bar_shows(true, false, None));
        // Held, hovered or saying a problem, it stays.
        assert!(bar_shows(true, true, moved(60_000)));
    }

    #[test]
    fn a_press_on_the_seek_line_is_how_far_along_it_it_lies() {
        let line = Bounds::new(point(px(100.), px(0.)), size(px(400.), px(48.)));
        assert_eq!(along_line(px(100.), line), 0.);
        assert_eq!(along_line(px(300.), line), 0.5);
        assert_eq!(along_line(px(500.), line), 1.);
        // Dragged past either end, no further.
        assert_eq!(along_line(px(40.), line), 0.);
        assert_eq!(along_line(px(900.), line), 1.);
    }

    #[test]
    fn a_box_in_the_screens_pixels_takes_in_every_pixel_it_touches() {
        let space = Bounds::new(point(px(10.), px(20.)), size(px(210.), px(106.)));
        assert_eq!(in_pixels(space, 8., 1.), ((10, 20, 220, 126), 8));
        // At 125% its edges fall inside pixels: 12.5 to 275, 25 to 157.5. Its corners
        // are rounded to whole ones.
        assert_eq!(in_pixels(space, 6., 1.25), ((12, 25, 275, 158), 8));
    }

    #[test]
    fn a_press_takes_the_handle_it_is_on_or_moves_play() {
        // Handles' inner edges at 100 and 300: the start handle lies left of 100, the end
        // handle right of 300.
        assert_eq!(grip_at(95., 100., 300.), Grip::Start);
        assert_eq!(grip_at(87., 100., 300.), Grip::Start);
        assert_eq!(grip_at(305., 100., 300.), Grip::End);
        assert_eq!(grip_at(200., 100., 300.), Grip::Playhead);
        assert_eq!(grip_at(40., 100., 300.), Grip::Playhead);
        assert_eq!(grip_at(360., 100., 300.), Grip::Playhead);
        // Close together, the nearer handle is the one taken.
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
        // Just opened: the engine has read nothing, and the file says thirty seconds.
        assert_eq!(shown_length(0., 30.), 30.);
        // The engine's, once it has read the clip, whatever the file said.
        assert_eq!(shown_length(29.97, 30.), 29.97);
        // A file that does not say reads as nothing until then.
        assert_eq!(shown_length(0., 0.), 0.);
    }

    #[test]
    fn muting_picks_the_track_that_holds_what_is_left() {
        use tracks::{DISCORD, GAME, MIC, PC};
        // A clip of PC sound and the microphone, as clips were before Discord.
        let three = tracks::layout(PC | MIC);
        assert_eq!(heard(&three, 0), Heard::Tracks(vec![0]));
        assert_eq!(heard(&three, MIC), Heard::Tracks(vec![1]));
        assert_eq!(heard(&three, PC), Heard::Tracks(vec![2]));
        assert_eq!(heard(&three, PC | MIC), Heard::Nothing);
        // With Discord: muting it plays PC sound and the microphone together, each its
        // own track.
        let four = tracks::layout(PC | MIC | DISCORD);
        assert_eq!(heard(&four, 0), Heard::Tracks(vec![0]));
        assert_eq!(heard(&four, DISCORD), Heard::Tracks(vec![1, 2]));
        assert_eq!(heard(&four, PC | MIC | DISCORD), Heard::Nothing);
        // With both all audio and game only: switching to game only plays the isolated
        // game track alongside mic and Discord.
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
        // Clicking Game only switches from All audio to Game only without muting desktop.
        let game_only = switched(default, both, Source::Game);
        assert_eq!((game_only.game, game_only.game_only), (false, true));
        assert_eq!(tracks::wanted(both, game_only.byte()), GAME | MIC | DISCORD);
        // Clicking Game only again unticks both.
        let neither = switched(game_only, both, Source::Game);
        assert_eq!((neither.game, neither.game_only), (true, false));
        assert_eq!(tracks::wanted(both, neither.byte()), MIC | DISCORD);
        // Clicking All audio from either Game only or muted brings All audio back.
        let back = switched(game_only, both, Source::All);
        assert_eq!(back, default);
        assert_eq!(switched(neither, both, Source::All), default);
        // Clicking All audio while it is on mutes desktop.
        assert_eq!(switched(default, both, Source::All), neither);
        // Clicking Game only while muted enables Game only.
        assert_eq!(switched(neither, both, Source::Game), game_only);
        // On a clip with only Game only (recorded in Game Only mode), clicking toggles mute.
        let only_game = GAME | MIC;
        let muted = switched(default, only_game, Source::Game);
        assert_eq!((muted.game, muted.game_only), (true, false));
        assert_eq!(switched(muted, only_game, Source::Game), default);
    }

    #[test]
    fn a_file_is_free_once_nothing_holds_it_open() {
        // Named for this run: two runs at once would hold each other's file.
        let file = std::env::temp_dir().join(format!("echo-free-test-{}.txt", std::process::id()));
        std::fs::write(&file, "a test file from Echo, safe to delete").unwrap();
        let wait = Duration::from_millis(5);
        let held = std::fs::File::open(&file).unwrap();
        assert!(!free(&file, 3, wait));
        drop(held);
        // Given a second: a virus scanner may be reading a file this new.
        assert!(free(&file, 200, wait));
        std::fs::remove_file(&file).unwrap();
        // One that is not there is not waited for.
        assert!(!free(&file, 1000, Duration::from_secs(1)));
    }

    #[test]
    fn a_clip_holds_its_sounds_apart_with_more_than_one_track() {
        use tracks::{DISCORD, GAME, MIC, PC};
        let (picture, sound) = ((false, true), (true, false));
        // From before files said what their tracks hold: three are PC and the microphone.
        assert_eq!(
            held_apart(&[picture, sound, sound, sound], None),
            Some(tracks::layout(PC | MIC))
        );
        // As the file says.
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
        // Two tracks when only all audio and game only were recorded.
        let two = tracks::layout(PC | GAME);
        assert_eq!(
            held_apart(&[picture, sound, sound], Some(two.clone())),
            Some(two)
        );
        // One sound alone, none, or a mark that does not fit the file.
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
        // Handles at 5 s and 20 s of a 30 s clip. Play starts where the line is: on the
        // part kept, before it, past it.
        assert_eq!(starts_again_at(12., 5., 20., 30.), None);
        assert_eq!(starts_again_at(2., 5., 20., 30.), None);
        assert_eq!(starts_again_at(26., 5., 20., 30.), None);
        // On the end handle, where play stopped, the part kept plays again; so it does
        // from the clip's end, where there is nothing left to play.
        assert_eq!(starts_again_at(20., 5., 20., 30.), Some(5.));
        assert_eq!(starts_again_at(30., 5., 20., 30.), Some(5.));
        assert_eq!(starts_again_at(30., 0., 30., 30.), Some(0.));

        // Play stops at the end handle when it comes to it, from before the start
        // handle too, and not when it was past it already.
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
