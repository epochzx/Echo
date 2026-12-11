//! The window: the clip gallery and the settings. It runs only while it is open, and the
//! recorder runs without it.

// No console window comes up with the viewer. What it prints is seen only when its output
// is sent somewhere: `replay-viewer 2> viewer.log`.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod format;
mod gallery;
mod link;
mod settings;
mod theme;
mod thumbnails;
mod viewer;
mod widgets;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::viewer::{Page, Viewer};

const USAGE: &str = "usage: replay-viewer [settings]
       settings   open on the settings";

fn main() {
    let mut page = Page::Clips;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "settings" => page = Page::Settings,
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }

    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Replay".into()),
                    // The top bar is the title bar.
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(760.), px(480.))),
                app_id: Some("Replay".to_owned()),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| Viewer::new(page, cx)),
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
