//! The clip gallery: every clip in the library as a card, newest first, under a heading
//! for each day, below a toolbar that narrows them to one game, orders them, and acts on
//! the ones selected. Only the rows on screen are built, and only their pictures are loaded.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::{Range, RangeInclusive};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use echo_core::config::Hotkeys;
use echo_core::games::SteamGames;
use echo_core::hotkey::Hotkey;
use echo_core::library::{ClipFile, Library, folder_name};
use echo_core::mp4::About;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, ElementId, EmptyView, Entity, EventEmitter,
    ImageCache, ImageCacheError, ImageCacheItem, ImageSource, ListAlignment, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, RenderImage, Resource,
    Rgba, SharedString, Stateful, Task, Window, anchored, canvas, deferred, div, hash, img,
    linear_color_stop, linear_gradient, list, point, prelude::*, px,
};
use jiff::civil::Date;

use crate::mutes::{self, Settled};
use crate::player::{MICROPHONE_OFF, SPEAKER_OFF, crop_icon_sized, discord_off};
use crate::thumbnails::{Done, Job, Thumbnails};
use crate::widgets::{
    Autoscroll, ClipAction, Compression, STAR, STAR_FILLED, ScrollDrag, Scrollbar, TICK,
    autoscroll_ending, button, clip_menu, danger_button, dots, icon, icon_by_words, list_box,
    list_line, toast,
};
use crate::{favourites, files, folders, format, logo, theme};

/// Space around the grid and between cards.
const EDGE: f32 = 24.;
const GAP: f32 = 16.;
/// Height of the toolbar over the clips.
const TOOLBAR: f32 = 46.;
/// A card is never narrower than this; the window's width decides how many fit in a row.
const NARROWEST_CARD: f32 = 280.;
/// Height of a card below its picture.
const CAPTION: f32 = 62.;
/// How round the top of a card's picture is: the card's own corner (`rounded_lg`, 8) less
/// its border, since the card's rounding does not clip what is inside it.
const PICTURE_CORNER: f32 = 7.;
const HEADING: f32 = 44.;
/// Decoded pictures kept ready. Each is about half a megabyte.
const PICTURES_KEPT: usize = 96;
/// Rows built beyond the edges of the window, so scrolling does not show them appearing.
const OVERDRAW: f32 = 400.;
/// Clip lengths are read this many files at a time, so the first show up at once.
const LENGTHS_AT_A_TIME: usize = 48;

pub struct Gallery {
    library: Library,
    /// Every clip in the library, newest first, as last read.
    all: Vec<ClipFile>,
    /// The clips shown: `all` narrowed to one game if asked, in the order asked for.
    clips: Vec<ClipFile>,
    /// The one game whose clips are shown, or every game's.
    game: Option<String>,
    sort: Sort,
    selected: HashSet<PathBuf>,
    /// The clip a click last selected, where a Shift click's run of clips starts. Only
    /// good while it is still selected and shown, which is checked when it is used.
    anchor: Option<PathBuf>,
    /// The toolbar list that is dropped down.
    choosing: Option<Choosing>,
    /// Where the toolbar's two list buttons are, so a press on one is not taken for a
    /// press outside its list.
    choosers: [Rc<Cell<Bounds<Pixels>>>; 2],
    days: Vec<Day>,
    today: Date,
    rows: Vec<Row>,
    columns: usize,
    row_height: Pixels,
    list: ListState,
    /// False until the library has been read once.
    listed: bool,
    pictures: HashMap<PathBuf, Picture>,
    /// What each clip's file says about it: how long it runs and whether it was trimmed.
    about: HashMap<PathBuf, About>,
    /// A clip is being made to play elsewhere as it plays here (`settle_sounds`).
    settling: bool,
    /// The clips this was tried on, by what was muted in them then: not tried again until
    /// that changes.
    tried: HashMap<PathBuf, u8>,
    /// Those that were open when it was, tried again at the window's next look.
    open: HashSet<PathBuf>,
    /// Each game's logo, keyed by its clip folder name; `None` once looked for and not found.
    logos: HashMap<String, Option<Arc<RenderImage>>>,
    /// Games whose logos are being read off the window's thread right now.
    loading_logos: HashSet<String>,
    thumbnails: Thumbnails,
    cache: Entity<PictureCache>,
    drag: Option<ScrollDrag>,
    /// The middle button held over the clips, moving them.
    autoscroll: Option<Autoscroll>,
    /// The clip whose menu is open, and where on the window the menu's corner is.
    menu: Option<(PathBuf, Point<Pixels>)>,
    /// The clip being compressed, or waiting to be: its card says so where its size is,
    /// and it is neither played nor deleted meanwhile.
    compressing: Option<PathBuf>,
    /// The clips the window is doing something else to, which are held as one being
    /// compressed is.
    busy: Vec<(PathBuf, Doing)>,
    /// Why the last thing asked of a clip's menu did not happen.
    problem: Option<SharedString>,
    /// The session being recorded whole, which has a card until its file is a clip.
    recording: Option<Recording>,
    /// The clips the recorder is saving, newest first, which have cards until their files
    /// are listed.
    saving: Vec<SavingClip>,
    /// Those the recorder no longer lists, kept until the folders have been read since,
    /// with the number of that reading: the card goes as the clip comes, never before.
    leaving: Vec<(SavingClip, u64)>,
    /// How many times the folders have been asked to be read, and the newest reading
    /// shown: one that comes back after a newer one is dropped.
    readings: u64,
    shown_reading: u64,
    /// The cards that are not clips, in the order shown: the recording's and the clips
    /// being saved, those of the game narrowed to alone.
    live_cards: Vec<LiveCard>,
    /// Where those cards go among the clips shown, when there are any.
    live: Option<Live>,
    /// Hears the clip folders change. `None` while they cannot be heard, when they are
    /// read at each of the window's looks instead.
    watch: Option<folders::Watch>,
    /// What each watch tells of a change, heard by `_hearing`.
    changed: mpsc::UnboundedSender<()>,
    _hearing: Task<()>,
    reading_lengths: Option<Task<()>>,
    _pictures_made: Task<()>,
}

/// A session being recorded whole, as its card says it.
#[derive(Clone)]
pub struct Recording {
    /// What its file is filed under: the game's title, or "Desktop".
    pub game: String,
    /// The game's logo, when there is a game and it has given one.
    pub logo: Option<Arc<RenderImage>>,
    /// The key that ends the recording, if one does.
    pub stop: Option<Hotkey>,
}

/// A clip the recorder is saving, as its card says it.
#[derive(Clone)]
pub struct SavingClip {
    /// What the recorder knows it by.
    pub id: u64,
    /// What it is filed under: the game's title, or "Desktop".
    pub game: String,
    pub length: Duration,
    /// The file it will be, once its save has started.
    pub file: Option<PathBuf>,
    /// The game's logo, while it is the game being played and has given one.
    pub logo: Option<Arc<RenderImage>>,
}

/// A card that is not a clip.
#[derive(Clone)]
enum LiveCard {
    Recording(Recording),
    Saving(SavingClip),
}

impl LiveCard {
    fn game(&self) -> &str {
        match self {
            Self::Recording(recording) => &recording.game,
            Self::Saving(clip) => &clip.game,
        }
    }
}

/// Where the card of the session being recorded goes: it is the newest thing there is, so
/// before the clips, or after them when the oldest come first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Live {
    First,
    Last,
}

/// A run of the clips shown that share a heading: a day's, or all of them when they are
/// not in order of time.
struct Day {
    label: SharedString,
    /// Where its clips start among those shown.
    first: usize,
    clips: usize,
}

/// The order clips are shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Sort {
    #[default]
    Newest,
    Oldest,
    Largest,
    Smallest,
    /// The favourites alone, newest first.
    Favourite,
}

const SORTS: [Sort; 5] = [
    Sort::Newest,
    Sort::Oldest,
    Sort::Largest,
    Sort::Smallest,
    Sort::Favourite,
];

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Self::Newest => "Newest first",
            Self::Oldest => "Oldest first",
            Self::Largest => "Largest first",
            Self::Smallest => "Smallest first",
            Self::Favourite => "Favourite",
        }
    }

    /// Whether clips in this order fall into days.
    fn by_day(self) -> bool {
        matches!(self, Self::Newest | Self::Oldest)
    }
}

/// One of the toolbar's two lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choosing {
    Game = 0,
    Sort = 1,
}

/// A line picked from one of the toolbar's lists.
#[derive(Clone)]
enum Pick {
    Game(Option<String>),
    Sort(Sort),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    /// The heading for the day at this index.
    Day(usize),
    /// The clips at these indexes, side by side.
    Clips(Range<usize>),
    /// The clips at the first indexes, which may be none, and the cards that are not
    /// clips at the second (`Gallery::live_cards`) before or after them.
    Live(Range<usize>, Live, Range<usize>),
}

enum Picture {
    /// Asked for; not made yet.
    Waiting,
    Ready(PathBuf),
    /// The clip would not give up a picture. Not asked for again.
    Missing,
}

/// A clip was clicked, to be played.
pub struct Open(pub ClipFile);

impl EventEmitter<Open> for Gallery {}

/// Compress was picked from a clip's menu.
pub struct Compress(pub ClipFile);

impl EventEmitter<Compress> for Gallery {}

/// Save audio was picked from a clip's menu.
pub struct SaveAudio(pub ClipFile);

impl EventEmitter<SaveAudio> for Gallery {}

/// Restore original was picked from a clip's menu.
pub struct Restore(pub PathBuf);

impl EventEmitter<Restore> for Gallery {}

/// What the window is doing to a clip, which its card says where its size is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Cropping,
    /// Cutting it down, over itself or as a copy.
    Saving,
    /// Putting it back as it was recorded.
    Restoring,
}

impl Doing {
    fn said(self) -> &'static str {
        match self {
            Self::Cropping => "Cropping...",
            Self::Saving => "Saving...",
            Self::Restoring => "Restoring...",
        }
    }
}

/// What is being done to `clip`, of the clips something is being done to.
fn doing(busy: &[(PathBuf, Doing)], clip: &Path) -> Option<Doing> {
    busy.iter()
        .find(|(held, _)| held == clip)
        .map(|(_, doing)| *doing)
}

