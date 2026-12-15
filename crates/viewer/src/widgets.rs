//! The few controls the window needs, as plain styled boxes. Each returns the element for
//! the caller to hang a click on.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, DispatchPhase, Div, ElementId, FontWeight, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollHandle, SharedString, Stateful,
    Window, canvas, deferred, div, prelude::*, px, relative,
};

use crate::cursor::{self, Heading};
use crate::theme;

/// The words a control with only an icon shows while the pointer is over it, drawn by
/// the control itself, centred under it. ⚠️ Not GPUI's `.tooltip()`: that one is placed at
/// the pointer, down and to its right, wherever it came in.
pub fn tip_box(words: impl Into<SharedString>) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .bg(theme::raised())
        .text_xs()
        .text_color(theme::text())
        .whitespace_nowrap()
        .child(words.into())
}

/// The air between a box's edge and what is in it.
const BOX_AIR: f32 = 20.;
/// The air over a box's title. ⚠️ Less than at the sides: a line of words has air of its
/// own over its capitals (9 px in the title's), which nothing at the sides has, so the
/// same padding all round leaves the words further from the top than from the left.
const BOX_AIR_OVER: f32 = 11.;
/// How much smaller the air over a box's title is than the air at its sides, for what sits
/// in the title's line and fills it, to be moved out towards the edge by.
pub const BOX_AIR_LESS: f32 = BOX_AIR - BOX_AIR_OVER;

/// A box over the window, `width` wide: its edge, its colour and the air round what is in
/// it, which goes one under another, the title (`box_title`) first.
pub fn box_frame(width: f32) -> Div {
    div()
        .w(px(width))
        .px(px(BOX_AIR))
        .pb(px(BOX_AIR))
        .pt(px(BOX_AIR_OVER))
        .flex()
        .flex_col()
        .gap_4()
        .rounded_lg()
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .shadow_lg()
}

/// The title of a box over the window, the same in every box: larger than its lines.
pub fn box_title(words: impl Into<SharedString>) -> Div {
    div()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(words.into())
}

/// A button. `strong` is the one the screen wants pressed.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    strong: bool,
) -> Stateful<Div> {
    let over = if strong {
        theme::accent()
    } else {
        theme::hover()
    };
    button_look(id, label, strong)
        .cursor_pointer()
        .hover(move |style| style.bg(over).opacity(if strong { 0.9 } else { 1. }))
}

/// A button that cannot be pressed now: dimmed, and nothing when pointed at or clicked.
pub fn button_off(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    strong: bool,
) -> Stateful<Div> {
    button_look(id, label, strong).opacity(0.4).cursor_default()
}

/// How a button looks, before it is pointed at.
fn button_look(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    strong: bool,
) -> Stateful<Div> {
    let fill = if strong {
        theme::accent()
    } else {
        theme::raised()
    };
    div()
        .id(id)
        .h(px(30.))
        .px_3()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(if strong {
            theme::accent()
        } else {
            theme::border()
        })
        .bg(fill)
        .text_sm()
        .child(label.into())
}

/// Windows' warning sign, before what went wrong in a toast.
const WARNING: &str = "\u{e7ba}";
/// Windows' cross, on the button that dismisses a toast.
const DISMISS: &str = "\u{e8bb}";
/// How far over the bottom of what it is laid in a toast floats, and how wide it grows.
const TOAST_LIFT: f32 = 16.;
const TOAST_WIDTH: f32 = 640.;

/// What went wrong, in a box floating over the bottom middle of what it is laid in, over
/// everything else there, until its cross is pressed. The caller lays it in a box that is
/// `relative`, and forgets the message in `dismissed`; a new one takes its place.
pub fn toast(
    message: SharedString,
    dismissed: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    deferred(
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(TOAST_LIFT))
            .px_4()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("toast")
                    .occlude()
                    .max_w(px(TOAST_WIDTH))
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_3()
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(Rgba {
                        a: 0.5,
                        ..theme::problem()
                    })
                    .bg(theme::raised())
                    .shadow_lg()
                    .text_sm()
                    .child(
                        icon_by_words(WARNING)
                            .flex_none()
                            .text_size(px(14.))
                            .text_color(theme::problem()),
                    )
                    .child(div().flex_1().min_w_0().py_1().child(message))
                    .child(
                        div()
                            .id("toast-dismiss")
                            .flex_none()
                            .size(px(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::hover()).text_color(theme::text()))
                            .on_click(dismissed)
                            .child(icon(DISMISS).text_size(px(10.))),
                    ),
            ),
    )
    .with_priority(2)
}

