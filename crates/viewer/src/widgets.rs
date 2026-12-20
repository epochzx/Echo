use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, DispatchPhase, Div, ElementId, FontWeight, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollHandle, SharedString, Stateful,
    Window, canvas, deferred, div, prelude::*, px, relative,
};

use crate::cursor::{self, Heading};
use crate::theme;

/// icon-only control's hover words, centred under it
/// ⚠️ not `.tooltip()`, which is placed at the pointer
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

/// box over the window, contents stacked, `box_title` first
pub fn box_frame(width: f32) -> Div {
    div()
        .w(px(width))
        .p_5()
        .flex()
        .flex_col()
        .gap_4()
        .rounded_lg()
        .border_1()
        .border_color(theme::border())
        .bg(theme::panel())
        .shadow_lg()
}

pub fn box_title(words: impl Into<SharedString>) -> Div {
    div()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(words.into())
}

/// `strong` is the screen's main action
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

/// dimmed, ignores hover and click
pub fn button_off(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    strong: bool,
) -> Stateful<Div> {
    button_look(id, label, strong).opacity(0.4).cursor_default()
}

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

const WARNING: &str = "\u{e7ba}";
const INFO: &str = "\u{e946}";
/// cross
const DISMISS: &str = "\u{e8bb}";
const TOAST_LIFT: f32 = 16.;
const TOAST_WIDTH: f32 = 640.;

/// lay in a `relative` box, forget the message in `dismissed`
pub fn toast(
    message: SharedString,
    dismissed: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    banner(message, theme::problem(), WARNING, dismissed)
}

/// informational bottom notice, same frame as `toast` in accent blue
pub fn notice(
    message: SharedString,
    dismissed: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    banner(message, theme::accent(), INFO, dismissed)
}

fn banner(
    message: SharedString,
    accent: Rgba,
    glyph: &'static str,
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
                    .border_color(Rgba { a: 0.5, ..accent })
                    .bg(theme::raised())
                    .shadow_lg()
                    .text_sm()
                    .child(
                        icon_by_words(glyph)
                            .flex_none()
                            .text_size(px(14.))
                            .text_color(accent),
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

/// ⚠️ not a restyled `button`, a second `hover` panics in debug builds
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

/// one of a row, exactly one picked
pub fn choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picked: bool,
) -> Stateful<Div> {
    choice_look(id, label, picked)
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
}

/// dimmed, ignores hover and click
pub fn choice_off(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    choice_look(id, label, false).opacity(0.4).cursor_default()
}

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

pub const TICK: &str = "\u{e73e}";

/// put the click on the whole line, words included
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

/// `glyph` is a code in the icon font
pub fn icon(glyph: &'static str) -> Div {
    // font-tall line centres the icon, a text line height sets it high
    // normal weight stops synthetic bold thickening only vertical lines
    div()
        .font_family(theme::icons())
        .font_weight(gpui::FontWeight::NORMAL)
        .line_height(relative(1.))
        .flex_none()
        .child(glyph)
}

/// a pixel lower, level with the words beside it
pub fn icon_by_words(glyph: &'static str) -> Div {
    icon(glyph).relative().top(px(1.))
}

const COMPRESS: &str = "\u{e944}";
const AUDIO: &str = "\u{e8d6}";
const FOLDER: &str = "\u{e838}";
const RESTORE: &str = "\u{e7a7}";
const DELETE: &str = "\u{e74d}";
pub const STAR: &str = "\u{e734}";
pub const STAR_FILLED: &str = "\u{e735}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    Compress,
    /// some of the clip's sounds as an audio file
    SaveAudio,
    /// toggles
    Favourite,
    ShowInFolder,
    /// original back from the recycle bin, replacing the edit
    Restore,
    Delete,
}

/// vertical, for the menu button
pub fn dots() -> Div {
    dots_in(theme::muted())
}

