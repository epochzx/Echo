//! The small screen a cold start shows while it looks for an update, downloads it and
//! hands it to the updater (`update::fetch_cold_telling`, `main.rs`). It opens at once, in
//! the middle of the display the window opens on, and goes when the window opens or the
//! viewer ends for the updater. It has no buttons: it is up for 35 s at most.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Bounds, Context, DisplayId, IntoElement, Render, TitlebarOptions,
    Window, WindowBounds, WindowControlArea, WindowOptions, div, ease_in_out, prelude::*, px,
    relative, size,
};

use crate::theme;
use crate::update::Heard;

/// How big the screen is.
const SIZE: (f32, f32) = (380., 132.);

/// What the screen says is happening.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// Asking the releases whether there is anything newer.
    Checking,
    /// Downloading this version: how much of it is down, from 0 to 1.
    Downloading(String, f32),
    /// Handing the update to the updater, which starts the new version.
    Installing,
}

pub struct Updating {
    stage: Stage,
}

impl Updating {
    pub fn new() -> Self {
        Self {
            stage: Stage::Checking,
        }
    }

    /// Takes in what the look said.
    pub fn hear(&mut self, heard: Heard) {
        self.stage = next(&self.stage, heard);
    }

    /// The update is being handed to the updater.
    pub fn installing(&mut self) {
        self.stage = Stage::Installing;
    }
}

/// What the screen says once the look has said `heard`.
fn next(stage: &Stage, heard: Heard) -> Stage {
    match (stage, heard) {
        (_, Heard::Named(version)) => Stage::Downloading(version, 0.),
        (Stage::Downloading(version, _), Heard::Down(share)) => {
            Stage::Downloading(version.clone(), (f32::from(share) / 100.).clamp(0., 1.))
        }
        (stage, _) => stage.clone(),
    }
}

/// The screen's heading and the line under it.
fn words(stage: &Stage) -> (String, String) {
    match stage {
        Stage::Checking => ("Starting Echo".into(), "Checking for updates".into()),
        Stage::Downloading(version, down) => (
            format!("Updating to v{version}"),
            format!("Downloading, {:.0}%", down * 100.),
        ),
        Stage::Installing => ("Updating Echo".into(), "Installing".into()),
    }
}

/// The screen's window: small, in the middle of `display`, and taking the keyboard unless
/// it was opened to be looked at.
pub fn options(display: Option<DisplayId>, focus: bool, cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(display, size(px(SIZE.0), px(SIZE.1)), cx);
    WindowOptions {
        focus,
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        titlebar: Some(TitlebarOptions {
            title: Some("Echo".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        is_resizable: false,
        is_minimizable: false,
        app_id: Some("Echo".to_owned()),
        ..Default::default()
    }
}

impl Render for Updating {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (heading, line) = words(&self.stage);
        let track = div()
            .relative()
            .w_full()
            .h(px(6.))
            .rounded_full()
            .overflow_hidden()
            .bg(theme::hover());
        let track = match &self.stage {
            Stage::Downloading(_, down) => track.child(
                div()
                    .h_full()
                    .w(relative(*down))
                    .rounded_full()
                    .bg(theme::accent()),
            ),
            // Not known how long: a short piece of the bar sweeps across it.
            Stage::Checking | Stage::Installing => track.child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .w(relative(0.3))
                    .rounded_full()
                    .bg(theme::accent())
                    .with_animation(
                        "sweep",
                        Animation::new(Duration::from_millis(1200))
                            .repeat()
                            .with_easing(ease_in_out),
                        |piece, delta| piece.left(relative(delta * 1.3 - 0.3)),
                    ),
            ),
        };
        div()
            // Dragged anywhere: there is nothing to press.
            .window_control_area(WindowControlArea::Drag)
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap_2()
            .px(px(28.))
            .bg(theme::background())
            .text_color(theme::text())
            .child(div().text_lg().child(heading))
            .child(div().text_sm().text_color(theme::muted()).child(line))
            .child(div().pt(px(8.)).child(track))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_follows_the_look() {
        let checking = Stage::Checking;
        // Nothing newer: it goes on saying it is checking, until the window opens.
        assert_eq!(next(&checking, Heard::Nothing), Stage::Checking);
        // Progress before a version is named is not taken for a download.
        assert_eq!(next(&checking, Heard::Down(40)), Stage::Checking);
        let named = next(&checking, Heard::Named("0.6.0".into()));
        assert_eq!(named, Stage::Downloading("0.6.0".into(), 0.));
        assert_eq!(
            next(&named, Heard::Down(40)),
            Stage::Downloading("0.6.0".into(), 0.4)
        );
        // Never past the end of the bar.
        assert_eq!(
            next(&named, Heard::Down(140)),
            Stage::Downloading("0.6.0".into(), 1.)
        );
    }

    #[test]
    fn the_screen_says_what_is_happening() {
        assert_eq!(words(&Stage::Checking).1, "Checking for updates");
        assert_eq!(
            words(&Stage::Downloading("0.6.0".into(), 0.42)),
            ("Updating to v0.6.0".into(), "Downloading, 42%".into())
        );
        assert_eq!(words(&Stage::Installing).1, "Installing");
    }
}