/// A button for something that destroys: red. ⚠️ A box takes one `hover` only (a second
/// panics in an ordinary build), so this is not `button` restyled.
pub fn danger_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let tint = |a| Rgba {
        a,
        ..theme::problem()
    };
    div()
        .id(id)
        .h(px(30.))
        .px_3()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(theme::problem())
        .bg(tint(0.14))
        .text_sm()
        .text_color(theme::problem())
        .cursor_pointer()
        .hover(move |style| style.bg(tint(0.28)))
        .child(label.into())
}

/// One of a row of choices of which exactly one is picked.
pub fn choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picked: bool,
) -> Stateful<Div> {
    choice_look(id, label, picked)
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
}

/// A choice that cannot be picked here: dimmed, and nothing when pointed at or clicked.
pub fn choice_off(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    choice_look(id, label, false).opacity(0.4).cursor_default()
}

/// How a choice looks, before it is pointed at.
fn choice_look(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picked: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .rounded_md()
        .border_1()
        .border_color(if picked {
            theme::accent()
        } else {
            theme::border()
        })
        .bg(if picked {
            theme::hover()
        } else {
            theme::raised()
        })
        .text_sm()
        .text_color(if picked {
            theme::text()
        } else {
            theme::muted()
        })
        .child(label.into())
}

/// An on/off switch.
pub fn toggle(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(40.))
        .h(px(22.))
        .p(px(3.))
        .flex()
        .flex_none()
        .items_center()
        .rounded_full()
        .bg(if on { theme::accent() } else { theme::hover() })
        .cursor_pointer()
        .when(on, |switch| switch.justify_end())
        .child(div().size(px(16.)).rounded_full().bg(theme::text()))
}

/// Windows' tick.
pub const TICK: &str = "\u{e73e}";

/// A box ticked and filled while `on`, the way a checkbox is. The caller hangs the click
/// on the line it is in, words and all.
pub fn checkbox(on: bool) -> Div {
    div()
        .size(px(16.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .border_color(if on { theme::accent() } else { theme::muted() })
        .when(on, |tick| {
            tick.bg(theme::accent())
                .child(icon(TICK).text_size(px(10.)))
        })
}

/// One of Windows' own icons, by its code in the icon font.
pub fn icon(glyph: &'static str) -> Div {
    // An icon fills its font's square, so a line as tall as the font centres it where the
    // box is centred. On a text line's height it sits high. Normal weight stops Windows from
    // synthetically bolding an icon inside bold text, which thickens only its vertical lines.
    div()
        .font_family(theme::icons())
        .font_weight(gpui::FontWeight::NORMAL)
        .line_height(relative(1.))
        .flex_none()
        .child(glyph)
}

/// An icon that sits beside words: a pixel lower than the middle of the line, which is
/// where the words themselves are drawn.
pub fn icon_by_words(glyph: &'static str) -> Div {
    icon(glyph).relative().top(px(1.))
}

/// Windows' icons for an arrow going into a box, a sound, a folder and a bin.
const COMPRESS: &str = "\u{e944}";
const AUDIO: &str = "\u{e8d6}";
const FOLDER: &str = "\u{e838}";
const RESTORE: &str = "\u{e7a7}";
const DELETE: &str = "\u{e74d}";
/// Windows' star, outlined and filled: a clip that is not a favourite, and one that is.
pub const STAR: &str = "\u{e734}";
pub const STAR_FILLED: &str = "\u{e735}";

/// What a clip's menu can be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    Compress,
    /// Some of the clip's sounds, saved as an audio file of their own.
    SaveAudio,
    /// The clip made a favourite, or no longer one.
    Favourite,
    ShowInFolder,
    /// The clip as it was recorded, back from the Recycle Bin in place of its edit.
    Restore,
    Delete,
}

/// The three dots, one over another, on a button that opens a clip's menu.
pub fn dots() -> Div {
    dots_in(theme::muted())
}

/// The three dots in `color`: the player's header has them white.
pub fn dots_in(color: impl Into<gpui::Hsla>) -> Div {
    let color = color.into();
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .children((0..3).map(|_| div().size(px(3.)).rounded_full().bg(color)))
}

/// What a clip's menu says of compressing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// It can be: the line asks for it.
    Offered,
    /// It is being, or is waiting to be: the line brings its box back.
    UnderWay,
    /// It has been, and is not offered it again: the line says so and takes no click.
    Done,
    /// Another clip is being compressed, or is waiting to be, and they are done one at a
    /// time, or this one is being cropped: the line is dimmed and takes no click until
    /// that is over.
    Taken,
}

