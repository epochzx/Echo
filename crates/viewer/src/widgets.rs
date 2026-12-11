//! The few controls the window needs, as plain styled boxes. Each returns the element for
//! the caller to hang a click on.

use gpui::{Div, ElementId, Rgba, SharedString, Stateful, div, prelude::*, px, relative};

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
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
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
