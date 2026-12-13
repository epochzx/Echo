//! The window: the clip gallery and the settings. It runs only while it is open, and the
//! recorder runs without it. The tray icon that brings it back is the recorder's.

// No console window comes up with the viewer. What it prints is seen only when its output
// is sent somewhere: `echo-viewer 2> viewer.log`.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod art;
mod compress;
mod compressing;
mod crop;
mod cursor;
mod files;
mod filmstrip;
mod format;
mod gallery;
mod link;
mod logo;
mod original;
mod place;
mod player;
mod saving_audio;
mod settings;
mod system;
mod theme;
mod thumbnails;
mod trim;
mod update;
mod updating;
mod video;
mod viewer;
mod volume;
mod web;
mod widgets;
mod zoom;

use std::time::Duration;

use echo_core::config::Config;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{AnyWindowHandle, App, AsyncApp, TitlebarOptions, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

use crate::link::Asked;
use crate::update::Heard;
use crate::updating::Updating;
use crate::viewer::{Page, Viewer};

const USAGE: &str = "usage: echo-viewer [settings|startup]
       settings   open on the settings
       startup    as Windows starts it at sign-in: start the recorder, and open the
                  window only if Start Minimized is off";

/// Whether the window was asked to open with `what` already showing: `ECHO_SHOW=monitors`
/// drops the monitor list down, `ECHO_SHOW=menu` opens the first clip's menu, and
/// `ECHO_SHOW=trimmed,playing` asks for two things. For looking at what otherwise takes
/// a click to see. With `ECHO_SHOW` set to anything the window opens without taking the
/// keyboard, and a clip played in it makes no sound.
fn shown(what: &str) -> bool {
    std::env::var("ECHO_SHOW").is_ok_and(|show| show.split(',').any(|shown| shown == what))
}

fn main() {
    // First: the installer and the updater start the viewer with arguments of their own.
    update::take_part();
    let mut page = Page::Clips;
    let mut at_sign_in = false;
    // Started by the updater: whatever it was started for, it applies no update.
    let mut updated = false;
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    for argument in &arguments {
        match argument.as_str() {
            "settings" => page = Page::Settings,
            system::AT_SIGN_IN => at_sign_in = true,
            // Only ever from the updater, so not in `USAGE`.
            update::UPDATED => updated = true,
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let settings = Config::load(&Config::path());
    // With Automatic Updates off, nothing below looks for an update or applies one.
    let automatic = update::automatic(&settings);
    // Started by Windows as the user signed in, and set to start unseen: the recorder is
    // started and the window never opens. The recorder has not started yet, so this is a
    // cold start: a newer release is downloaded and applied first, with nothing shown, and
    // the updater starts the new viewer as Windows would have. Releases slow to answer
    // leave the update for later: the viewer stays only to finish its download, and goes.
    if at_sign_in && system::starts_unseen(&settings) {
        if automatic && !updated && link::look().is_none() {
            update::fetch_cold();
            if update::apply(&[system::AT_SIGN_IN], false).is_ok() {
                return;
            }
        }
        if link::look().is_none()
            && let Err(e) = link::start()
        {
            eprintln!("the recorder could not be started: {e}");
        }
        if automatic {
            update::fetch();
        }
        return;
    }

    // A window opened to be looked at by a test does not take the keyboard from whatever
    // the user is doing.
    let looked_at = std::env::var_os("ECHO_SHOW").is_some();
    // One viewer at a time: opened again, the open one comes to the front. A window opened
    // to be looked at stands apart from the user's own, and hears nothing asked of that.
    let asked = if looked_at {
        None
    } else {
        let Some(asked) = link::claim() else {
            return;
        };
        Some(asked)
    };
    // Opened cold, the one viewer and with no recorder running (at sign-in too): a newer
    // release is downloaded and applied before the recorder starts and the window shows,
    // with the updating screen up meanwhile, and the updater opens the new version's
    // window, as this one was asked to open. Opened with the recorder running, nothing is
    // applied on its own: the window downloads the update and offers it. Releases slow to
    // answer: the window opens as ever.
    let cold = asked.is_some() && automatic && !updated && link::look().is_none();
    application().run(move |cx: &mut App| {
        if cold || shown("updating") {
            look_first(cx, page, looked_at, asked, arguments);
        } else {
            open(cx, page, looked_at, asked, None);
        }
        if !looked_at {
            cx.activate(true);
        }
    });
}

/// A cold start's look for an update, with the updating screen up: the update applied and
/// the viewer ended for the updater, or the screen swapped for the window. With
/// `ECHO_SHOW=updating`, the screen alone, going through its stages without a look.
fn look_first(
    cx: &mut App,
    page: Page,
    looked_at: bool,
    asked: Option<UnboundedReceiver<Asked>>,
    arguments: Vec<String>,
) {
    let (display_id, _) = place::opening(cx);
    let opening = cx.open_window(updating::options(display_id, !looked_at, cx), |_, cx| {
        cx.new(|_| Updating::new())
    });
    cx.spawn(async move |cx| {
        let screen = match opening.await {
            Ok(screen) => Some(screen),
            Err(e) => {
                eprintln!("the updating screen could not be opened: {e}");
                None
            }
        };
        let tell = |heard: Heard, cx: &mut AsyncApp| {
            if let Some(screen) = screen {
                let _ = screen.update(cx, |screen, _, cx| {
                    screen.hear(heard);
                    cx.notify();
                });
            }
        };
        if looked_at {
            // As a look would go: an answer, a download, the hand-over.
            let executor = cx.background_executor().clone();
            let timer = |ms| executor.timer(Duration::from_millis(ms));
            timer(2000).await;
            tell(Heard::Named(env!("CARGO_PKG_VERSION").into()), cx);
            for share in (0..=100).step_by(4) {
                timer(120).await;
                tell(Heard::Down(share), cx);
            }
            if let Some(screen) = screen {
                let _ = screen.update(cx, |screen, _, cx| {
                    screen.installing();
                    cx.notify();
                });
            }
            return;
        }
        // The look blocks, so it runs off this thread and what it says is passed back.
        let (said, mut heard) = futures::channel::mpsc::unbounded();
        let looking = cx.background_spawn(async move {
            update::fetch_cold_telling(|heard| {
                let _ = said.unbounded_send(heard);
            });
            update::waiting().is_some()
        });
        while let Some(heard) = heard.next().await {
            tell(heard, cx);
        }
        if looking.await {
            if let Some(screen) = screen {
                let _ = screen.update(cx, |screen, _, cx| {
                    screen.installing();
                    cx.notify();
                });
            }
            let applying = cx.background_spawn(async move {
                let again: Vec<&str> = arguments.iter().map(String::as_str).collect();
                update::apply(&again, false)
            });
            if applying.await.is_ok() {
                cx.update(|cx| cx.quit());
                return;
            }
        }
        cx.update(|cx| open(cx, page, looked_at, asked, screen.map(Into::into)));
    })
    .detach();
}

/// Opens the window, and once it is open closes `screen`, the updating screen it takes the
/// place of. The app ends when the last window closes.
fn open(
    cx: &mut App,
    page: Page,
    looked_at: bool,
    asked: Option<UnboundedReceiver<Asked>>,
    screen: Option<AnyWindowHandle>,
) {
    // Where it was last closed, and as big.
    let (display_id, window_bounds) = place::opening(cx);
    let opening = cx.open_window(
        WindowOptions {
            focus: !looked_at,
            window_bounds: Some(window_bounds),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some("Echo".into()),
                // The top bar is the title bar.
                appears_transparent: true,
                ..Default::default()
            }),
            window_min_size: Some(size(px(place::SMALLEST.0), px(place::SMALLEST.1))),
            app_id: Some("Echo".to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            // Kept as it closes: once closed, where it was can no longer be asked.
            window.on_window_should_close(cx, |window, cx| {
                place::keep(window, cx);
                true
            });
            cx.new(|cx| Viewer::new(page, window, cx))
        },
    );
    cx.spawn(async move |cx| {
        let window = match opening.await {
            Ok(window) => window,
            Err(e) => {
                eprintln!("the window could not be opened: {e}");
                return;
            }
        };
        // Only now: closing the last window would end the app.
        if let Some(screen) = screen {
            let _ = screen.update(cx, |_, screen, _| screen.remove_window());
        }
        let Some(mut asked) = asked else {
            return;
        };
        while let Some(asked) = asked.next().await {
            match asked {
                Asked::Show => {
                    let _ = window.update(cx, |_, window, _| {
                        if let Some(window) = player::own_window(window) {
                            link::come_forward(window);
                        }
                    });
                }
                // Exit on the tray icon, which stops the recorder too: a recorder
                // started to take its place is called off.
                Asked::Close => cx.update(|cx| {
                    place::keep_all(cx);
                    link::call_off_restart();
                    cx.quit()
                }),
            }
        }
    })
    .detach();
    // Closing the window ends the viewer and leaves the recorder, and its tray icon,
    // running, unless the settings say the recorder goes too (Quit on Close). A
    // window opened to be looked at never stops the user's recorder.
    cx.on_window_closed(move |cx, _| {
        if cx.windows().is_empty() {
            // A recorder started to take the running one's place carries on without
            // the viewer, unless the recorder goes too.
            if !looked_at && system::quits_on_close(&Config::load(&Config::path())) {
                link::call_off_restart();
                link::stop();
            }
            cx.quit();
        }
    })
    .detach();
}