impl Compression {
    /// `under_way` for the clip being compressed now, `compressed` for one whose file
    /// says it has been, `elsewhere` while another clip is being compressed.
    pub fn of(under_way: bool, compressed: bool, elsewhere: bool) -> Self {
        match (under_way, compressed, elsewhere) {
            (true, _, _) => Self::UnderWay,
            (false, true, _) => Self::Done,
            (false, false, true) => Self::Taken,
            (false, false, false) => Self::Offered,
        }
    }
}

/// The box a list that drops down, or a menu, is drawn in, over whatever is under it.
/// The caller places it, sizes it and closes it on a press elsewhere.
pub fn list_box(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .p_1()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .bg(theme::raised())
        .shadow_lg()
}

/// A line of a list that drops down, bright if it is the one `picked`. The caller gives
/// it its words and its click.
pub fn list_line(id: impl Into<ElementId>, picked: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(30.))
        .px_2()
        .flex()
        .flex_none()
        .items_center()
        .rounded_sm()
        .text_sm()
        .text_color(if picked {
            theme::text()
        } else {
            theme::muted()
        })
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
}

/// A clip's menu: the same lines on a card and in the player. `asked` hears which line
/// was clicked; the caller places it, and closes it on a press elsewhere. `held` is for a
/// clip being compressed or cropped: written in its place, it cannot have its sounds
/// saved or go to the Recycle Bin meanwhile, and those lines are dimmed. `edited` is for a
/// clip the viewer has cut, compressed or cropped: only that has an original to restore.
/// `favourite` is for a clip that is one: its line takes the mark away.
pub fn clip_menu(
    compression: Compression,
    held: bool,
    edited: bool,
    favourite: bool,
    asked: impl Fn(&ClipAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let asked = Rc::new(asked);
    let ask = |action: ClipAction| {
        let asked = asked.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| asked(&action, window, cx)
    };
    list_box("clip-menu")
        .w(px(210.))
        .child(match compression {
            Compression::Done => done_menu_item("compress", COMPRESS, "Compressed"),
            Compression::Taken => done_menu_item("compress", COMPRESS, "Compress"),
            Compression::UnderWay => menu_item("compress", COMPRESS, "Compressing...")
                .on_click(ask(ClipAction::Compress)),
            Compression::Offered => {
                menu_item("compress", COMPRESS, "Compress").on_click(ask(ClipAction::Compress))
            }
        })
        // Not while the clip is held: written in its place, it goes to the Recycle Bin
        // while being read.
        .child(if held {
            done_menu_item("save-audio", AUDIO, "Save audio")
        } else {
            menu_item("save-audio", AUDIO, "Save audio").on_click(ask(ClipAction::SaveAudio))
        })
        // Nothing is written into the clip, so a held one can be marked too.
        .child(favourite_menu_item(favourite).on_click(ask(ClipAction::Favourite)))
        .child(
            menu_item("show", FOLDER, "Open File Location").on_click(ask(ClipAction::ShowInFolder)),
        )
        .child(if edited && !held {
            menu_item("restore", RESTORE, "Restore original").on_click(ask(ClipAction::Restore))
        } else {
            done_menu_item("restore", RESTORE, "Restore original")
        })
        .child(if held {
            done_menu_item("delete", DELETE, "Delete")
        } else {
            dangerous_menu_item("delete", DELETE, "Delete").on_click(ask(ClipAction::Delete))
        })
}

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
        .child(
            icon_by_words(glyph)
                .text_size(px(14.))
                .text_color(theme::muted()),
        )
        .child(label)
}

/// The line of a clip's menu that makes it a favourite, or, with its star filled in gold,
/// takes the mark away.
fn favourite_menu_item(favourite: bool) -> Stateful<Div> {
    let (glyph, color, label) = if favourite {
        (STAR_FILLED, theme::favourite(), "Unfavourite")
    } else {
        (STAR, theme::muted(), "Favourite")
    };
    div()
        .id("favourite")
        .h(px(32.))
        .px_2()
        .flex()
        .items_center()
        .gap_3()
        .rounded_sm()
        .text_sm()
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        // The font draws its star smaller than the other lines' icons, so it is a pixel
        // larger, in a box as wide as theirs to keep its words in line with the others.
        .child(
            icon_by_words(glyph)
                .w(px(14.))
                .flex()
                .justify_center()
                .text_size(px(15.))
                .text_color(color),
        )
        .child(label)
}

