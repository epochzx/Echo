use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Context, Entity, IntoElement, Render, Window, WindowControlArea, div,
    ease_in_out, prelude::*, px, relative,
};

use crate::theme;
use crate::update::Heard;
use crate::viewer::{Page, Viewer};

const WIDTH: f32 = 380.;

#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    // version and 0..1 progress
    Downloading(String, f32),
    Installing(String),
}

pub struct Updating {
    stage: Stage,
}

impl Updating {
    pub fn hear(&mut self, heard: Heard) {
        self.stage = next(&self.stage, heard);
    }
}

fn next(stage: &Stage, heard: Heard) -> Stage {
    match (stage, heard) {
        (_, Heard::Named(version)) => Stage::Downloading(version, 0.),
        (Stage::Downloading(version, _), Heard::Down(share)) => {
            Stage::Downloading(version.clone(), (f32::from(share) / 100.).clamp(0., 1.))
        }
        (stage, _) => stage.clone(),
    }
}

fn words(stage: &Stage) -> (String, String) {
    match stage {
        Stage::Downloading(version, down) => (
            format!("Updating to v{version}"),
            format!("Downloading, {:.0}%", down * 100.),
        ),
        Stage::Installing(version) => (format!("Updating to v{version}"), "Installing".into()),
    }
}

// cold-start window, swaps to viewer if update not applied
pub struct Shell {
    shown: Shown,
}

enum Shown {
    Updating(Entity<Updating>),
    Viewer(Entity<Viewer>),
}

impl Shell {
    pub fn new(stage: Stage, cx: &mut Context<Self>) -> Self {
        Self {
            shown: Shown::Updating(cx.new(|_| Updating { stage })),
        }
    }

    pub fn hear(&mut self, heard: Heard, cx: &mut Context<Self>) {
        if let Shown::Updating(updating) = &self.shown {
            updating.update(cx, |updating, cx| {
                updating.hear(heard);
                cx.notify();
            });
        }
    }

    pub fn installing(&mut self, version: String, cx: &mut Context<Self>) {
        if let Shown::Updating(updating) = &self.shown {
            updating.update(cx, |updating, cx| {
                updating.stage = Stage::Installing(version);
                cx.notify();
            });
        }
    }

    pub fn show_viewer(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = Shown::Viewer(cx.new(|cx| Viewer::new(page, window, cx)));
        cx.notify();
    }
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let shown = div().size_full();
        match &self.shown {
            Shown::Updating(updating) => shown.child(updating.clone()),
            Shown::Viewer(viewer) => shown.child(viewer.clone()),
        }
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
            // indeterminate sweeping bar
            Stage::Installing(_) => track.child(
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
            // whole window draggable, no controls
            .window_control_area(WindowControlArea::Drag)
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::background())
            .text_color(theme::text())
            .child(
                div()
                    .w(px(WIDTH))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_lg().child(heading))
                    .child(div().text_sm().text_color(theme::muted()).child(line))
                    .child(div().pt(px(8.)).child(track)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_screen_follows_the_look() {
        let named = Stage::Downloading("0.6.0".into(), 0.);
        assert_eq!(
            next(
                &Stage::Installing("0.5.0".into()),
                Heard::Named("0.6.0".into())
            ),
            named
        );
        let installing = Stage::Installing("0.6.0".into());
        assert_eq!(next(&installing, Heard::Down(40)), installing);
        assert_eq!(
            next(&named, Heard::Down(40)),
            Stage::Downloading("0.6.0".into(), 0.4)
        );
        assert_eq!(
            next(&named, Heard::Down(140)),
            Stage::Downloading("0.6.0".into(), 1.)
        );
    }

    #[test]
    fn the_screen_says_what_is_happening() {
        assert_eq!(
            words(&Stage::Downloading("0.6.0".into(), 0.42)),
            ("Updating to v0.6.0".into(), "Downloading, 42%".into())
        );
        assert_eq!(
            words(&Stage::Installing("0.6.0".into())),
            ("Updating to v0.6.0".into(), "Installing".into())
        );
    }
}
