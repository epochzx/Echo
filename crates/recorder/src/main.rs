//! The background process that runs while a game is open.

mod aac;
mod audio;
mod buffer;
mod capture;
mod clip;
mod clock;
mod com;
mod control;
mod convert;
mod encoder;
mod foreground;
mod gpu;
mod keys;
mod mp4;
mod recorder;
mod timeline;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use replay_core::config::Config;
use replay_core::library::{ClipTime, Library};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{INFINITE, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
};
use windows::core::BOOL;

use crate::clock::SECOND;
use crate::control::Control;
use crate::recorder::{Clip, Recorder};

const USAGE: &str = "usage: replay-recorder          record until stopped
       replay-recorder clip     save a clip from the running recorder
       replay-recorder stop     stop the running recorder";

/// Triggers closer together than this make one clip, as in Medal.
const CLIP_COOLDOWN: Duration = Duration::from_secs(1);

/// The stop event, for the console handler, which Windows calls on a thread of its own.
static STOP: AtomicIsize = AtomicIsize::new(0);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => record(),
        ["clip"] => signal(control::CLIP),
        ["stop"] => signal(control::STOP),
        _ => Err(USAGE.into()),
    }
}

fn signal(event: &str) -> Result<(), Box<dyn Error>> {
    if control::signal(event)? {
        Ok(())
    } else {
        Err("replay-recorder is not running".into())
    }
}

fn record() -> Result<(), Box<dyn Error>> {
    let config = Config::load(&Config::path())?;
    let Some(control) = Control::claim()? else {
        return Err("replay-recorder is already running".into());
    };
    com::enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };

    let recorder = Recorder::start(&config.capture, &config.audio)?;
    let library = Library::new(&config.library_dir);
    keys::listen(config.hotkeys.clip, control.clip)?;
    STOP.store(control.stop.0 as isize, Ordering::Release);
    unsafe { SetConsoleCtrlHandler(Some(on_console_signal), true)? };

    println!("recording {}", recorder.describe());
    println!("sound: {}", recorder.sound());
    println!(
        "{} saves the last {} s under {}",
        config.hotkeys.clip,
        config.capture.clip_seconds,
        library.root().display()
    );

    let (clips, saver) = start_saver();
    let mut last_clip: Option<Instant> = None;
    loop {
        match wait(&[control.clip, control.stop]) {
            Wake::Event(0) => {
                if last_clip.is_some_and(|at| at.elapsed() < CLIP_COOLDOWN) {
                    continue;
                }
                last_clip = Some(Instant::now());
                match recorder.clip() {
                    Ok(clip) if clip.frames.is_empty() => println!("nothing recorded yet"),
                    Ok(clip) => {
                        let app = foreground::app_name().unwrap_or_else(|| "Desktop".to_owned());
                        let _ = clips.send((library.clip_path(&app, &local_time()), clip));
                    }
                    Err(e) => eprintln!("clip not saved: {e}"),
                }
            }
            Wake::Event(_) | Wake::Failed => break,
            Wake::Messages => pump_messages(),
        }
    }

    // Clips already asked for are written before leaving.
    drop(clips);
    let _ = saver.join();
    let stats = recorder.stats();
    println!(
        "stopped: {} frames recorded, {} of them a still screen repeated, {} skipped, {} failed",
        stats.encoded.load(Ordering::Relaxed),
        stats.repeated.load(Ordering::Relaxed),
        stats.skipped.load(Ordering::Relaxed),
        stats.failed.load(Ordering::Relaxed),
    );
    recorder.stop();
    unsafe { MFShutdown()? };
    Ok(())
}

enum Wake {
    /// The event at this index was set.
    Event(usize),
    /// The thread's message queue has something in it.
    Messages,
    Failed,
}

fn wait(events: &[HANDLE]) -> Wake {
    let woken = unsafe { MsgWaitForMultipleObjects(Some(events), false, INFINITE, QS_ALLINPUT) };
    match woken.0.checked_sub(WAIT_OBJECT_0.0) {
        Some(index) if (index as usize) < events.len() => Wake::Event(index as usize),
        Some(index) if index as usize == events.len() => Wake::Messages,
        _ => Wake::Failed,
    }
}

fn pump_messages() {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
    }
}

/// Ctrl+C, or the console window closing.
unsafe extern "system" fn on_console_signal(_kind: u32) -> BOOL {
    let _ = unsafe { SetEvent(HANDLE(STOP.load(Ordering::Acquire) as _)) };
    true.into()
}

/// Writing a clip takes a moment, so it happens off the thread that hears the hotkey.
fn start_saver() -> (Sender<(PathBuf, Clip)>, JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel::<(PathBuf, Clip)>();
    let thread = std::thread::Builder::new()
        .name("clip saver".into())
        .spawn(move || {
            com::enter_apartment();
            for (path, clip) in receiver {
                match save(&path, &clip) {
                    Ok(line) => println!("{line}"),
                    Err(e) => eprintln!("clip not saved to {}: {e}", path.display()),
                }
            }
        })
        .expect("spawning a thread");
    (sender, thread)
}

fn save(path: &Path, clip: &Clip) -> Result<String, Box<dyn Error>> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let written = clip.write(path)?;
    Ok(format!(
        "saved {} ({:.1} s, {} MB, {})",
        path.display(),
        written.duration as f64 / SECOND as f64,
        std::fs::metadata(path)?.len() / 1_000_000,
        match written.sound_tracks {
            0 => "no sound".to_owned(),
            1 => "1 sound track".to_owned(),
            tracks => format!("{tracks} sound tracks"),
        },
    ))
}

fn local_time() -> ClipTime {
    let now = unsafe { GetLocalTime() };
    ClipTime {
        year: now.wYear,
        month: now.wMonth,
        day: now.wDay,
        hour: now.wHour,
        minute: now.wMinute,
        second: now.wSecond,
        millisecond: now.wMilliseconds,
    }
}