/// A line of a clip's menu that cannot be asked for now, done to the clip already or
/// not to be had yet: dimmed, and nothing happens under the mouse or on a click.
fn done_menu_item(id: &'static str, glyph: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(32.))
        .px_2()
        .flex()
        .items_center()
        .gap_3()
        .rounded_sm()
        .text_sm()
        .text_color(theme::faint())
        .child(icon_by_words(glyph).text_size(px(14.)))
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
        .child(icon_by_words(glyph).text_size(px(14.)))
        .child(label)
}

/// A scrollbar of our own, GPUI drawing none: how tall its handle is and how far down it
/// sits, with what it takes to turn a drag back into scrolling. The clips and the
/// settings have the same one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scrollbar {
    pub handle: Pixels,
    pub top: Pixels,
    /// How far the page is scrolled.
    pub offset: Pixels,
    /// How far it can be.
    pub most: Pixels,
    /// How far the handle can move.
    pub travel: Pixels,
}

/// A scrollbar's handle being dragged: where the mouse went down and how far the page was
/// scrolled then.
#[derive(Clone, Copy)]
pub struct ScrollDrag {
    pub from: Pixels,
    pub offset: Pixels,
}

impl Scrollbar {
    /// The bar of a box `view` tall, scrolled `offset` down of the `most` it can be.
    /// `None` when everything fits, or the box has not been laid out yet.
    pub fn new(view: Pixels, offset: Pixels, most: Pixels) -> Option<Self> {
        if view <= px(0.) || most <= px(0.) {
            return None;
        }
        let handle = (view * (view / (view + most))).max(px(36.));
        let travel = view - handle;
        Some(Self {
            handle,
            top: travel * (offset / most).clamp(0., 1.),
            offset,
            most,
            travel,
        })
    }

    /// How far down the page is with the handle grabbed at `drag` and the mouse now at `y`.
    pub fn dragged(&self, drag: ScrollDrag, y: Pixels) -> Option<Pixels> {
        if self.travel <= px(0.) {
            return None;
        }
        let moved = (y - drag.from) * (self.most / self.travel);
        Some((drag.offset + moved).max(px(0.)).min(self.most))
    }

    /// The bar, down the right of the box it is laid over: put it in one that holds the
    /// scrolling box, not in the scrolling box, or it scrolls away. `grab` hears the handle
    /// pressed.
    pub fn draw(&self, grab: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> Div {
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
                    .top(self.top)
                    .right(px(4.))
                    .w(px(6.))
                    .h(self.handle)
                    .rounded_full()
                    .bg(theme::hover())
                    .hover(|style| style.bg(theme::faint()))
                    .on_mouse_down(MouseButton::Left, grab),
            )
    }
}

/// How tall a scrolling page is, how far down and how far it can go, as last laid out.
fn page_place(scroll: &ScrollHandle) -> (Pixels, Pixels, Pixels) {
    (
        scroll.bounds().size.height,
        scroll.offset().y,
        scroll.max_offset().y,
    )
}

