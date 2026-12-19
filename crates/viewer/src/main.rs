// hide console window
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

// checks comma-separated preview flags in env var
fn shown(what: &str) -> bool {
    std::env::var("ECHO_SHOW").is_ok_and(|show| show.split(',').any(|shown| shown == what))
}

fn main() {
    // installer and updater args handled first
    update::take_part();
    let mut page = Page::Clips;
    let mut at_sign_in = false;
    // skips update checks when relaunched by updater
    let mut updated = false;
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    for argument in &arguments {
        match argument.as_str() {
            "settings" => page = Page::Settings,
            system::AT_SIGN_IN => at_sign_in = true,
            // internal updater flag, omitted from usage
            update::UPDATED => updated = true,
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    // record update before possible headless sign-in exit
    if updated {
        whats_new::updated();
    }
    let settings = Config::load(&Config::path());
    let automatic = update::automatic(&settings);
    // headless sign-in: apply cold update if ready, else start recorder and fetch in background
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

    // preview window avoids stealing focus or claiming singleton
    let looked_at = std::env::var_os("ECHO_SHOW").is_some();
    // focus existing instance and exit unless preview window
    let asked = if looked_at {
        None
    } else {
        let Some(asked) = link::claim() else {
            return;
        };
        Some(asked)
    };
    // check cold update before gpui message loop to preserve startup foreground rights
    // brief wait lets exiting recorder finish so cold updates still trigger
    let may_update = asked.is_some() && automatic && !updated;
    let cold = may_update && link::wait_briefly_if_stopping() && link::look().is_none();
    let start = if shown("updating") {
        None
    } else if cold || shown("cold") {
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

// opens updating window for active download, then installs or falls back to viewer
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
                // save window placement before updater restarts process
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

// opens updating window for staged update, then installs or falls back to viewer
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
            // save window placement before updater restarts process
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

// simulated update progress preview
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

fn open<V: Render>(
    cx: &mut App,
    looked_at: bool,
    asked: Option<UnboundedReceiver<Asked>>,
    root: impl FnOnce(&mut gpui::Window, &mut App) -> Entity<V> + 'static,
) -> Task<Option<WindowHandle<V>>> {
    let (display_id, window_bounds) = place::opening(cx);
    let opening = cx.open_window(
        WindowOptions {
            focus: !looked_at,
            window_bounds: Some(window_bounds),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some("Echo".into()),
                // custom top bar acts as titlebar
                appears_transparent: true,
                ..Default::default()
            }),
            window_min_size: Some(size(px(place::SMALLEST.0), px(place::SMALLEST.1))),
            app_id: Some("Echo".to_owned()),
            ..Default::default()
        },
        move |window, cx| {
            // save placement before window closes
            window.on_window_should_close(cx, |window, cx| {
                place::keep(window, cx);
                true
            });
            root(window, cx)
        },
    );
    // quit viewer on close, stopping recorder only if quit-on-close is enabled
    cx.on_window_closed(move |cx, _| {
        if cx.windows().is_empty() {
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
            // tray exit also stops recorder, so cancel pending replacement
            Asked::Close => cx.update(|cx| {
                place::keep_all(cx);
                link::call_off_restart();
                cx.quit()
            }),
        }
    }
}
