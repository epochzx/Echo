//! The few controls the window needs, as plain styled boxes. Each returns the element for
//! the caller to hang a click on.

use std::rc::Rc;

use gpui::{
    App, ClickEvent, Div, ElementId, Rgba, SharedString, Stateful, Window, div, prelude::*, px,
    relative,
};

use crate::theme;

/// A button. `strong` is the one the screen wants pressed.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    strong: bool,
) -> Stateful<Div> {
    let (fill, over) = if strong {
        (theme::accent(), theme::accent())
    } else {
        (theme::raised(), theme::hover())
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
        .cursor_pointer()
        .hover(move |style| style.bg(over).opacity(if strong { 0.9 } else { 1. }))
        .child(label.into())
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

/// One of Windows' own icons, by its code in the icon font.
pub fn icon(glyph: &'static str) -> Div {
    // An icon fills its font's square, so a line as tall as the font centres it where the
    // box is centred. On a text line's height it sits high.
    div()
        .font_family(theme::ICONS)
        .line_height(relative(1.))
        .flex_none()
        .child(glyph)
}

/// An icon that sits beside words: a pixel lower than the middle of the line, which is
/// where the words themselves are drawn.
pub fn icon_by_words(glyph: &'static str) -> Div {
    icon(glyph).relative().top(px(1.))
}

/// Windows' icons for an arrow going into a box, a folder and a bin.
const COMPRESS: &str = "\u{e944}";
const FOLDER: &str = "\u{e838}";
const DELETE: &str = "\u{e74d}";

/// What a clip's menu can be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    Compress,
    ShowInFolder,
    Delete,
}

/// The three dots, one over another, on a button that opens a clip's menu.
pub fn dots() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .children((0..3).map(|_| div().size(px(3.)).rounded_full().bg(theme::muted())))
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
    /// time: the line is dimmed and takes no click until that one is over.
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

/// A clip's menu: the same lines on a card and in the player. `asked` hears which line
/// was clicked; the caller places it, and closes it on a press elsewhere.
pub fn clip_menu(
    compression: Compression,
    asked: impl Fn(&ClipAction, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let asked = Rc::new(asked);
    let ask = |action: ClipAction| {
        let asked = asked.clone();
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| asked(&action, window, cx)
    };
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
        .child(match compression {
            Compression::Done => done_menu_item("compress", COMPRESS, "Compressed"),
            Compression::Taken => done_menu_item("compress", COMPRESS, "Compress"),
            Compression::UnderWay => menu_item("compress", COMPRESS, "Compressing...")
                .on_click(ask(ClipAction::Compress)),
            Compression::Offered => {
                menu_item("compress", COMPRESS, "Compress").on_click(ask(ClipAction::Compress))
            }
        })
        .child(
            menu_item("show", FOLDER, "Open File Location").on_click(ask(ClipAction::ShowInFolder)),
        )
        .child(dangerous_menu_item("delete", DELETE, "Delete").on_click(ask(ClipAction::Delete)))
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
    use super::*;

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
