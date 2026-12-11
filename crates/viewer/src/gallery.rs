//! The clip gallery: every clip in the library as a card, newest first, under a heading
//! for each day. Only the rows on screen are built, and only their pictures are loaded.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, ImageCache, ImageCacheError, ImageCacheItem,
    ListAlignment, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels,
    Point, RenderImage, Resource, SharedString, Stateful, Task, Window, anchored, deferred, div,
    hash, img, list, point, prelude::*, px,
};
use jiff::civil::Date;
use replay_core::library::{ClipFile, Library};

use crate::thumbnails::{Done, Job, Thumbnails};
use crate::widgets::icon;
use crate::{files, format, theme};

/// Space around the grid and between cards.
const EDGE: f32 = 24.;
const GAP: f32 = 16.;
/// A card is never narrower than this; the window's width decides how many fit in a row.
const NARROWEST_CARD: f32 = 280.;
/// Height of a card below its picture.
const CAPTION: f32 = 62.;
const HEADING: f32 = 44.;
/// Decoded pictures kept ready. Each is about half a megabyte.
const PICTURES_KEPT: usize = 96;
/// Rows built beyond the edges of the window, so scrolling does not show them appearing.
const OVERDRAW: f32 = 400.;
/// Clip lengths are read this many files at a time, so the first show up at once.
const LENGTHS_AT_A_TIME: usize = 48;

pub struct Gallery {
    library: Library,
    clips: Vec<ClipFile>,
    days: Vec<Day>,
    today: Date,
    rows: Vec<Row>,
    columns: usize,
    row_height: Pixels,
    list: ListState,
    /// False until the library has been read once.
    listed: bool,
    pictures: HashMap<PathBuf, Picture>,
    lengths: HashMap<PathBuf, Option<Duration>>,
    thumbnails: Thumbnails,
    cache: Entity<PictureCache>,
    drag: Option<Drag>,
    /// The clip whose menu is open, and where on the window the menu's corner is.
    menu: Option<(PathBuf, Point<Pixels>)>,
    /// Why the last thing asked of a clip's menu did not happen.
    problem: Option<SharedString>,
    reading_lengths: Option<Task<()>>,
    _pictures_made: Task<()>,
}

struct Day {
    label: SharedString,
    clips: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    /// The heading for the day at this index.
    Day(usize),
    /// The clips at these indexes, side by side.
    Clips(Range<usize>),
}

enum Picture {
    /// Asked for; not made yet.
    Waiting,
    Ready(PathBuf),
    /// The clip would not give up a picture. Not asked for again.
    Missing,
}

