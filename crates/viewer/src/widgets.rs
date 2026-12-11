//! The few controls the window needs, as plain styled boxes. Each returns the element for
//! the caller to hang a click on.

use gpui::{Div, ElementId, SharedString, Stateful, div, prelude::*, px};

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

/// A button that cannot be pressed right now.
pub fn idle_button(label: impl Into<SharedString>) -> Div {
    div()
        .h(px(30.))
        .px_3()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .text_sm()
        .text_color(theme::faint())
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
    div().font_family(theme::ICONS).child(glyph)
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
