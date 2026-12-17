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
mod explorer;
mod favourites;
mod files;
mod filmstrip;
mod folders;
mod format;
mod gallery;
mod link;
mod logo;
mod mutes;
mod original;
mod place;
mod player;
mod release_notes;
mod saving_audio;
mod settings;
mod sharing;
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
mod whats_new;
mod widgets;
mod work;
mod zoom;

use std::time::Duration;

use echo_core::config::Config;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    AnyWindowHandle, App, AsyncApp, Entity, Task, TitlebarOptions, WindowHandle, WindowOptions,
    prelude::*, px, size,
};
use gpui_platform::application;

use crate::link::Asked;
use crate::update::{ColdDownload, ColdStart, Heard};
use crate::updating::{Shell, Stage};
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
    // Before the window, which may not open until long after an update applied at sign-in.
    if updated {
        whats_new::updated();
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
        link::wait_if_stopping();
        if automatic && !updated && link::look().is_none() {
            update::fetch_cold();
            if update::apply(&[system::AT_SIGN_IN], false).is_ok() {
                update::end();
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
    // Opened cold, the one viewer and with no recorder running (at sign-in too): before
    // GPUI starts its message loop, the releases are looked at. Checking before the
    // message loop keeps Windows' startup foreground right until the window opens, so
    // the updating screen opens in front and never minimised or behind other windows.
    // Nothing newer: the window opens as ever. A newer release, or one downloaded
    // before: the window opens straight away showing it downloaded and handed to the
    // updater, which opens the new version's window as this one was asked to open.
    // Opened with the recorder running, nothing is applied on its own: the window
    // downloads the update and offers it.
    // A recorder on its way out after Exit is given a moment to go, so that this is still
    // a cold start. One that takes longer (finishing a long file) is not waited for with
    // nothing showing: the window opens, starts its recorder once that one has gone, and
    // downloads and offers an update as it does beside a running recorder. Nothing waits
    // where no update would be applied anyway.
    let may_update = asked.is_some() && automatic && !updated;
    let cold = may_update && link::wait_briefly_if_stopping() && link::look().is_none();
    let start = if shown("updating") {
        None
    } else if cold || shown("cold") {
        // `ECHO_SHOW=cold`: a look at a cold start, which from `target` finds nothing
        // and opens the window after its look.
        Some(ColdStart::look())
    } else {
        None
    };
    application().run(move |cx: &mut App| {
        if shown("updating") {
            show_updating(cx, page, looked_at);
        } else {
            match start {
                Some(ColdStart::Downloading(version, download)) => {
                    finish_download(cx, page, looked_at, asked, arguments, version, download);
                }
                Some(ColdStart::Installing(version)) => {
                    finish_install(cx, page, looked_at, asked, arguments, version);
                }
                Some(ColdStart::Nothing) | None => {
                    open(cx, looked_at, asked, move |window, cx| {
                        cx.new(|cx| Viewer::new(page, window, cx))
                    })
                    .detach();
                }
            }
        }
        if !looked_at {
            cx.activate(true);
        }
    });
}

/// Opens the updating window straight away on Downloading, follows the rest of the
/// download, then hands off to the updater or turns into the viewer if it did not apply.
fn finish_download(
    cx: &mut App,
    page: Page,
    looked_at: bool,
    asked: Option<UnboundedReceiver<Asked>>,
    arguments: Vec<String>,
    version: String,
    download: ColdDownload,
) {
    let opening = open(cx, looked_at, asked, move |_, cx| {
        cx.new(|cx| Shell::new(Stage::Downloading(version, 0.), cx))
    });
    cx.spawn(async move |cx| {
        let Some(shell) = opening.await else {
            return;
        };
        let (said, mut heard) = futures::channel::mpsc::unbounded();
        let waiting = cx.background_spawn(async move {
            download.wait(|heard| {
                let _ = said.unbounded_send(heard);
            });
            update::waiting()
        });
        while let Some(heard) = heard.next().await {
            let _ = shell.update(cx, |shell, _, cx| shell.hear(heard, cx));
        }
        if let Some(version) = waiting.await {
            let _ = shell.update(cx, |shell, _, cx| shell.installing(version, cx));
            let applying = cx.background_spawn(async move {
                let again: Vec<&str> = arguments.iter().map(String::as_str).collect();
                update::apply(&again, false)
            });
            if applying.await.is_ok() {
                // Where the window was dragged meanwhile is where the new version's opens.
                cx.update(|cx| {
                    place::keep_all(cx);
                    update::end()
                });
                return;
            }
        }
        let _ = shell.update(cx, |shell, window, cx| shell.show_viewer(page, window, cx));
    })
    .detach();
}

/// Opens the updating window straight away on Installing for an update downloaded earlier,
/// hands off to the updater, or turns into the viewer if it did not apply.
fn finish_install(
    cx: &mut App,
    page: Page,
    looked_at: bool,
    asked: Option<UnboundedReceiver<Asked>>,
    arguments: Vec<String>,
    version: String,
) {
    let opening = open(cx, looked_at, asked, move |_, cx| {
        cx.new(|cx| Shell::new(Stage::Installing(version), cx))
    });
    cx.spawn(async move |cx| {
        let Some(shell) = opening.await else {
            return;
        };
        let applying = cx.background_spawn(async move {
            let again: Vec<&str> = arguments.iter().map(String::as_str).collect();
            update::apply(&again, false)
        });
        if applying.await.is_ok() {
            // Where the window was dragged meanwhile is where the new version's opens.
            cx.update(|cx| {
                place::keep_all(cx);
                update::end()
            });
            return;
        }
        let _ = shell.update(cx, |shell, window, cx| shell.show_viewer(page, window, cx));
    })
    .detach();
}

/// `ECHO_SHOW=updating`: the window opens showing an update, going through its stages
/// without a look, and stays at the hand-over; with `swap` too, it then turns into the
/// viewer, as an update not applied after all does.
fn show_updating(cx: &mut App, page: Page, looked_at: bool) {
    let version = env!("CARGO_PKG_VERSION").to_owned();
    let stage = Stage::Downloading(version.clone(), 0.);
    let opening = open(cx, looked_at, None, |_, cx| {
        cx.new(|cx| Shell::new(stage, cx))
    });
    cx.spawn(async move |cx| {
        let Some(shell) = opening.await else {
            return;
        };
        let executor = cx.background_executor().clone();
        for share in (0..=100).step_by(4) {
            executor.timer(Duration::from_millis(120)).await;
            let _ = shell.update(cx, |shell, _, cx| shell.hear(Heard::Down(share), cx));
        }
        let _ = shell.update(cx, |shell, _, cx| shell.installing(version, cx));
        if shown("swap") {
            executor.timer(Duration::from_millis(1500)).await;
            let _ = shell.update(cx, |shell, window, cx| shell.show_viewer(page, window, cx));
        }
    })
    .detach();
}

/// Opens the window with `root` in it, where it was last closed and as big. The app ends
/// when it closes. The window once open, or `None`.
fn open<V: Render>(
    cx: &mut App,
    looked_at: bool,
    asked: Option<UnboundedReceiver<Asked>>,
    root: impl FnOnce(&mut gpui::Window, &mut App) -> Entity<V> + 'static,
) -> Task<Option<WindowHandle<V>>> {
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
            root(window, cx)
        },
    );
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
    cx.spawn(async move |cx| {
        let window = match opening.await {
            Ok(window) => window,
            Err(e) => {
                eprintln!("the window could not be opened: {e}");
                return None;
            }
        };
        if !looked_at {
            let _ = window.update(cx, |_, window, _| {
                if let Some(window) = player::own_window(window) {
                    link::come_forward(window);
                }
            });
        }
        if let Some(asked) = asked {
            cx.spawn(async move |cx| hear(window.into(), asked, cx).await)
                .detach();
        }
        Some(window)
    })
}

/// Does what the open window is asked from outside: come to the front, or close.
async fn hear(window: AnyWindowHandle, mut asked: UnboundedReceiver<Asked>, cx: &mut AsyncApp) {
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
}