/// The scrollbar being dragged: where the mouse went down and how far the list was
/// scrolled then.
#[derive(Clone, Copy)]
struct Drag {
    from: Pixels,
    offset: Pixels,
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
        let mut gallery = Self {
            library,
            clips: Vec::new(),
            days: Vec::new(),
            today: format::day_of(SystemTime::now()),
            rows: Vec::new(),
            columns: 1,
            row_height: px(0.),
            list: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            listed: false,
            pictures: HashMap::new(),
            lengths: HashMap::new(),
            thumbnails: Thumbnails::start(made),
            cache: cx.new(|cx| PictureCache::new(PICTURES_KEPT, cx)),
            drag: None,
            menu: None,
            problem: None,
            reading_lengths: None,
            _pictures_made: pictures,
        };
        gallery.refresh(cx);
        gallery
    }

    /// Shows a different library from now on.
    pub fn set_library(&mut self, library: Library, cx: &mut Context<Self>) {
        if library != self.library {
            self.library = library;
            self.pictures.clear();
            self.listed = false;
            self.refresh(cx);
        }
    }

    /// Reads the library's folders again, off the main thread, and shows what changed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let library = self.library.clone();
        cx.spawn(async move |this, cx| {
            let reading = library.clone();
            let clips = cx.background_spawn(async move { reading.clips() }).await;
            let _ = this.update(cx, |this, cx| {
                // The answer to a question about a library since replaced is dropped.
                if this.library == library {
                    this.show(clips, cx);
                }
            });
        })
        .detach();
    }

    fn show(&mut self, clips: Vec<ClipFile>, cx: &mut Context<Self>) {
        let today = format::day_of(SystemTime::now());
        if self.listed && clips == self.clips && today == self.today {
            return;
        }
        if !self.listed
            && crate::shown("menu")
            && let Some(first) = clips.first()
        {
            self.menu = Some((first.path.clone(), point(px(300.), px(330.))));
        }
        self.listed = true;
        self.today = today;
        self.days = days(&clips, today);
        // A menu for a clip that has gone is closed.
        if let Some((clip, _)) = &self.menu
            && !clips.iter().any(|listed| listed.path == *clip)
        {
            self.menu = None;
        }
        self.clips = clips;
        self.arrange();
        self.read_lengths(cx);
        cx.notify();
    }

    /// Lays the clips out in rows again, for a new list of clips or a new width.
    fn arrange(&mut self) {
        let counts: Vec<usize> = self.days.iter().map(|day| day.clips).collect();
        self.rows = rows(&counts, self.columns);
        // A height to assume for rows not built yet, so the scrollbar is the right size
        // from the start without building every row.
        self.list
            .reset_with_uniform_height(self.rows.len(), self.row_height);
    }

    /// Reads how long each clip runs, for the clips not read yet.
    fn read_lengths(&mut self, cx: &mut Context<Self>) {
        let unread: Vec<PathBuf> = self
            .clips
            .iter()
            .filter(|clip| !self.lengths.contains_key(&clip.path))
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
                                let length = replay_core::mp4::duration(&clip);
                                (clip, length)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let kept = this.update(cx, |this, cx| {
                    this.lengths.extend(read);
                    cx.notify();
                });
                if kept.is_err() {
                    break;
                }
            }
        }));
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
            Some(Row::Day(day)) => self.heading(day).into_any_element(),
            Some(Row::Clips(clips)) => {
                let spare = self.columns.saturating_sub(clips.len());
                let cards: Vec<AnyElement> = clips.map(|clip| self.card(clip, cx)).collect();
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
            None => div().into_any_element(),
        }
    }

    fn heading(&self, day: usize) -> impl IntoElement + use<> {
        let day = &self.days[day];
        div()
            .w_full()
            .h(px(HEADING))
            .px(px(EDGE))
            .flex()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(day.label.clone()),
            )
    }

    fn card(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let clip = self.clips[index].clone();
        let picture = self.picture(&clip.path);
        let no_picture = matches!(self.pictures.get(&clip.path), Some(Picture::Missing));
        let length = self.lengths.get(&clip.path).copied().flatten();
        let age = SystemTime::now()
            .duration_since(clip.saved)
            .unwrap_or_default();
        let path = clip.path.clone();
        let for_menu = clip.path.clone();
        let for_button = clip.path.clone();
        let menu_open = self
            .menu
            .as_ref()
            .is_some_and(|(open, _)| *open == clip.path);

        div()
            .id(("clip", index))
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(if menu_open {
                theme::accent()
            } else {
                theme::border()
            })
            .bg(theme::panel())
            .cursor_pointer()
            .hover(|style| style.border_color(theme::accent()))
            .on_click(cx.listener(move |_, _, _, cx| cx.open_with_system(&path)))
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
                                .object_fit(ObjectFit::Cover),
                        )
                    })
                    .when_some(length, |frame, length| {
                        frame.child(
                            div()
                                .absolute()
                                .right_2()
                                .bottom_2()
                                .px_1p5()
                                .rounded_sm()
                                .bg(theme::badge())
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format::length(length)),
                        )
                    }),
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
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(clip.game.clone()),
                            )
                            .child(div().text_xs().text_color(theme::muted()).truncate().child(
                                format!("{} \u{b7} {}", format::size(clip.size), format::age(age)),
                            )),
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
                            // Three dots, one over another.
                            .child(
                                div().flex().flex_col().gap(px(3.)).children(
                                    (0..3).map(|_| {
                                        div().size(px(3.)).rounded_full().bg(theme::muted())
                                    }),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The menu for one clip, with its corner at `at`.
    fn clip_menu(&self, clip: &Path, at: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let to_show = clip.to_owned();
        let to_delete = clip.to_owned();
        deferred(
            anchored().position(at).snap_to_window().child(
                div()
                    .id("clip-menu")
                    .occlude()
                    .w(px(210.))
                    .p_1()
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::raised())
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    // Compress is here for when it is built; for now it only closes the menu.
                    .child(
                        menu_item("compress", COMPRESS, "Compress").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.menu = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(menu_item("show", FOLDER, "Open File Location").on_click(
                        cx.listener(move |this, _, _, cx| this.show_in_folder(to_show.clone(), cx)),
                    ))
                    .child(dangerous_menu_item("delete", DELETE, "Delete").on_click(
                        cx.listener(move |this, _, _, cx| this.delete(to_delete.clone(), cx)),
                    )),
            ),
        )
        .with_priority(1)
        .into_any_element()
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
                        this.pictures.remove(&clip);
                        this.lengths.remove(&clip);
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

    /// How tall the scrollbar's handle is and how far down it sits, with what it takes to
    /// turn a drag back into scrolling. `None` when everything fits.
    fn scrollbar(&self) -> Option<Scrollbar> {
        let view = self.list.viewport_bounds().size.height;
        let most = self.list.max_offset_for_scrollbar().y;
        if view <= px(0.) || most <= px(0.) {
            return None;
        }
        let handle = (view * (view / (view + most))).max(px(36.));
        let offset = -self.list.scroll_px_offset_for_scrollbar().y;
        let travel = view - handle;
        Some(Scrollbar {
            handle,
            top: travel * (offset / most).clamp(0., 1.),
            offset,
            most,
            travel,
        })
    }

    fn drag_scrollbar(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag();
            return;
        }
        let Some(bar) = self.scrollbar() else {
            return;
        };
        if bar.travel <= px(0.) {
            return;
        }
        let moved = (event.position.y - drag.from) * (bar.most / bar.travel);
        let offset = (drag.offset + moved).max(px(0.)).min(bar.most);
        self.list.set_offset_from_scrollbar(point(px(0.), -offset));
        cx.notify();
    }

    fn end_drag(&mut self) {
        if self.drag.take().is_some() {
            self.list.scrollbar_drag_ended();
        }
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

/// Windows' icons for a zipped folder, a folder and a bin.
const COMPRESS: &str = "\u{f012}";
const FOLDER: &str = "\u{e838}";
const DELETE: &str = "\u{e74d}";

/// One line of a clip's menu.
fn menu_item(id: &'static str, glyph: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(32.))
        .px_2()
        .flex()
        .items_center()
        .gap_3()
        .rounded_sm()
        .text_sm()
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .child(icon(glyph).text_size(px(14.)).text_color(theme::muted()))
        .child(label)
}

/// A line of a clip's menu that destroys something: red, icon and words.
fn dangerous_menu_item(
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(32.))
        .px_2()
        .flex()
        .items_center()
        .gap_3()
        .rounded_sm()
        .text_sm()
        .text_color(theme::problem())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .child(icon(glyph).text_size(px(14.)))
        .child(label)
}

struct Scrollbar {
    handle: Pixels,
    top: Pixels,
    /// How far the list is scrolled.
    offset: Pixels,
    /// How far it can be.
    most: Pixels,
    /// How far the handle can move.
    travel: Pixels,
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
        if self.clips.is_empty() {
            return self.message(
                "No clips yet",
                format!(
                    "Clips you save appear here. They are kept under {}.",
                    self.library.root().display()
                ),
            );
        }

        let bar = self.scrollbar();
        let menu = self
            .menu
            .clone()
            .map(|(clip, at)| self.clip_menu(&clip, at, cx));
        div()
            .image_cache(self.cache.clone())
            .id("gallery")
            .relative()
            .size_full()
            .pt_2()
            .flex()
            .flex_col()
            .children(menu)
            .when_some(self.problem.clone(), |gallery, problem| {
                gallery.child(
                    div()
                        .flex_none()
                        .px(px(EDGE))
                        .pb_2()
                        .text_sm()
                        .text_color(theme::problem())
                        .child(problem),
                )
            })
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.drag_scrollbar(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.end_drag()),
            )
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, index: usize, _window, cx| this.row(index, cx)),
                )
                .flex_1()
                .min_h_0()
                .w_full(),
            )
            .when_some(bar, |gallery, bar| {
                let offset = bar.offset;
                gallery.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .w(px(14.))
                        .child(
                            div()
                                .id("scrollbar")
                                .absolute()
                                .top(bar.top)
                                .right(px(4.))
                                .w(px(6.))
                                .h(bar.handle)
                                .rounded_full()
                                .bg(theme::hover())
                                .hover(|style| style.bg(theme::faint()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        this.drag = Some(Drag {
                                            from: event.position.y,
                                            offset,
                                        });
                                        this.list.scrollbar_drag_started();
                                        cx.stop_propagation();
                                    }),
                                ),
                        ),
                )
            })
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