pub fn dots_in(color: impl Into<gpui::Hsla>) -> Div {
    let color = color.into();
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .children((0..3).map(|_| div().size(px(3.)).rounded_full().bg(color)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Offered,
    /// compressing or queued, click reopens its box
    UnderWay,
    /// already compressed, no click
    Done,
    /// another clip is compressing or queued, or this one is cropping, dimmed
    Taken,
}

impl Compression {
    /// `compressed` is read from the file, `elsewhere` means another clip is compressing
    pub fn of(under_way: bool, compressed: bool, elsewhere: bool) -> Self {
        match (under_way, compressed, elsewhere) {
            (true, _, _) => Self::UnderWay,
            (false, true, _) => Self::Done,
            (false, false, true) => Self::Taken,
            (false, false, false) => Self::Offered,
        }
    }
}

/// for dropdowns and menus, caller places, sizes and closes it on outside press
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

/// caller adds words and click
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

/// caller places it and closes it on outside press
/// `held`: compressing or cropping in place, so no save audio, restore or delete
/// `edited`: cut, compressed or cropped, so has an original to restore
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
        // a held clip goes to the recycle bin while being read
        .child(if held {
            done_menu_item("save-audio", AUDIO, "Save audio")
        } else {
            menu_item("save-audio", AUDIO, "Save audio").on_click(ask(ClipAction::SaveAudio))
        })
        // writes nothing to the clip, so allowed while held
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
        // the star draws small, so 1px larger in a box as wide as other icons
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

/// dimmed, ignores hover and click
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

/// gpui draws no scrollbar
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scrollbar {
    pub handle: Pixels,
    pub top: Pixels,
    /// page scroll
    pub offset: Pixels,
    /// max page scroll
    pub most: Pixels,
    /// max handle movement
    pub travel: Pixels,
}

/// mouse y and page scroll when the handle was grabbed
#[derive(Clone, Copy)]
pub struct ScrollDrag {
    pub from: Pixels,
    pub offset: Pixels,
}

impl Scrollbar {
    /// `None` when everything fits or nothing is laid out yet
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

    /// page scroll for a drag with the mouse at `y`
    pub fn dragged(&self, drag: ScrollDrag, y: Pixels) -> Option<Pixels> {
        if self.travel <= px(0.) {
            return None;
        }
        let moved = (y - drag.from) * (self.most / self.travel);
        Some((drag.offset + moved).max(px(0.)).min(self.most))
    }

    /// put in the box holding the scrolling box, inside it the bar scrolls away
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

/// height, offset and max offset as last laid out
fn page_place(scroll: &ScrollHandle) -> (Pixels, Pixels, Pixels) {
    (
        scroll.bounds().size.height,
        scroll.offset().y,
        scroll.max_offset().y,
    )
}

/// redraws when layout moved the page after its bar was computed, as on first frame
/// put after the scrolling box so that is laid out first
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

/// middle button held, page moves toward the mouse, faster when further
#[derive(Clone, Copy, Debug)]
pub struct Autoscroll {
    /// press position in the window
    pub anchor: Point<Pixels>,
    last: Instant,
}

/// dead zone in pixels around the press
const AUTOSCROLL_STILL: f32 = 12.;
/// pixels a second per pixel past the dead zone
const AUTOSCROLL_PACE: f32 = 5.;
/// adds pixels past the dead zone, squared, over this
const AUTOSCROLL_RUSH: f32 = 40.;
/// caps a step so a late frame does not jump
const AUTOSCROLL_LONGEST_STEP: Duration = Duration::from_millis(50);
/// undrawn this long ends the scroll, the release may have been missed
const AUTOSCROLL_FORGOTTEN: Duration = Duration::from_millis(250);

impl Autoscroll {
    pub fn new(anchor: Point<Pixels>, now: Instant) -> Self {
        Self { anchor, last: now }
    }

    /// new page offset, also sets the cursor, `None` when the window is inactive or undrawn
    /// call from the page's `render`, which requests the next frame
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

    fn heading(&self, y: Pixels) -> Heading {
        match autoscroll_speed(y - self.anchor.y) {
            speed if speed < 0. => Heading::Up,
            speed if speed > 0. => Heading::Down,
            _ => Heading::Still,
        }
    }

    /// new page offset, `None` when undrawn too long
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

/// pixels a second, positive is down
fn autoscroll_speed(distance: Pixels) -> f32 {
    let distance = f32::from(distance);
    let past = (distance.abs() - AUTOSCROLL_STILL).max(0.);
    (past * AUTOSCROLL_PACE + past * past / AUTOSCROLL_RUSH).copysign(distance)
}

/// catches the release anywhere, page listeners only hear events over the page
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
            // released where the window did not see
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
        // fits or not laid out, no bar
        assert_eq!(Scrollbar::new(px(400.), px(0.), px(0.)), None);
        assert_eq!(Scrollbar::new(px(0.), px(0.), px(300.)), None);
        // page four windows tall, half way down
        let bar = Scrollbar::new(px(400.), px(600.), px(1200.)).unwrap();
        assert_eq!(bar.handle, px(100.));
        assert_eq!(bar.travel, px(300.));
        assert_eq!(bar.top, px(150.));
        // long page keeps a grabbable handle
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
        // 300 px of handle travel is 1200 of page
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
        // still near the press
        assert_eq!(step(410., 500., 16), px(500.));
        assert_eq!(step(388., 500., 16), px(500.));
        // symmetric down and up
        let down = step(500., 500., 16) - px(500.);
        let up = px(500.) - step(300., 500., 16);
        assert!(down > px(0.));
        assert_eq!(down, up);
        // twice as far is over twice as fast
        assert!(step(600., 500., 16) - px(500.) > down * 2.);
        // clamped to the page's ends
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
        // a late frame moves no more than the longest step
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
        // undrawn too long ends the scroll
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
        // another clip is compressing
        assert_eq!(Compression::of(false, false, true), Compression::Taken);
        // done wins over elsewhere
        assert_eq!(Compression::of(false, true, false), Compression::Done);
        assert_eq!(Compression::of(false, true, true), Compression::Done);
        // under way wins over both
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