/// Has a page drawn again when laying it out moved it from where its bar was worked out
/// from, as the first frame does. Put after the scrolling box, so it is laid out by the
/// time this looks. Draws nothing.
pub fn redrawn_when_moved(scroll: &ScrollHandle) -> impl IntoElement {
    let drawn = page_place(scroll);
    let scroll = scroll.clone();
    canvas(
        move |_, window, _| {
            if page_place(&scroll) != drawn {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}

/// The middle button held over a page, as a browser has it: the page moves toward the
/// mouse, faster the further the mouse is from where the button went down, until the
/// button is let go, with the cursor a round mark pointing the way it moves. The clips
/// and the settings have the same one.
#[derive(Clone, Copy, Debug)]
pub struct Autoscroll {
    /// Where the button went down, in the window.
    pub anchor: Point<Pixels>,
    /// When the page last moved.
    last: Instant,
}

/// How far the mouse can be from where the middle button went down with the page still.
const AUTOSCROLL_STILL: f32 = 12.;
/// How fast the page moves for each pixel the mouse is past that, in pixels a second…
const AUTOSCROLL_PACE: f32 = 5.;
/// …and faster again the further it is: the pixels past it, squared, over this.
const AUTOSCROLL_RUSH: f32 = 40.;
/// The most time one frame moves the page for, so a late frame does not jump it.
const AUTOSCROLL_LONGEST_STEP: Duration = Duration::from_millis(50);
/// A page not drawn for this long was out of sight, and the button may have been let go
/// unseen: the scroll is over.
const AUTOSCROLL_FORGOTTEN: Duration = Duration::from_millis(250);

impl Autoscroll {
    pub fn new(anchor: Point<Pixels>, now: Instant) -> Self {
        Self { anchor, last: now }
    }

    /// Where the page goes this frame, from `offset` of the `most` it can be, with the
    /// cursor made the mark of the way it moves. `None` when the scroll is over: the
    /// window is not the active one, or the page went undrawn a while. Called from the
    /// page's `render`, which asks for the next frame while it goes on.
    pub fn frame(&mut self, window: &Window, offset: Pixels, most: Pixels) -> Option<Pixels> {
        let y = window.mouse_position().y;
        let to = self
            .step(y, offset, most, Instant::now())
            .filter(|_| window.is_window_active());
        match to {
            Some(_) => cursor::show(self.heading(y), window.scale_factor()),
            None => cursor::restore(),
        }
        to
    }

    /// Which way the page moves with the mouse at `y`.
    fn heading(&self, y: Pixels) -> Heading {
        match autoscroll_speed(y - self.anchor.y) {
            speed if speed < 0. => Heading::Up,
            speed if speed > 0. => Heading::Down,
            _ => Heading::Still,
        }
    }

    /// How far down the page goes this frame, from `offset` of the `most` it can be, with
    /// the mouse at `y`. `None` when the page has gone undrawn a while: the scroll is over.
    pub fn step(
        &mut self,
        y: Pixels,
        offset: Pixels,
        most: Pixels,
        now: Instant,
    ) -> Option<Pixels> {
        let since = now.saturating_duration_since(self.last);
        self.last = now;
        if since > AUTOSCROLL_FORGOTTEN {
            return None;
        }
        let moved =
            autoscroll_speed(y - self.anchor.y) * since.min(AUTOSCROLL_LONGEST_STEP).as_secs_f32();
        Some((offset + px(moved)).max(px(0.)).min(most.max(px(0.))))
    }
}

/// How fast the page moves, in pixels a second, down for a mouse `distance` below where
/// the button went down and up for one above it.
fn autoscroll_speed(distance: Pixels) -> f32 {
    let distance = f32::from(distance);
    let past = (distance.abs() - AUTOSCROLL_STILL).max(0.);
    (past * AUTOSCROLL_PACE + past * past / AUTOSCROLL_RUSH).copysign(distance)
}

/// Hears the middle button let go while the page moves, anywhere: a page's own mouse
/// listeners hear only what is over it. `ended` is called then, with the arrow put back.
/// Draws nothing: the mark is the cursor (`crate::cursor`).
pub fn autoscroll_ending(ended: impl Fn(&(), &mut Window, &mut App) + 'static) -> impl IntoElement {
    let ended = Rc::new(ended);
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let up = ended.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Middle {
                    cursor::restore();
                    up(&(), window, cx);
                }
            });
            // Let go somewhere the window did not see.
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.pressed_button != Some(MouseButton::Middle)
                {
                    cursor::restore();
                    ended(&(), window, cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// A small label in a box, like a key cap.
pub fn key_cap(label: impl Into<SharedString>) -> Div {
    div()
        .h(px(22.))
        .px_2()
        .flex()
        .flex_none()
        .items_center()
        .rounded_sm()
        .border_1()
        .border_color(theme::border())
        .bg(theme::raised())
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(label.into())
}

#[cfg(test)]
mod tests {
    use gpui::point;

    use super::*;

    #[test]
    fn a_scrollbar_shows_how_much_of_the_page_is_in_view_and_where() {
        // Everything fits, or nothing has been laid out yet: no bar.
        assert_eq!(Scrollbar::new(px(400.), px(0.), px(0.)), None);
        assert_eq!(Scrollbar::new(px(0.), px(0.), px(300.)), None);
        // A page four times the window, half way down.
        let bar = Scrollbar::new(px(400.), px(600.), px(1200.)).unwrap();
        assert_eq!(bar.handle, px(100.));
        assert_eq!(bar.travel, px(300.));
        assert_eq!(bar.top, px(150.));
        // A very long page keeps a handle big enough to grab.
        let long = Scrollbar::new(px(400.), px(0.), px(100_000.)).unwrap();
        assert_eq!(long.handle, px(36.));
    }

    #[test]
    fn dragging_a_scrollbar_moves_the_page_by_as_much_more_and_no_further_than_its_ends() {
        let bar = Scrollbar::new(px(400.), px(600.), px(1200.)).unwrap();
        let grabbed = ScrollDrag {
            from: px(200.),
            offset: px(600.),
        };
        // The handle's 300 px of travel is the page's 1,200.
        assert_eq!(bar.dragged(grabbed, px(250.)), Some(px(800.)));
        assert_eq!(bar.dragged(grabbed, px(-1000.)), Some(px(0.)));
        assert_eq!(bar.dragged(grabbed, px(5000.)), Some(px(1200.)));
    }

    #[test]
    fn the_middle_button_held_moves_the_page_toward_the_mouse_faster_the_further_it_is() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let held = Autoscroll::new(point(px(300.), px(400.)), start);
        let step = |y: f32, offset: f32, ms| {
            let mut fresh = held;
            fresh.step(px(y), px(offset), px(2000.), after(ms)).unwrap()
        };
        // Near where it went down, the page stays.
        assert_eq!(step(410., 500., 16), px(500.));
        assert_eq!(step(388., 500., 16), px(500.));
        // Below it goes down, above it goes up, as far one way as the other.
        let down = step(500., 500., 16) - px(500.);
        let up = px(500.) - step(300., 500., 16);
        assert!(down > px(0.));
        assert_eq!(down, up);
        // Twice as far is more than twice as fast.
        assert!(step(600., 500., 16) - px(500.) > down * 2.);
        // No further than the page's ends.
        assert_eq!(step(4000., 1990., 50), px(2000.));
        assert_eq!(step(-4000., 10., 50), px(0.));
    }

    #[test]
    fn the_cursor_points_the_way_the_page_moves() {
        let held = Autoscroll::new(point(px(300.), px(400.)), Instant::now());
        assert_eq!(held.heading(px(405.)), Heading::Still);
        assert_eq!(held.heading(px(300.)), Heading::Up);
        assert_eq!(held.heading(px(500.)), Heading::Down);
    }

    #[test]
    fn the_page_goes_as_far_whatever_the_frame_rate() {
        let start = Instant::now();
        let travel = |frames: u64| {
            let mut held = Autoscroll::new(point(px(0.), px(400.)), start);
            let mut offset = px(0.);
            for frame in 1..=frames {
                let now = start + Duration::from_millis(1000 * frame / frames);
                offset = held.step(px(600.), offset, px(100_000.), now).unwrap();
            }
            f32::from(offset)
        };
        assert!((travel(60) - travel(144)).abs() < 1.);
        // A frame late by a second moves it no more than a short one would.
        let mut held = Autoscroll::new(point(px(0.), px(400.)), start);
        let late = held
            .step(
                px(600.),
                px(0.),
                px(100_000.),
                start + Duration::from_millis(200),
            )
            .unwrap();
        assert!((f32::from(late) - travel(20) / 20.).abs() < 0.01);
        // A page left undrawn a while has its scroll ended.
        assert_eq!(
            held.step(
                px(600.),
                px(0.),
                px(100_000.),
                start + Duration::from_secs(2)
            ),
            None
        );
    }

    #[test]
    fn a_clips_menu_offers_compress_only_when_no_clip_is_being_compressed() {
        assert_eq!(Compression::of(false, false, false), Compression::Offered);
        // Another clip is: this one waits its turn.
        assert_eq!(Compression::of(false, false, true), Compression::Taken);
        // A clip that has been says so, whatever else is going on.
        assert_eq!(Compression::of(false, true, false), Compression::Done);
        assert_eq!(Compression::of(false, true, true), Compression::Done);
        // The clip being compressed keeps its line, which brings its box back.
        for compressed in [false, true] {
            for elsewhere in [false, true] {
                assert_eq!(
                    Compression::of(true, compressed, elsewhere),
                    Compression::UnderWay
                );
            }
        }
    }
}