/// Groups clips, already newest first, by the local day they were saved.
fn days(clips: &[ClipFile], today: Date) -> Vec<Day> {
    let mut days: Vec<(Date, usize)> = Vec::new();
    for clip in clips {
        let day = format::day_of(clip.saved);
        match days.last_mut() {
            Some((last, count)) if *last == day => *count += 1,
            _ => days.push((day, 1)),
        }
    }
    days.into_iter()
        .map(|(day, clips)| Day {
            label: format::day(day, today).into(),
            clips,
        })
        .collect()
}

/// The rows of the gallery for days holding this many clips each: a heading, then that
/// day's clips `columns` to a row.
fn rows(days: &[usize], columns: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let mut rows = Vec::new();
    let mut first = 0;
    for (day, &clips) in days.iter().enumerate() {
        rows.push(Row::Day(day));
        let end = first + clips;
        while first < end {
            let next = (first + columns).min(end);
            rows.push(Row::Clips(first..next));
            first = next;
        }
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
    use super::*;

    #[test]
    fn a_wider_window_fits_more_cards() {
        assert_eq!(columns(300.), 1);
        assert_eq!(columns(700.), 2);
        assert_eq!(columns(1280.), 4);
        assert_eq!(columns(2560.), 8);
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
            rows(&[5, 1], 2),
            vec![
                Row::Day(0),
                Row::Clips(0..2),
                Row::Clips(2..4),
                Row::Clips(4..5),
                Row::Day(1),
                Row::Clips(5..6),
            ]
        );
        assert_eq!(rows(&[], 4), vec![]);
        assert_eq!(
            rows(&[2], 0),
            vec![Row::Day(0), Row::Clips(0..1), Row::Clips(1..2)]
        );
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
        let days = days(&clips, today);
        // The first three may straddle midnight; together they are still three clips.
        assert_eq!(days.iter().map(|day| day.clips).sum::<usize>(), 4);
        assert_eq!(days.last().unwrap().clips, 1);
        if days.len() == 2 {
            assert_eq!(days[0].label.as_ref(), "Today");
            assert_eq!(days[0].clips, 3);
        }
    }
}
