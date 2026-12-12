//! The window: the clip gallery and the settings. It runs only while it is open, and the
//! recorder runs without it.

// No console window comes up with the viewer. What it prints is seen only when its output
// is sent somewhere: `replay-viewer 2> viewer.log`.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod files;
mod filmstrip;
mod format;
mod gallery;
mod link;
mod player;
mod settings;
mod theme;
mod thumbnails;
mod trim;
mod video;
mod viewer;
mod widgets;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::viewer::{Page, Viewer};

const USAGE: &str = "usage: replay-viewer [settings]
       settings   open on the settings";

/// Whether the window was asked to open with `what` already showing: `REPLAY_SHOW=monitors`
/// drops the monitor list down, `REPLAY_SHOW=menu` opens the first clip's menu, and
/// `REPLAY_SHOW=trimmed,playing` asks for two things. For looking at what otherwise takes
/// a click to see. With `REPLAY_SHOW` set to anything the window opens without taking the
/// keyboard, and a clip played in it makes no sound.
fn shown(what: &str) -> bool {
    std::env::var("REPLAY_SHOW").is_ok_and(|show| show.split(',').any(|shown| shown == what))
}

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

    // A window opened to be looked at by a test does not take the keyboard from whatever
    // the user is doing.
    let looked_at = std::env::var_os("REPLAY_SHOW").is_some();
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        cx.open_window(
            WindowOptions {
                focus: !looked_at,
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
            move |window, cx| cx.new(|cx| Viewer::new(page, window, cx)),
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if !looked_at {
            cx.activate(true);
        }
    });
}