impl Gallery {
    pub fn new(library: Library, cx: &mut Context<Self>) -> Self {
        let (made, mut pictures_made) = mpsc::unbounded::<Done>();
        let pictures = cx.spawn(async move |this, cx| {
            while let Some(done) = pictures_made.next().await {
                let kept = this.update(cx, |this: &mut Self, cx| {
                    let picture = if done.made {
                        Picture::Ready(done.picture)
                    } else {
                        Picture::Missing
                    };
                    this.pictures.insert(done.clip, picture);
                    cx.notify();
                });
                if kept.is_err() {
                    break;
                }
            }
        });
        let (changed, mut heard) = mpsc::unbounded::<()>();
        let hearing = cx.spawn(async move |this, cx| {
            while heard.next().await.is_some() {
                if this
                    .update(cx, |this: &mut Self, cx| this.refresh(cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut gallery = Self {
            library,
            all: Vec::new(),
            clips: Vec::new(),
            game: None,
            sort: Sort::default(),
            selected: HashSet::new(),
            anchor: None,
            choosing: None,
            choosers: Default::default(),
            days: Vec::new(),
            today: format::day_of(SystemTime::now()),
            rows: Vec::new(),
            columns: 1,
            row_height: px(0.),
            list: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            listed: false,
            pictures: HashMap::new(),
            about: HashMap::new(),
            settling: false,
            tried: HashMap::new(),
            open: HashSet::new(),
            logos: HashMap::new(),
            loading_logos: HashSet::new(),
            thumbnails: Thumbnails::start(made),
            cache: cx.new(|cx| PictureCache::new(PICTURES_KEPT, cx)),
            drag: None,
            autoscroll: None,
            menu: None,
            compressing: None,
            busy: Vec::new(),
            problem: None,
            recording: None,
            saving: Vec::new(),
            leaving: Vec::new(),
            readings: 0,
            shown_reading: 0,
            live_cards: Vec::new(),
            live: None,
            watch: None,
            changed,
            _hearing: hearing,
            reading_lengths: None,
            _pictures_made: pictures,
        };
        // A menu stays where it was opened on the window, so the list moving away under it
        // closes it.
        let this = cx.entity().downgrade();
        gallery.list.set_scroll_handler(move |_, _, cx| {
            this.update(cx, |this: &mut Self, cx| {
                if this.menu.take().is_some() {
                    cx.notify();
                }
            })
            .ok();
        });
        gallery.listen();
        gallery.refresh(cx);
        gallery
    }

    /// Shows a different library from now on.
    pub fn set_library(&mut self, library: Library, cx: &mut Context<Self>) {
        if library != self.library {
            self.library = library;
            self.pictures.clear();
            self.listed = false;
            self.listen();
            self.refresh(cx);
        }
    }

    /// Starts hearing the library's clip folders change, in place of any watch before.
    fn listen(&mut self) {
        self.watch = None;
        self.watch = folders::Watch::start(&self.library.kinds(), self.changed.clone());
    }

    /// The window's look every few seconds: where the folders cannot be heard (not made
    /// yet, a drive unplugged) they are read instead, and heard again once they can be.
    /// A new day has them read too, so that "Today" moves on with nothing saved.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        // A folder renamed or moved away is still heard where it went, so one no longer
        // in its place is listened for again there.
        let in_place = self.library.kinds().iter().all(|folder| folder.is_dir());
        if in_place && self.watch.as_ref().is_some_and(folders::Watch::hearing) {
            if format::day_of(SystemTime::now()) != self.today {
                self.refresh(cx);
            } else if !self.open.is_empty() {
                self.open.clear();
                self.settle_sounds(cx);
            }
            return;
        }
        self.listen();
        // Whatever changed while nothing heard it, or the folders read as before.
        self.refresh(cx);
    }

    /// Shows a card for each clip the recorder is saving, newest first, until its file is
    /// listed. One the recorder no longer lists, saved or given up, keeps its card until
    /// the folders have been read since, so its card and its clip never both show, nor
    /// neither.
    pub fn set_saving(&mut self, saving: Vec<SavingClip>, cx: &mut Context<Self>) {
        // Cards put there to be looked at stay.
        if crate::shown("saving") {
            return;
        }
        let gone: Vec<SavingClip> = self
            .saving
            .iter()
            .filter(|old| !saving.iter().any(|new| new.id == old.id))
            .cloned()
            .collect();
        self.saving = saving;
        if !gone.is_empty() {
            self.refresh(cx);
            let reading = self.readings;
            self.leaving
                .extend(gone.into_iter().map(|clip| (clip, reading)));
        }
        if self.place_live() {
            self.apply();
        }
        cx.notify();
    }

    /// Shows a card for the session being recorded whole, or none once it has ended. Its
    /// file is a clip from then on, so the folders are read again.
    pub fn set_recording(&mut self, recording: Option<Recording>, cx: &mut Context<Self>) {
        // A card put there to be looked at stays.
        if crate::shown("recording") {
            return;
        }
        let game = |recording: &Option<Recording>| recording.as_ref().map(|it| it.game.clone());
        let another = game(&recording) != game(&self.recording);
        self.recording = recording;
        if self.place_live() {
            self.apply();
        }
        if another && self.recording.is_none() {
            self.refresh(cx);
        }
        cx.notify();
    }

    /// Reads the library's folders again, off the main thread, and shows what changed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let library = self.library.clone();
        self.readings += 1;
        let number = self.readings;
        cx.spawn(async move |this, cx| {
            let reading = library.clone();
            let clips = cx.background_spawn(async move { reading.clips() }).await;
            let _ = this.update(cx, |this, cx| {
                // The answer to a question about a library since replaced is dropped, and
                // one overtaken by a newer answer.
                if this.library == library && number > this.shown_reading {
                    this.shown_reading = number;
                    this.show(clips, number, cx);
                    this.open.clear();
                    this.settle_sounds(cx);
                }
            });
        })
        .detach();
    }

    /// Shows the folders as reading `number` found them.
    fn show(&mut self, all: Vec<ClipFile>, number: u64, cx: &mut Context<Self>) {
        let today = format::day_of(SystemTime::now());
        // The cards of clips saved before this reading was asked for go: their files are
        // in it, or never will be.
        let leaving = self.leaving.len();
        self.leaving.retain(|(_, asked)| *asked > number);
        if self.listed && all == self.all && today == self.today {
            if self.leaving.len() != leaving {
                if self.place_live() {
                    self.apply();
                }
                cx.notify();
            }
            return;
        }
        let first_look = !self.listed;
        self.listed = true;
        self.today = today;
        self.all = all;
        if first_look {
            self.show_as_asked();
        }
        self.apply();
        self.read_lengths(cx);
        self.read_logos(cx);
        cx.notify();
    }

    /// Opens what `ECHO_SHOW` asks to have showing, for a look without a click.
    fn show_as_asked(&mut self) {
        if crate::shown("menu")
            && let Some(first) = self.all.first()
        {
            self.menu = Some((first.path.clone(), point(px(300.), px(376.))));
        }
        if crate::shown("selected") {
            self.selected = self
                .all
                .iter()
                .take(2)
                .map(|clip| clip.path.clone())
                .collect();
        }
        if crate::shown("games") {
            self.choosing = Some(Choosing::Game);
        }
        if crate::shown("sort") {
            self.choosing = Some(Choosing::Sort);
            self.sort = Sort::Largest;
        }
        if crate::shown("recording") {
            self.recording = Some(Recording {
                game: "Test Game".to_owned(),
                logo: None,
                stop: Some(Hotkeys::default().record),
            });
        }
        if crate::shown("saving") {
            self.saving = [(1, 300), (0, 30)]
                .into_iter()
                .map(|(id, seconds)| SavingClip {
                    id,
                    game: "Test Game".to_owned(),
                    length: Duration::from_secs(seconds),
                    file: None,
                    logo: None,
                })
                .collect();
        }
    }

    /// Works out the clips to show from all of them, the game asked for and the order.
    fn apply(&mut self) {
        // A game with no clips left is no longer one to narrow to.
        if let Some(game) = &self.game
            && !self.all.iter().any(|clip| clip.game == *game)
        {
            self.game = None;
        }
        let root = self.library.root();
        self.clips = arranged(&self.all, self.game.as_deref(), self.sort, |clip| {
            favourites::is(root, clip)
        });
        self.place_live();
        self.days = if self.sort.by_day() {
            days(&self.clips, self.today, self.live)
        } else {
            vec![Day {
                label: if self.sort == Sort::Favourite {
                    "Favourites".into()
                } else {
                    "All clips".into()
                },
                first: 0,
                clips: self.clips.len(),
            }]
        };
        // Nothing stays selected, or keeps a menu open, that is not on the screen.
        let shown: HashSet<&PathBuf> = self.clips.iter().map(|clip| &clip.path).collect();
        self.selected.retain(|clip| shown.contains(clip));
        if let Some((clip, _)) = &self.menu
            && !shown.contains(clip)
        {
            self.menu = None;
        }
        self.arrange();
    }

    /// Works out the cards that are not clips, and where they go. True if how many there
    /// are or where they go changed, which lays the rows out again (`apply`); a card
    /// changed in place (its logo) needs nothing more than drawing.
    fn place_live(&mut self) -> bool {
        let before = (self.live, self.live_cards.len());
        self.live_cards = live_cards(
            self.recording.as_ref(),
            self.saving
                .iter()
                .chain(self.leaving.iter().map(|(clip, _)| clip)),
            &self.all,
        );
        self.live_cards
            .retain(|card| live(card.game(), self.game.as_deref(), self.sort).is_some());
        self.live = self
            .live_cards
            .first()
            .and_then(|card| live(card.game(), self.game.as_deref(), self.sort));
        if self.live == Some(Live::Last) {
            self.live_cards.reverse();
        }
        (self.live, self.live_cards.len()) != before
    }

    /// Takes a line picked from one of the toolbar's lists.
    fn pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        self.choosing = None;
        match pick {
            Pick::Game(game) => self.game = game,
            Pick::Sort(sort) => self.sort = sort,
        }
        self.apply();
        cx.notify();
    }

    /// Makes a clip a favourite, or no longer one, from its star or its menu.
    fn set_favourite(&mut self, clip: &Path, on: bool, cx: &mut Context<Self>) {
        if let Err(e) = favourites::set(self.library.root(), clip, on, cx) {
            self.problem = Some(format!("Your favourites could not be read: {e}").into());
        }
        self.favourites_changed(cx);
    }

    /// A clip was made a favourite or no longer one, here or in the player: in that order
    /// it moves.
    pub fn favourites_changed(&mut self, cx: &mut Context<Self>) {
        if self.sort == Sort::Favourite {
            self.apply();
        }
        cx.notify();
    }

    /// Takes a click on a clip's circle: selects the clip, or lets it go. With Shift held
    /// (`extend`) it selects every clip from the one last selected to this one instead.
    fn toggle(&mut self, clip: PathBuf, extend: bool, cx: &mut Context<Self>) {
        let run = self
            .anchor
            .as_ref()
            .filter(|anchor| extend && self.selected.contains(*anchor))
            .and_then(|anchor| between(&self.clips, anchor, &clip));
        if let Some(run) = run {
            self.selected
                .extend(self.clips[run].iter().map(|clip| clip.path.clone()));
            self.anchor = Some(clip);
        } else if !self.selected.remove(&clip) {
            self.selected.insert(clip.clone());
            self.anchor = Some(clip);
        }
        cx.notify();
    }

    /// How much of what is under a heading is selected.
    fn day_selected(&self, day: usize) -> Picked {
        let day = &self.days[day];
        picked(
            &self.clips[day.first..day.first + day.clips],
            &self.selected,
        )
    }

    /// Selects every clip under a heading, or none of them if all were.
    fn toggle_day(&mut self, day: usize, cx: &mut Context<Self>) {
        let all = self.day_selected(day) == Picked::All;
        let day = &self.days[day];
        for clip in &self.clips[day.first..day.first + day.clips] {
            if all {
                self.selected.remove(&clip.path);
            } else {
                self.selected.insert(clip.path.clone());
            }
        }
        cx.notify();
    }

    /// Lays the clips out in rows again, for a new list of clips or a new width.
    fn arrange(&mut self) {
        let counts: Vec<usize> = self.days.iter().map(|day| day.clips).collect();
        self.rows = rows(&counts, self.columns, self.live, self.live_cards.len());
        // A height to assume for rows not built yet, so the scrollbar is the right size
        // from the start without building every row.
        self.list
            .reset_with_uniform_height(self.rows.len(), self.row_height);
    }

    /// Says which clip is being compressed, or that none is any longer.
    pub fn set_compressing(&mut self, clip: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.compressing != clip {
            self.compressing = clip;
            cx.notify();
        }
    }

    /// Says which clips something else is being done to, and what.
    pub fn set_busy(&mut self, busy: Vec<(PathBuf, Doing)>, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// The clip is being compressed, cropped, saved or restored: written in its own place,
    /// or read to be written anew, it is not played, deleted or offered anything else
    /// meanwhile.
    fn held(&self, clip: &Path) -> bool {
        self.compressing.as_deref() == Some(clip) || doing(&self.busy, clip).is_some()
    }

    /// Lets go of the GPU's copies of the cards' pictures while the player takes the
    /// gallery's place: GPUI would otherwise keep them there for the gallery's return.
    /// The pictures themselves are kept, so the cards show them again the moment the
    /// gallery is back, with no file read and no card left empty meanwhile.
    pub fn let_go_of_pictures(&mut self, cx: &mut Context<Self>) {
        self.cache.update(cx, |cache, cx| cache.rest(cx));
    }

    /// The picture a clip's card shows, if it has been read: what the player draws
    /// where the clip will show, until the clip does.
    pub fn picture_of(&self, clip: &Path, cx: &App) -> Option<Arc<RenderImage>> {
        let Some(Picture::Ready(picture)) = self.pictures.get(clip) else {
            return None;
        };
        self.cache.read(cx).read(picture)
    }

    /// Drops what is remembered of a clip whose file was written again under the same
    /// name: its length and its picture are read from the new file.
    pub fn forget(&mut self, clip: &Path, cx: &mut Context<Self>) {
        let picture = self.library.thumbnail_path(clip);
        let _ = std::fs::remove_file(&picture);
        self.pictures.remove(clip);
        self.about.remove(clip);
        self.cache
            .update(cx, |cache, cx| cache.forget(&picture, cx));
        self.read_lengths(cx);
        self.refresh(cx);
        cx.notify();
    }

    /// Reads again what a clip's file says about it, after something was written into the
    /// file that leaves its picture as it was: which of its sounds are muted.
    pub fn read_again(&mut self, clip: &Path, cx: &mut Context<Self>) {
        self.about.remove(clip);
        self.read_lengths(cx);
        cx.notify();
    }

    /// Reads how long each clip runs, whether it was trimmed and what is muted in it, for
    /// the clips not read yet.
    fn read_lengths(&mut self, cx: &mut Context<Self>) {
        let unread: Vec<PathBuf> = self
            .all
            .iter()
            .filter(|clip| !self.about.contains_key(&clip.path))
            .map(|clip| clip.path.clone())
            .collect();
        if unread.is_empty() {
            return;
        }
        self.reading_lengths = Some(cx.spawn(async move |this, cx| {
            for some in unread.chunks(LENGTHS_AT_A_TIME) {
                let some = some.to_vec();
                let read = cx
                    .background_spawn(async move {
                        some.into_iter()
                            .map(|clip| {
                                let about = echo_core::mp4::about(&clip);
                                (clip, about)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let kept = this.update(cx, |this, cx| {
                    for (clip, about) in read {
                        if !about.out_of_place {
                            this.tried.remove(&clip);
                        }
                        this.about.insert(clip, about);
                    }
                    this.settle_sounds(cx);
                    cx.notify();
                });
                if kept.is_err() {
                    break;
                }
            }
        }));
    }

    /// Has the next clip that other players play with sounds muted here play without them
    /// there too, off the window's thread and one at a time: one just muted, or one muted
    /// by a version that did not do this.
    fn settle_sounds(&mut self, cx: &mut Context<Self>) {
        if self.settling {
            return;
        }
        let next = self.all.iter().find_map(|clip| {
            let about = self.about.get(&clip.path)?;
            let muted = about.muted.byte();
            let due = about.out_of_place
                && self.tried.get(&clip.path) != Some(&muted)
                && !self.open.contains(&clip.path)
                && !self.held(&clip.path);
            due.then(|| (clip.path.clone(), muted))
        });
        let Some((clip, muted)) = next else {
            return;
        };
        self.settling = true;
        cx.spawn(async move |this, cx| {
            let file = clip.clone();
            let settled = cx
                .background_spawn(async move { mutes::settle(&file).map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.settling = false;
                match settled {
                    Ok(Settled::Held) => {
                        this.open.insert(clip);
                    }
                    settled => {
                        if let Err(e) = settled {
                            eprintln!(
                                "other players play what is muted in {}: {e}",
                                clip.display()
                            );
                        }
                        this.tried.insert(clip.clone(), muted);
                        this.read_again(&clip, cx);
                    }
                }
                this.settle_sounds(cx);
            });
        })
        .detach();
    }

    /// The logo of `game`, if it has been found.
    fn logo_for(&self, game: &str) -> Option<Arc<RenderImage>> {
        self.logos
            .get(&folder_name(game))
            .and_then(|logo| logo.clone())
    }

    /// Reads the logo of every game listed that has not been looked up yet, off the
    /// window's thread.
    fn read_logos(&mut self, cx: &mut Context<Self>) {
        let mut missing: Vec<String> = Vec::new();
        for clip in &self.all {
            let key = folder_name(&clip.game);
            if !self.logos.contains_key(&key) && self.loading_logos.insert(key.clone()) {
                missing.push(key);
            }
        }
        if missing.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let steam = SteamGames::installed();
                    let folder = logo::folder();
                    missing
                        .into_iter()
                        .map(|game| {
                            let found = logo::for_game(&game, &steam, &folder);
                            (game, found)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for (game, found) in loaded {
                    this.loading_logos.remove(&game);
                    if found.is_none() && this.logos.get(&game).is_some_and(Option::is_some) {
                        continue;
                    }
                    if let Some(old) = this.logos.insert(game, found.map(Arc::new)).flatten() {
                        cx.drop_image(old, None);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads the logo of `game` again after the top bar kept a fresh copy of it, so a
    /// non-Steam game played for the first time shows its logo in the gallery at once.
    pub fn reload_logo(&mut self, game: String, cx: &mut Context<Self>) {
        let key = folder_name(&game);
        if key.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let load = key.clone();
            let found = cx
                .background_spawn(async move {
                    let steam = SteamGames::installed();
                    logo::for_game(&load, &steam, &logo::folder())
                })
                .await;
            let Some(found) = found else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(old) = this.logos.insert(key, Some(Arc::new(found))).flatten() {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The picture for a clip if there is one, asking for it to be made if not.
    fn picture(&mut self, clip: &Path) -> Option<PathBuf> {
        match self.pictures.get(clip) {
            Some(Picture::Ready(picture)) => Some(picture.clone()),
            Some(Picture::Waiting | Picture::Missing) => None,
            None => {
                let picture = self.library.thumbnail_path(clip);
                if picture.is_file() {
                    self.pictures
                        .insert(clip.to_owned(), Picture::Ready(picture.clone()));
                    Some(picture)
                } else {
                    self.thumbnails.ask(Job {
                        clip: clip.to_owned(),
                        picture,
                    });
                    self.pictures.insert(clip.to_owned(), Picture::Waiting);
                    None
                }
            }
        }
    }

    fn row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.rows.get(index).cloned() {
            Some(Row::Day(day)) => self.heading(day, cx),
            Some(Row::Clips(clips)) => self.cards(clips, None, cx),
            Some(Row::Live(clips, live, cards)) => self.cards(clips, Some((live, cards)), cx),
            None => div().into_any_element(),
        }
    }

    /// A row of cards: these clips', and the cards that are not clips before or after them
    /// if any are in the row.
    fn cards(
        &mut self,
        clips: Range<usize>,
        live: Option<(Live, Range<usize>)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut cards: Vec<AnyElement> = clips.map(|clip| self.card(clip, cx)).collect();
        if let Some((live, those)) = live {
            let others = those.filter_map(|card| self.live_cards.get(card).cloned());
            let others: Vec<AnyElement> = others
                .map(|card| {
                    let fallback = self.logo_for(card.game());
                    live_card(&card, fallback)
                })
                .collect();
            match live {
                Live::First => {
                    cards.splice(0..0, others);
                }
                Live::Last => cards.extend(others),
            }
        }
        let spare = self.columns.saturating_sub(cards.len());
        div()
            .w_full()
            .px(px(EDGE))
            .pb(px(GAP))
            .flex()
            .gap(px(GAP))
            .children(cards)
            // Empty places keep the cards of a short last row the same width.
            .children((0..spare).map(|_| div().flex_1().min_w_0()))
            .into_any_element()
    }

    fn heading(&self, day: usize, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.day_selected(day);
        let hovered: SharedString = format!("day-{day}").into();
        let room = px(DAY_CIRCLE + DAY_CIRCLE_GAP);
        // Selects the whole day. It has room only once one of the day's clips is selected,
        // or while the mouse is over the heading's words, which it moves along. The room
        // is what changes, not whether the circle is drawn, and the mouse opens it always,
        // so that what this box knows of the mouse is never left over from before a
        // selection.
        let circle = div()
            .id(("day-circle", day))
            .flex_none()
            .flex()
            .items_center()
            .overflow_hidden()
            .w(if selected == Picked::None {
                px(0.)
            } else {
                room
            })
            .group_hover(hovered.clone(), move |style| style.w(room))
            .child(
                select_circle(
                    ("select-day", day),
                    DAY_CIRCLE,
                    selected == Picked::All,
                    theme::faint(),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_day(day, cx))),
            );
        div()
            .w_full()
            .h(px(HEADING))
            .px(px(EDGE))
            .flex()
            .items_center()
            .child(
                div()
                    .group(hovered)
                    .flex_none()
                    .flex()
                    .items_center()
                    // A heading with no clip under it (a session being recorded) has
                    // nothing to select.
                    .when(self.days[day].clips > 0, |words| words.child(circle))
                    .child(
                        div()
                            .flex_none()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(self.days[day].label.clone()),
                    ),
            )
            .into_any_element()
    }

    /// The bar over the clips: which game, what order, and what to do with the selection.
    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // The games are gone through only for the list that shows them.
        let mut games: Vec<(SharedString, bool, Pick)> = Vec::new();
        if self.choosing == Some(Choosing::Game) {
            games.push(("All games".into(), self.game.is_none(), Pick::Game(None)));
            games.extend(games_in(&self.all).into_iter().map(|game| {
                let picked = self.game.as_deref() == Some(game.as_str());
                (game.clone().into(), picked, Pick::Game(Some(game)))
            }));
        }
        let orders = SORTS
            .into_iter()
            .map(|sort| (sort.label().into(), sort == self.sort, Pick::Sort(sort)))
            .collect();
        let game: SharedString = self
            .game
            .clone()
            .map_or_else(|| "All games".into(), Into::into);
        let selected = self.selected.len();

        div()
            .flex_none()
            .h(px(TOOLBAR))
            .px(px(EDGE))
            .flex()
            .items_center()
            .gap_2()
            .child(self.chooser(Choosing::Game, FILTER, game, games, cx))
            .child(self.chooser(Choosing::Sort, SORT, self.sort.label().into(), orders, cx))
            .child(div().flex_1())
            .when(selected > 0, |bar| {
                bar.child(
                    div()
                        .mr_1()
                        .text_sm()
                        .text_color(theme::muted())
                        .child(format!("{selected} selected")),
                )
                .child(
                    button("clear-selection", "Clear selection", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.selected.clear();
                            cx.notify();
                        },
                    )),
                )
                .child(
                    danger_button("delete-selected", "Delete all")
                        .on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx))),
                )
            })
    }

    /// One of the toolbar's lists: a button saying what is picked, and under it, while it
    /// is open, the lines to pick from.
    fn chooser(
        &self,
        which: Choosing,
        glyph: &'static str,
        label: SharedString,
        lines: Vec<(SharedString, bool, Pick)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.choosing == Some(which);
        let place = self.choosers[which as usize].clone();
        let button_place = place.clone();
        div()
            .relative()
            .child(
                div()
                    .id(("chooser", which as usize))
                    .relative()
                    .h(px(30.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choosing = (this.choosing != Some(which)).then_some(which);
                        cx.notify();
                    }))
                    .child(
                        canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .child(
                        icon_by_words(glyph)
                            .text_size(px(14.))
                            .text_color(theme::muted()),
                    )
                    .child(label)
                    .child(
                        icon(CHEVRON_DOWN)
                            .text_size(px(10.))
                            .text_color(theme::muted()),
                    ),
            )
            .when(open, |control| {
                control.child(
                    deferred(
                        list_box(("choices", which as usize))
                            .absolute()
                            .top(px(34.))
                            .left_0()
                            .min_w(px(200.))
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &MouseDownEvent, _, cx| {
                                    // A press on the button closes the list itself.
                                    if !button_place.get().contains(&event.position) {
                                        this.choosing = None;
                                        cx.notify();
                                    }
                                },
                            ))
                            .children(lines.into_iter().enumerate().map(
                                |(line, (label, picked, pick))| {
                                    list_line(("choice", line), picked)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.pick(pick.clone(), cx);
                                        }))
                                        .child(label)
                                },
                            )),
                    )
                    .with_priority(1),
                )
            })
    }

    fn card(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let clip = self.clips[index].clone();
        let picture = self.picture(&clip.path);
        let logo = self.logo_for(&clip.game);
        let no_picture = matches!(self.pictures.get(&clip.path), Some(Picture::Missing));
        let about = self.about.get(&clip.path).copied().unwrap_or_default();
        let age = SystemTime::now()
            .duration_since(clip.saved)
            .unwrap_or_default();
        let opened = clip.clone();
        let let_go = clip.clone();
        let gallery = cx.weak_entity();
        let for_menu = clip.path.clone();
        let for_button = clip.path.clone();
        let for_circle = clip.path.clone();
        let for_star = clip.path.clone();
        let favourite = favourites::is(self.library.root(), &clip.path);
        let menu_open = self
            .menu
            .as_ref()
            .is_some_and(|(open, _)| *open == clip.path);
        let selected = self.selected.contains(&clip.path);
        let compressing = self.compressing.as_deref() == Some(clip.path.as_path());
        let doing = doing(&self.busy, &clip.path);
        // The circle that selects a clip shows on the card under the mouse, and on every
        // card once any is selected.
        let circles_show = !self.selected.is_empty();
        let hovered: SharedString = format!("clip-{index}").into();

        div()
            .id(("clip", index))
            .group(hovered.clone())
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(if menu_open || selected {
                theme::accent()
            } else {
                theme::border()
            })
            .bg(theme::panel())
            .cursor_pointer()
            .hover(|style| style.border_color(theme::accent()))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Open(opened.clone()))))
            // A press that moves carries the clip's file out of the window. Windows draws
            // the file under the mouse, so GPUI is given nothing to draw there.
            .on_drag(
                Carried(clip.path.clone()),
                move |carried: &Carried, _, window, cx| {
                    let _ = gallery.update(cx, |this, cx| this.carry_out(&carried.0, window, cx));
                    cx.new(|_| EmptyView)
                },
            )
            // Let go on its own card, the press was a click: GPUI calls any press that
            // moves two pixels a drag, and gives no click after one.
            .on_drop(cx.listener(move |_, carried: &Carried, _, cx| {
                if carried.0 == let_go.path {
                    cx.emit(Open(let_go.clone()));
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.menu = Some((for_menu.clone(), event.position));
                    cx.notify();
                }),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .aspect_ratio(16. / 9.)
                    .rounded_t(px(PICTURE_CORNER))
                    .bg(gpui::black())
                    .when(no_picture, |frame| {
                        frame.child(
                            div()
                                .absolute()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .text_color(theme::faint())
                                .child("No preview"),
                        )
                    })
                    .when_some(picture, |frame, picture| {
                        frame.child(
                            img(picture)
                                .absolute()
                                .size_full()
                                .rounded_t(px(PICTURE_CORNER))
                                .object_fit(ObjectFit::Cover),
                        )
                    })
                    .when_some(about.duration, |frame, length| {
                        // A sound muted in the clip: its icon crossed out, in red, in a
                        // box of its own as tall as the length's.
                        let muted = |glyph: gpui::Div| {
                            div()
                                .px_1()
                                .flex()
                                .items_center()
                                .rounded_sm()
                                .bg(theme::badge())
                                .text_color(theme::recording())
                                .child(glyph)
                        };
                        let glyph = |glyph| icon(glyph).text_size(px(11.));
                        frame.child(
                            div()
                                .absolute()
                                .right_2()
                                .bottom_2()
                                .flex()
                                .gap_1()
                                .when(about.muted.game, |row| row.child(muted(glyph(SPEAKER_OFF))))
                                .when(about.muted.mic, |row| {
                                    row.child(muted(glyph(MICROPHONE_OFF)))
                                })
                                .when(about.muted.discord, |row| {
                                    row.child(muted(discord_off(
                                        11.,
                                        theme::recording(),
                                        theme::badge(),
                                    )))
                                })
                                .child(
                                    div()
                                        .px_1p5()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .rounded_sm()
                                        .bg(theme::badge())
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        // A clip that was cropped says so, and one that
                                        // was cut down: before its length, in the same
                                        // white.
                                        .when(about.cropped, |badge| {
                                            badge.child(crop_icon_sized(
                                                11.,
                                                2.,
                                                1.1,
                                                theme::text(),
                                            ))
                                        })
                                        .when(about.trimmed, |badge| {
                                            badge.child(
                                                gpui::svg()
                                                    .data(TRIMMED)
                                                    .size(px(13.))
                                                    .flex_none()
                                                    .text_color(theme::text()),
                                            )
                                        })
                                        .child(format::length(length)),
                                ),
                        )
                    })
                    .child(
                        select_circle(("select", index), CARD_CIRCLE, selected, theme::text())
                            .absolute()
                            .top_2()
                            .left_2()
                            .when(!selected, |circle| circle.bg(theme::badge()))
                            .when(!circles_show, |circle| {
                                circle
                                    .opacity(0.)
                                    .group_hover(hovered.clone(), |style| style.opacity(1.))
                            })
                            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                // The click is the circle's alone: it does not open the clip.
                                cx.stop_propagation();
                                this.toggle(for_circle.clone(), event.modifiers().shift, cx);
                            })),
                    )
                    // A favourite's star is always there; any other card's shows under the
                    // mouse.
                    .child(
                        favourite_star(("favourite", index), favourite)
                            .absolute()
                            .top_1()
                            .right_1()
                            .when(!favourite, |star| {
                                star.opacity(0.)
                                    .group_hover(hovered, |style| style.opacity(1.))
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                // The click is the star's alone: it does not open the clip.
                                cx.stop_propagation();
                                this.set_favourite(&for_star, !favourite, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .h(px(CAPTION))
                    .pl_3()
                    .pr_1p5()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(card_game_title(clip.game.clone().into(), logo))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    // Green for a clip made smaller, and while it is
                                    // being: then the words stand where its size does.
                                    .child(
                                        div()
                                            .flex_none()
                                            .when(compressing || about.compressed, |size| {
                                                size.text_color(theme::smaller())
                                            })
                                            .child(if compressing {
                                                "Compressing...".to_owned()
                                            } else if let Some(doing) = doing {
                                                doing.said().to_owned()
                                            } else {
                                                format::size(clip.size)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .child(format!("\u{b7} {}", format::age(age))),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id(("clip-menu", index))
                            .size(px(28.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .text_color(theme::muted())
                            .when(menu_open, |button| button.bg(theme::hover()))
                            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                // The click is the button's alone: it does not open the clip.
                                cx.stop_propagation();
                                this.menu = Some((for_button.clone(), event.position()));
                                cx.notify();
                            }))
                            .child(dots()),
                    ),
            )
            .into_any_element()
    }

    /// The menu for one clip, with its corner at `at`.
    fn clip_menu(&self, clip: &Path, at: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let clip = clip.to_owned();
        // A clip is compressed once: one that says it has been is not offered it again.
        let compressed = self.about.get(&clip).is_some_and(|about| about.compressed);
        let under_way = self.compressing.as_deref() == Some(clip.as_path());
        let busy = doing(&self.busy, &clip).is_some();
        // One at a time: while another clip is, this one is not offered it. Nor while
        // something else is being done to this one.
        let elsewhere = (self.compressing.is_some() && !under_way) || busy;
        let held = self.held(&clip);
        let edited = self.about.get(&clip).is_some_and(|about| about.edited());
        let favourite = favourites::is(self.library.root(), &clip);
        deferred(
            anchored().position(at).snap_to_window().child(
                clip_menu(
                    Compression::of(under_way, compressed, elsewhere),
                    held,
                    edited,
                    favourite,
                    cx.listener(move |this, action: &ClipAction, _, cx| match action {
                        // Not while ffmpeg is reading it, or about to take its place.
                        ClipAction::Delete | ClipAction::SaveAudio | ClipAction::Restore
                            if held =>
                        {
                            this.menu = None;
                            cx.notify();
                        }
                        // The window asks how, and does it.
                        ClipAction::Compress => {
                            this.menu = None;
                            let asked = this.all.iter().find(|file| file.path == clip).cloned();
                            if let Some(asked) = asked {
                                cx.emit(Compress(asked));
                            }
                            cx.notify();
                        }
                        ClipAction::SaveAudio => {
                            this.menu = None;
                            let asked = this.all.iter().find(|file| file.path == clip).cloned();
                            if let Some(asked) = asked {
                                cx.emit(SaveAudio(asked));
                            }
                            cx.notify();
                        }
                        ClipAction::Favourite => {
                            this.menu = None;
                            this.set_favourite(&clip, !favourite, cx);
                        }
                        ClipAction::ShowInFolder => this.show_in_folder(clip.clone(), cx),
                        // The window does it, and holds the clip meanwhile.
                        ClipAction::Restore => {
                            this.menu = None;
                            cx.emit(Restore(clip.clone()));
                            cx.notify();
                        }
                        ClipAction::Delete => this.delete(clip.clone(), cx),
                    }),
                )
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    cx.notify();
                })),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// Hands the clip the mouse has taken hold of to Windows, to be carried to another
    /// program, and every other selected clip with it if it is one of them.
    fn carry_out(&mut self, clip: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let files = carried(&self.clips, &self.selected, clip);
        // Windows runs the window's messages itself until the mouse is let go, and GPUI
        // draws the window from them: that can only be from a task of its own, where
        // nothing of GPUI's is in hand.
        cx.spawn_in(window, async move |this, cx| {
            // Let go before this was got to, the press was a click, and with no button
            // held Windows would take the files as dropped at once.
            if !cx.update(|_, cx| cx.has_active_drag()).unwrap_or(false) {
                return;
            }
            // Letting go over nothing and Escape are no error.
            let carried = files::drag_out(&files);
            // Windows took the mouse and kept its letting go to itself.
            let _ = cx.update(|window, cx| cx.stop_active_drag(window));
            if let Err(e) = carried {
                let _ = this.update(cx, |this, cx| {
                    this.problem = Some(format!("The clip could not be dragged out: {e}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens Explorer on a clip's folder with the clip selected.
    fn show_in_folder(&mut self, clip: PathBuf, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let shown = cx
                .background_spawn(async move { files::show_in_folder(&clip) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.problem = shown
                    .err()
                    .map(|e| format!("Explorer could not be opened: {e}").into());
                cx.notify();
            });
        })
        .detach();
    }

    /// Sends a clip to the Recycle Bin and takes it off the screen.
    fn delete(&mut self, clip: PathBuf, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
        let picture = self.library.thumbnail_path(&clip);
        cx.spawn(async move |this, cx| {
            let file = clip.clone();
            let done = cx
                .background_spawn(async move { files::recycle(&file) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match done {
                    Ok(()) => {
                        // The picture is ours, made from the clip, and goes with it.
                        let _ = std::fs::remove_file(&picture);
                        this.cache
                            .update(cx, |cache, cx| cache.forget(&picture, cx));
                        this.pictures.remove(&clip);
                        this.about.remove(&clip);
                        // The clip is gone either way.
                        let _ = favourites::set(this.library.root(), &clip, false, cx);
                        this.problem = None;
                        this.refresh(cx);
                    }
                    Err(e) => {
                        let name = clip.file_name().unwrap_or_default().to_string_lossy();
                        this.problem = Some(format!("{name} was not deleted: {e}").into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Sends every selected clip to the Recycle Bin.
    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let clips: Vec<PathBuf> = self
            .clips
            .iter()
            .filter(|clip| self.selected.contains(&clip.path))
            // Not one ffmpeg is reading, or about to take the place of.
            .filter(|clip| !self.held(&clip.path))
            .map(|clip| clip.path.clone())
            .collect();
        if clips.is_empty() {
            return;
        }
        let pictures: Vec<PathBuf> = clips
            .iter()
            .map(|clip| self.library.thumbnail_path(clip))
            .collect();
        cx.spawn(async move |this, cx| {
            let files = clips.clone();
            // Which went, as well as whether all did: one may be held open by a player.
            let (done, gone) = cx
                .background_spawn(async move {
                    let done = files::recycle_all(&files);
                    let gone: Vec<bool> = files.iter().map(|file| !file.exists()).collect();
                    (done, gone)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for ((clip, picture), gone) in clips.iter().zip(&pictures).zip(gone) {
                    if gone {
                        let _ = std::fs::remove_file(picture);
                        this.cache.update(cx, |cache, cx| cache.forget(picture, cx));
                        this.pictures.remove(clip);
                        this.about.remove(clip);
                        this.selected.remove(clip);
                        let _ = favourites::set(this.library.root(), clip, false, cx);
                    }
                }
                this.problem = done
                    .err()
                    .map(|e| format!("Not every clip was deleted: {e}").into());
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// How tall the scrollbar's handle is and how far down it sits, with what it takes to
    /// turn a drag back into scrolling. `None` when everything fits.
    fn scrollbar(&self) -> Option<Scrollbar> {
        Scrollbar::new(
            self.list.viewport_bounds().size.height,
            -self.list.scroll_px_offset_for_scrollbar().y,
            self.list.max_offset_for_scrollbar().y,
        )
    }

    fn drag_scrollbar(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag();
            return;
        }
        let Some(offset) = self
            .scrollbar()
            .and_then(|bar| bar.dragged(drag, event.position.y))
        else {
            return;
        };
        self.list.set_offset_from_scrollbar(point(px(0.), -offset));
        cx.notify();
    }

    fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            self.list.scrollbar_drag_ended();
        }
    }

    /// The middle button going down over the clips, which moves them while it is held.
    fn start_autoscroll(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if self.drag.is_some() || self.scrollbar().is_none() {
            return;
        }
        self.autoscroll = Some(Autoscroll::new(event.position, Instant::now()));
        self.menu = None;
        cx.notify();
    }

    /// Moves the clips while the middle button is held, by the time since the last frame.
    /// That is scrolling by hand, which the list's scroll handler does not hear: the menu
    /// is closed here.
    fn autoscroll(&mut self, window: &mut Window) {
        let Some(held) = self.autoscroll.as_mut() else {
            return;
        };
        let offset = -self.list.scroll_px_offset_for_scrollbar().y;
        let most = self.list.max_offset_for_scrollbar().y;
        let Some(to) = held.frame(window, offset, most) else {
            self.autoscroll = None;
            return;
        };
        if to != offset {
            self.list.set_offset_from_scrollbar(point(px(0.), -to));
            self.menu = None;
        }
        window.request_animation_frame();
    }

    fn message(&self, title: &'static str, detail: String) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().text_lg().child(title))
            .child(div().text_sm().text_color(theme::muted()).child(detail))
            .into_any_element()
    }
}

/// Windows' icons for a filter, an order and a list that drops down.
const FILTER: &str = "\u{e71c}";
const SORT: &str = "\u{e8cb}";
const CHEVRON_DOWN: &str = "\u{e70d}";
/// A split-clip mark, on a clip that was cut down.
const TRIMMED: &[u8] = include_bytes!("../assets/trim.svg");

/// The side of the game's logo on the card of a session being recorded. The logo is made
/// 32 pixels a side, so this is sharp on a display scaled up by a third.
const LIVE_LOGO: f32 = 24.;
/// The side of the game's logo beside its name in a card's caption, matching the top bar.
const CARD_LOGO: f32 = 16.;

/// The game's name at the top of a card's caption, with its logo before it when there is
/// one.
fn card_game_title(name: SharedString, logo: Option<Arc<RenderImage>>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .when_some(logo, |line, logo| {
            line.child(
                img(logo)
                    .flex_none()
                    .size(px(CARD_LOGO))
                    .rounded(px(3.))
                    .relative()
                    .top(px(1.)),
            )
        })
        .child(
            div()
                .min_w_0()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .truncate()
                .child(name),
        )
}

/// The cards that are not clips, newest first: the session being recorded whole, then the
/// clips being saved, the newest asked for first. A clip being saved whose file is already
/// among `all` has its own card from then on.
fn live_cards<'a>(
    recording: Option<&Recording>,
    saving: impl Iterator<Item = &'a SavingClip>,
    all: &[ClipFile],
) -> Vec<LiveCard> {
    let listed: HashSet<&Path> = all.iter().map(|clip| clip.path.as_path()).collect();
    let saving = saving
        .filter(|clip| {
            clip.file
                .as_deref()
                .is_none_or(|file| !listed.contains(file))
        })
        .cloned()
        .map(LiveCard::Saving);
    recording
        .cloned()
        .map(LiveCard::Recording)
        .into_iter()
        .chain(saving)
        .collect()
}

/// A card that is not a clip. Where a clip's has its picture it has the game's logo and
/// name, and under them what is under way, on black fading down: into the accent for a
/// session being recorded, into grey for a clip being saved. It opens nothing, cannot be
/// selected or carried out, and has no menu: there is no clip yet.
fn live_card(card: &LiveCard, fallback_logo: Option<Arc<RenderImage>>) -> AnyElement {
    let (id, glow, logo, doing, caption): (ElementId, _, _, AnyElement, SharedString) = match card {
        LiveCard::Recording(recording) => (
            "recording".into(),
            theme::recording_glow(),
            recording.logo.clone().or(fallback_logo),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .size(px(8.))
                        .rounded_full()
                        .bg(theme::recording()),
                )
                .child("Recording in progress")
                .into_any_element(),
            format::how_to_stop(recording.stop).into(),
        ),
        LiveCard::Saving(clip) => (
            ("saving", clip.id as usize).into(),
            theme::saving_glow(),
            clip.logo.clone().or(fallback_logo),
            div().child("Saving clip...").into_any_element(),
            format!("{} clip", format::length(clip.length)).into(),
        ),
    };
    let name: SharedString = card.game().to_owned().into();
    let caption_logo = logo.clone();
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .rounded_lg()
        .overflow_hidden()
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .child(
            div()
                .relative()
                .w_full()
                .aspect_ratio(16. / 9.)
                .rounded_t(px(PICTURE_CORNER))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(gpui::black(), 0.),
                    linear_color_stop(glow, 1.),
                ))
                .child(
                    div()
                        .absolute()
                        .size_full()
                        .px_4()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .child(
                            div()
                                .max_w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when_some(logo, |line, logo| {
                                    line.child(
                                        img(logo).flex_none().size(px(LIVE_LOGO)).rounded(px(4.)),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(name.clone()),
                                ),
                        )
                        .child(div().text_sm().text_color(theme::muted()).child(doing)),
                ),
        )
        .child(
            div()
                .h(px(CAPTION))
                .px_3()
                .flex()
                .flex_col()
                .justify_center()
                .gap_1()
                .child(card_game_title(name, caption_logo))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .truncate()
                        .child(caption),
                ),
        )
        .into_any_element()
}

/// Where the card of a session being recorded for `game` goes among the clips shown, if
/// it is shown with them: not among another game's, nor among the favourites, which it
/// is not one of. So too a clip being saved.
fn live(game: &str, narrowed_to: Option<&str>, sort: Sort) -> Option<Live> {
    if narrowed_to.is_some_and(|only| only != game) || sort == Sort::Favourite {
        return None;
    }
    Some(if sort == Sort::Oldest {
        Live::Last
    } else {
        Live::First
    })
}

/// How wide the select circle is on a card, and the smaller one beside a heading, and the
/// gap between that one and the heading's words.
const CARD_CIRCLE: f32 = 22.;
const DAY_CIRCLE: f32 = 16.;
const DAY_CIRCLE_GAP: f32 = 8.;

/// How many of some clips are selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picked {
    None,
    Some,
    All,
}

fn picked(clips: &[ClipFile], selected: &HashSet<PathBuf>) -> Picked {
    // The usual case, asked of every day in view each time the clips are drawn.
    if selected.is_empty() {
        return Picked::None;
    }
    let count = clips
        .iter()
        .filter(|clip| selected.contains(&clip.path))
        .count();
    match count {
        0 => Picked::None,
        all if all == clips.len() => Picked::All,
        _ => Picked::Some,
    }
}

/// Where the run of clips from one to another sits among `clips`, both ends included,
/// whichever of the two comes first. `None` if either is not among them.
fn between(clips: &[ClipFile], one: &Path, other: &Path) -> Option<RangeInclusive<usize>> {
    let at = |path: &Path| clips.iter().position(|clip| clip.path == path);
    let (one, other) = (at(one)?, at(other)?);
    Some(one.min(other)..=one.max(other))
}

/// A clip the mouse is carrying out of the window: the card it was taken hold of by.
struct Carried(PathBuf);

/// The files that go when `clip` is carried out: every selected clip, in the order shown,
/// if it is one of them, and otherwise the clip alone.
fn carried(clips: &[ClipFile], selected: &HashSet<PathBuf>, clip: &Path) -> Vec<PathBuf> {
    if !selected.contains(clip) {
        return vec![clip.to_owned()];
    }
    clips
        .iter()
        .filter(|shown| selected.contains(&shown.path))
        .map(|shown| shown.path.clone())
        .collect()
}

/// The circle that selects a clip or a day's clips: `width` across, an outline in `rim`,
/// filled and ticked when `on`.
fn select_circle(id: impl Into<ElementId>, width: f32, on: bool, rim: Rgba) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(width))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if on { theme::accent() } else { rim })
        .when(on, |circle| {
            circle
                .bg(theme::accent())
                .child(icon(TICK).text_size(px(width / 2.)))
        })
        .cursor_pointer()
        .hover(|style| style.border_color(theme::accent()))
}

/// How big the star is on a card, and the square round it that takes its click. The font
/// draws the star well inside its square, so it is set larger than the select circle
/// (`CARD_CIRCLE`) to look as big.
const STAR_SIZE: f32 = 25.;
const STAR_BOX: f32 = 30.;

/// The star in the top right of a card's picture: outlined in white over a dark star of
/// its shape, so it shows on a light picture too, and gold under the mouse; filled in gold
/// on a favourite.
fn favourite_star(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(STAR_BOX))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(if on {
            theme::favourite()
        } else {
            theme::text()
        })
        .hover(|style| style.text_color(theme::favourite()))
        .child(
            div()
                .relative()
                .size(px(STAR_SIZE))
                .child(
                    icon(STAR_FILLED)
                        .absolute()
                        .top_0()
                        .left_0()
                        .text_size(px(STAR_SIZE))
                        .text_color(theme::badge()),
                )
                .child(
                    icon(if on { STAR_FILLED } else { STAR })
                        .absolute()
                        .top_0()
                        .left_0()
                        .text_size(px(STAR_SIZE)),
                ),
        )
}

/// The clips to show: one game's or every game's, in the order asked for. `all` is newest
/// first. `favourite` says which clips are favourites.
fn arranged(
    all: &[ClipFile],
    game: Option<&str>,
    sort: Sort,
    favourite: impl Fn(&Path) -> bool,
) -> Vec<ClipFile> {
    let mut clips: Vec<ClipFile> = all
        .iter()
        .filter(|clip| game.is_none_or(|game| clip.game == game))
        .filter(|clip| sort != Sort::Favourite || favourite(&clip.path))
        .cloned()
        .collect();
    match sort {
        Sort::Newest | Sort::Favourite => {}
        Sort::Oldest => clips.reverse(),
        // Clips of one size stay newest first.
        Sort::Largest => clips.sort_by_key(|clip| std::cmp::Reverse(clip.size)),
        Sort::Smallest => clips.sort_by_key(|clip| clip.size),
    }
    clips
}

/// Every game with a clip, each once, in the order of the alphabet.
fn games_in(all: &[ClipFile]) -> Vec<String> {
    let mut games: Vec<String> = Vec::new();
    for clip in all {
        if !games.contains(&clip.game) {
            games.push(clip.game.clone());
        }
    }
    games.sort_by_key(|game| game.to_lowercase());
    games
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        let columns = columns(width);
        let row_height = px(card_width(width, columns) * 9. / 16. + CAPTION + GAP + 2.);
        if columns != self.columns || row_height != self.row_height {
            let rearrange = columns != self.columns || self.row_height == px(0.);
            self.columns = columns;
            self.row_height = row_height;
            if rearrange {
                self.arrange();
            }
        }

        if !self.listed {
            return self.message("Looking for clips", String::new());
        }
        // With nothing but a session being recorded, its card is what there is to show.
        if self.all.is_empty() && self.live.is_none() {
            return self.message(
                "No clips yet",
                format!(
                    "Clips you save appear here. They are kept under {}.",
                    self.library.root().display()
                ),
            );
        }

        // Moved first, so the bar is drawn where the list is.
        self.autoscroll(window);
        let bar = self.scrollbar();
        let menu = self
            .menu
            .clone()
            .map(|(clip, at)| self.clip_menu(&clip, at, cx));
        let held = self.autoscroll.map(|_| {
            autoscroll_ending(cx.listener(|this, _, _, cx| {
                this.autoscroll = None;
                cx.notify();
            }))
        });
        // Favourite with none to show says so where the clips would be, under the toolbar
        // that goes back to the rest.
        let no_favourites = (self.sort == Sort::Favourite && self.clips.is_empty()).then(|| {
            self.message(
                "No favourites",
                "Click the star on a clip to add it here.".to_owned(),
            )
        });
        div()
            .image_cache(self.cache.clone())
            .id("gallery")
            .relative()
            .size_full()
            .pt_2()
            .flex()
            .flex_col()
            .children(menu)
            .children(held)
            .child(self.toolbar(cx))
            .when_some(self.problem.clone(), |gallery, problem| {
                gallery.child(toast(
                    problem,
                    cx.listener(|this, _, _, cx| {
                        this.problem = None;
                        cx.notify();
                    }),
                ))
            })
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.drag_scrollbar(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.end_drag()),
            )
            // The bar runs the height of the list alone, from its first heading down: the
            // toolbar over it does not scroll.
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.start_autoscroll(event, cx);
                        }),
                    )
                    .child(match no_favourites {
                        Some(message) => message,
                        None => list(
                            self.list.clone(),
                            cx.processor(|this, index: usize, _window, cx| this.row(index, cx)),
                        )
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .into_any_element(),
                    })
                    .when_some(bar, |area, bar| {
                        let offset = bar.offset;
                        area.child(bar.draw(cx.listener(
                            move |this, event: &MouseDownEvent, _, cx| {
                                this.drag = Some(ScrollDrag {
                                    from: event.position.y,
                                    offset,
                                });
                                this.list.scrollbar_drag_started();
                                cx.stop_propagation();
                            },
                        )))
                    }),
            )
            .into_any_element()
    }
}

/// How many cards fit side by side in a window this wide.
fn columns(width: f32) -> usize {
    (((width - 2. * EDGE + GAP) / (NARROWEST_CARD + GAP)).floor() as usize).max(1)
}

fn card_width(width: f32, columns: usize) -> f32 {
    ((width - 2. * EDGE - GAP * (columns as f32 - 1.)) / columns as f32).max(0.)
}

/// Groups clips, already in order of time, by the local day they were saved. The card of
/// a session being recorded goes under today's heading, which is there for it even on a
/// day with no clip yet.
fn days(clips: &[ClipFile], today: Date, live: Option<Live>) -> Vec<Day> {
    let mut days: Vec<(Date, usize)> = Vec::new();
    for clip in clips {
        let day = format::day_of(clip.saved);
        match days.last_mut() {
            Some((last, count)) if *last == day => *count += 1,
            _ => days.push((day, 1)),
        }
    }
    match live {
        Some(Live::First) if days.first().is_none_or(|(day, _)| *day != today) => {
            days.insert(0, (today, 0));
        }
        Some(Live::Last) if days.last().is_none_or(|(day, _)| *day != today) => {
            days.push((today, 0));
        }
        _ => {}
    }
    let mut first = 0;
    days.into_iter()
        .map(|(day, clips)| {
            let day = Day {
                label: format::day(day, today).into(),
                first,
                clips,
            };
            first += clips;
            day
        })
        .collect()
}

/// The rows of the gallery for days holding this many clips each: a heading, then that
/// day's clips `columns` to a row. The `cards` that are not clips take places among them,
/// one after another: the first of the first day's, or those after the last day's last.
fn rows(days: &[usize], columns: usize, live: Option<Live>, cards: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let mut rows = Vec::new();
    let mut first = 0;
    for (day, &clips) in days.iter().enumerate() {
        rows.push(Row::Day(day));
        // Which of the day's places are those cards', if any are.
        let theirs = match live {
            Some(Live::First) if day == 0 => 0..cards,
            Some(Live::Last) if day + 1 == days.len() => clips..clips + cards,
            _ => 0..0,
        };
        let places = clips + theirs.len();
        let mut place = 0;
        while place < places {
            let next = (place + columns).min(places);
            // The cards in these places, counted from the first of them.
            let (start, end) = (place.max(theirs.start), next.min(theirs.end));
            let here = if start < end {
                start - theirs.start..end - theirs.start
            } else {
                0..0
            };
            // The clips in the rest, counted from the day's first clip, which the cards
            // before these places push on by as many places.
            let pushed = place.min(theirs.end).saturating_sub(theirs.start);
            let from = first + place - pushed;
            let shown = from..from + (next - place) - here.len();
            rows.push(match live {
                Some(live) if !here.is_empty() => Row::Live(shown, live, here),
                _ => Row::Clips(shown),
            });
            place = next;
        }
        first += clips;
    }
    rows
}

/// Keeps the most recently shown pictures decoded and lets go of the rest, so a library
/// of thousands of clips costs no more memory than a screenful.
struct PictureCache {
    most: usize,
    /// Most recently used first.
    order: VecDeque<u64>,
    pictures: HashMap<u64, ImageCacheItem>,
}

impl PictureCache {
    fn new(most: usize, cx: &mut Context<Self>) -> Self {
        cx.on_release(|cache, cx| {
            for (_, picture) in std::mem::take(&mut cache.pictures) {
                if let Some(Ok(image)) = picture.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        Self {
            most,
            order: VecDeque::with_capacity(most),
            pictures: HashMap::with_capacity(most),
        }
    }

    /// Lets go of the picture read from the file at `picture`, here and in GPUI's own
    /// store, so the file is read again the next time it is shown.
    fn forget(&mut self, picture: &Path, cx: &mut Context<Self>) {
        let resource = Resource::Path(picture.into());
        let key = hash(&resource);
        self.order.retain(|kept| *kept != key);
        if let Some(Some(Ok(image))) = self.pictures.remove(&key).map(|old| old.get()) {
            cx.drop_image(image, None);
        }
        ImageSource::Resource(resource).remove_asset(cx);
    }

    /// Lets go of every picture's copy on the GPU and keeps the pictures: each is drawn
    /// again from memory the next time it is shown, which puts it back on the GPU.
    fn rest(&self, cx: &mut Context<Self>) {
        for picture in self.pictures.values() {
            if let Some(Ok(image)) = picture.get() {
                cx.drop_image(image, None);
            }
        }
    }

    /// The picture read from the file at `picture`, if it is kept here and read.
    fn read(&self, picture: &Path) -> Option<Arc<RenderImage>> {
        let key = hash(&Resource::Path(picture.into()));
        self.pictures.get(&key)?.get()?.ok()
    }
}

impl ImageCache for PictureCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(resource);
        if let Some(picture) = self.pictures.get(&key) {
            if let Some(at) = self.order.iter().position(|kept| *kept == key) {
                self.order.remove(at);
            }
            self.order.push_front(key);
            return picture.use_image(window);
        }
        while self.order.len() >= self.most {
            let Some(oldest) = self.order.pop_back() else {
                break;
            };
            if let Some(Some(Ok(image))) = self.pictures.remove(&oldest).map(|old| old.get()) {
                cx.drop_image(image, Some(window));
            }
        }
        let picture = ImageCacheItem::new(resource, cx);
        let shown = picture.use_image(window);
        self.pictures.insert(key, picture);
        self.order.push_front(key);
        shown
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_wider_window_fits_more_cards() {
        assert_eq!(columns(300.), 1);
        assert_eq!(columns(700.), 2);
        assert_eq!(columns(1280.), 4);
        assert_eq!(columns(2560.), 8);
    }

    #[test]
    fn a_day_knows_whether_none_some_or_all_of_it_is_selected() {
        let clip = |name: &str| ClipFile {
            path: PathBuf::from(name),
            game: "Game".to_owned(),
            size: 1,
            saved: SystemTime::UNIX_EPOCH,
        };
        let day = [clip("a.mp4"), clip("b.mp4")];
        let selected = |names: &[&str]| names.iter().map(PathBuf::from).collect::<HashSet<_>>();
        assert_eq!(picked(&day, &selected(&[])), Picked::None);
        assert_eq!(picked(&day, &selected(&["elsewhere.mp4"])), Picked::None);
        assert_eq!(picked(&day, &selected(&["b.mp4"])), Picked::Some);
        assert_eq!(picked(&day, &selected(&["a.mp4", "b.mp4"])), Picked::All);
        assert_eq!(picked(&[], &selected(&["a.mp4"])), Picked::None);
    }

    #[test]
    fn a_run_of_clips_holds_both_ends_whichever_comes_first() {
        let clips: Vec<ClipFile> = ["a.mp4", "b.mp4", "c.mp4", "d.mp4"]
            .into_iter()
            .map(|name| ClipFile {
                path: PathBuf::from(name),
                game: "Game".to_owned(),
                size: 1,
                saved: SystemTime::UNIX_EPOCH,
            })
            .collect();
        let run = |one: &str, other: &str| between(&clips, Path::new(one), Path::new(other));
        assert_eq!(run("b.mp4", "d.mp4"), Some(1..=3));
        assert_eq!(run("d.mp4", "b.mp4"), Some(1..=3));
        assert_eq!(run("a.mp4", "d.mp4"), Some(0..=3));
        assert_eq!(run("c.mp4", "c.mp4"), Some(2..=2));
        assert_eq!(run("elsewhere.mp4", "c.mp4"), None);
        assert_eq!(run("c.mp4", "elsewhere.mp4"), None);
        assert_eq!(between(&[], Path::new("a.mp4"), Path::new("a.mp4")), None);
    }

    #[test]
    fn a_selected_clip_carries_the_selection_and_any_other_goes_alone() {
        let clips: Vec<ClipFile> = ["a.mp4", "b.mp4", "c.mp4", "d.mp4"]
            .into_iter()
            .map(|name| ClipFile {
                path: PathBuf::from(name),
                game: "Game".to_owned(),
                size: 1,
                saved: SystemTime::UNIX_EPOCH,
            })
            .collect();
        let selected: HashSet<PathBuf> = ["d.mp4", "b.mp4"].iter().map(PathBuf::from).collect();
        let goes = |clip: &str| carried(&clips, &selected, Path::new(clip));
        let files = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        // The order is the one on screen, whichever card the mouse took.
        assert_eq!(goes("d.mp4"), files(&["b.mp4", "d.mp4"]));
        assert_eq!(goes("b.mp4"), files(&["b.mp4", "d.mp4"]));
        assert_eq!(goes("a.mp4"), files(&["a.mp4"]));
        assert_eq!(
            carried(&clips, &HashSet::new(), Path::new("c.mp4")),
            files(&["c.mp4"])
        );
    }

    #[test]
    fn cards_and_gaps_fill_the_width() {
        let width = 1280.;
        let across = columns(width);
        let card = card_width(width, across);
        assert!(card >= NARROWEST_CARD);
        let used = card * across as f32 + GAP * (across as f32 - 1.) + 2. * EDGE;
        assert!((used - width).abs() < 0.01);
    }

    #[test]
    fn each_day_gets_a_heading_and_full_rows() {
        assert_eq!(
            rows(&[5, 1], 2, None, 0),
            vec![
                Row::Day(0),
                Row::Clips(0..2),
                Row::Clips(2..4),
                Row::Clips(4..5),
                Row::Day(1),
                Row::Clips(5..6),
            ]
        );
        assert_eq!(rows(&[], 4, None, 0), vec![]);
        assert_eq!(
            rows(&[2], 0, None, 0),
            vec![Row::Day(0), Row::Clips(0..1), Row::Clips(1..2)]
        );
    }

    #[test]
    fn the_card_of_a_session_being_recorded_takes_a_place_among_the_clips() {
        // Before the first day's clips, each of which moves one place on.
        assert_eq!(
            rows(&[5, 1], 2, Some(Live::First), 1),
            vec![
                Row::Day(0),
                Row::Live(0..1, Live::First, 0..1),
                Row::Clips(1..3),
                Row::Clips(3..5),
                Row::Day(1),
                Row::Clips(5..6),
            ]
        );
        // After the last day's: in its last row if there is room, in a row of its own if
        // not.
        assert_eq!(
            rows(&[2, 3], 2, Some(Live::Last), 1),
            vec![
                Row::Day(0),
                Row::Clips(0..2),
                Row::Day(1),
                Row::Clips(2..4),
                Row::Live(4..5, Live::Last, 0..1),
            ]
        );
        assert_eq!(
            rows(&[2], 2, Some(Live::Last), 1),
            vec![
                Row::Day(0),
                Row::Clips(0..2),
                Row::Live(2..2, Live::Last, 0..1)
            ]
        );
        // Alone under a heading with no clips, and alone in every row of a narrow window.
        assert_eq!(
            rows(&[0, 3], 3, Some(Live::First), 1),
            vec![
                Row::Day(0),
                Row::Live(0..0, Live::First, 0..1),
                Row::Day(1),
                Row::Clips(0..3)
            ]
        );
        assert_eq!(
            rows(&[2], 1, Some(Live::First), 1),
            vec![
                Row::Day(0),
                Row::Live(0..0, Live::First, 0..1),
                Row::Clips(0..1),
                Row::Clips(1..2)
            ]
        );
    }

    #[test]
    fn clips_being_saved_take_places_one_after_another() {
        // The recording's card and two clips being saved, before the first day's clips,
        // across rows.
        assert_eq!(
            rows(&[4, 1], 2, Some(Live::First), 3),
            vec![
                Row::Day(0),
                Row::Live(0..0, Live::First, 0..2),
                Row::Live(0..1, Live::First, 2..3),
                Row::Clips(1..3),
                Row::Clips(3..4),
                Row::Day(1),
                Row::Clips(4..5),
            ]
        );
        // After the last day's, the first in its last row and the rest in one of their own.
        assert_eq!(
            rows(&[3], 2, Some(Live::Last), 2),
            vec![
                Row::Day(0),
                Row::Clips(0..2),
                Row::Live(2..3, Live::Last, 0..1),
                Row::Live(3..3, Live::Last, 1..2),
            ]
        );
        // Every clip and every card is still in exactly one row, whatever the width.
        for columns in 1..6 {
            for cards in 0..4 {
                for live in [None, Some(Live::First), Some(Live::Last)] {
                    let (mut shown, mut others) = (Vec::new(), Vec::new());
                    for row in rows(&[4, 0, 7], columns, live, cards) {
                        match row {
                            Row::Clips(clips) => shown.extend(clips),
                            Row::Live(clips, _, cards) => {
                                shown.extend(clips);
                                others.extend(cards);
                            }
                            Row::Day(_) => {}
                        }
                    }
                    let says = format!("{columns} {cards} {live:?}");
                    assert_eq!(shown, (0..11).collect::<Vec<_>>(), "{says}");
                    let cards = if live.is_some() { cards } else { 0 };
                    assert_eq!(others, (0..cards).collect::<Vec<_>>(), "{says}");
                }
            }
        }
    }

    fn saving(id: u64, file: Option<&str>) -> SavingClip {
        SavingClip {
            id,
            game: "Alpha".to_owned(),
            length: Duration::from_secs(30),
            file: file.map(PathBuf::from),
            logo: None,
        }
    }

    #[test]
    fn a_clip_being_saved_has_a_card_until_its_file_is_listed() {
        let ids = |cards: &[LiveCard]| -> Vec<Option<u64>> {
            cards
                .iter()
                .map(|card| match card {
                    LiveCard::Saving(clip) => Some(clip.id),
                    LiveCard::Recording(_) => None,
                })
                .collect()
        };
        let recording = Recording {
            game: "Alpha".to_owned(),
            logo: None,
            stop: None,
        };
        let saving = [
            saving(2, None),
            saving(1, Some(r"D:\Echo\Clips\Alpha\Alpha 1.mp4")),
        ];
        // The recording's card first, then the clips being saved as given, newest first.
        assert_eq!(
            ids(&live_cards(Some(&recording), saving.iter(), &[])),
            [None, Some(2), Some(1)]
        );
        // Its file listed, a clip's own card stands for it.
        let listed = [ClipFile {
            path: PathBuf::from(r"D:\Echo\Clips\Alpha\Alpha 1.mp4"),
            game: "Alpha".to_owned(),
            size: 1,
            saved: SystemTime::now(),
        }];
        assert_eq!(ids(&live_cards(None, saving.iter(), &listed)), [Some(2)]);
    }

    #[test]
    fn the_card_goes_with_the_newest_clips_and_not_among_another_games() {
        assert_eq!(live("Alpha", None, Sort::Newest), Some(Live::First));
        assert_eq!(live("Alpha", None, Sort::Largest), Some(Live::First));
        assert_eq!(live("Alpha", None, Sort::Oldest), Some(Live::Last));
        assert_eq!(
            live("Alpha", Some("Alpha"), Sort::Newest),
            Some(Live::First)
        );
        assert_eq!(live("Alpha", Some("Beta"), Sort::Newest), None);
        assert_eq!(live("Alpha", None, Sort::Favourite), None);
    }

    #[test]
    fn todays_heading_is_there_for_a_session_being_recorded() {
        let today = format::day_of(SystemTime::now());
        let old = ClipFile {
            path: PathBuf::from("old.mp4"),
            game: "Alpha".to_owned(),
            size: 1,
            saved: SystemTime::now() - Duration::from_secs(40 * 86_400),
        };
        let named = |days: &[Day]| -> Vec<(String, usize, usize)> {
            days.iter()
                .map(|day| (day.label.to_string(), day.first, day.clips))
                .collect()
        };
        // With no clip at all, and with none today: before the others, or after them.
        assert_eq!(
            named(&days(&[], today, Some(Live::First))),
            [("Today".to_owned(), 0, 0)]
        );
        let clips = [old];
        let first = named(&days(&clips, today, Some(Live::First)));
        assert_eq!(first.len(), 2);
        assert_eq!(first[0], ("Today".to_owned(), 0, 0));
        assert_eq!((first[1].1, first[1].2), (0, 1));
        let last = named(&days(&clips, today, Some(Live::Last)));
        assert_eq!(last.len(), 2);
        assert_eq!(last[1], ("Today".to_owned(), 1, 0));
        // Nothing is added without one.
        assert_eq!(days(&clips, today, None).len(), 1);
    }

    #[test]
    fn clips_group_by_day() {
        let at = |seconds_ago: u64, game: &str| ClipFile {
            path: PathBuf::from(format!("{game}{seconds_ago}.mp4")),
            game: game.to_owned(),
            size: 1,
            saved: SystemTime::now() - Duration::from_secs(seconds_ago),
        };
        let today = format::day_of(SystemTime::now());
        let clips = [
            at(0, "Alpha"),
            at(1, "Beta"),
            at(2, "Alpha"),
            at(40 * 86_400, "Gamma"),
        ];
        let days = days(&clips, today, None);
        // The first three may straddle midnight; together they are still three clips.
        assert_eq!(days.iter().map(|day| day.clips).sum::<usize>(), 4);
        assert_eq!(days.last().unwrap().clips, 1);
        assert_eq!(days.last().unwrap().first, 3);
        if days.len() == 2 {
            assert_eq!(days[0].label.as_ref(), "Today");
            assert_eq!((days[0].first, days[0].clips), (0, 3));
        }
    }

    #[test]
    fn clips_are_narrowed_to_a_game_and_put_in_order() {
        let clip = |name: &str, game: &str, size: u64, seconds_ago: u64| ClipFile {
            path: PathBuf::from(name),
            game: game.to_owned(),
            size,
            saved: SystemTime::now() - Duration::from_secs(seconds_ago),
        };
        // Newest first, as the library lists them.
        let all = [
            clip("a", "Wardogs", 30, 1),
            clip("b", "Battlefield 6", 10, 2),
            clip("c", "Wardogs", 20, 3),
            clip("d", "apex", 30, 4),
        ];
        let in_order = |game, sort, favourites: &str| -> String {
            arranged(&all, game, sort, |clip| {
                favourites.contains(clip.to_string_lossy().as_ref())
            })
            .iter()
            .map(|clip| clip.path.to_string_lossy().into_owned())
            .collect()
        };
        let names = |game, sort| in_order(game, sort, "");
        assert_eq!(names(None, Sort::Newest), "abcd");
        assert_eq!(names(None, Sort::Oldest), "dcba");
        assert_eq!(names(None, Sort::Largest), "adcb");
        assert_eq!(names(None, Sort::Smallest), "bcad");
        assert_eq!(names(Some("Wardogs"), Sort::Oldest), "ca");
        assert_eq!(names(Some("Nothing"), Sort::Newest), "");
        // The favourites alone, newest first.
        assert_eq!(in_order(None, Sort::Favourite, "db"), "bd");
        assert_eq!(in_order(None, Sort::Favourite, ""), "");
        assert_eq!(in_order(None, Sort::Favourite, "abcd"), "abcd");
        assert_eq!(in_order(Some("Wardogs"), Sort::Favourite, "cb"), "c");
        // Only that order goes by them.
        assert_eq!(in_order(None, Sort::Newest, "db"), "abcd");
        assert_eq!(games_in(&all), ["apex", "Battlefield 6", "Wardogs"]);
    }
}
