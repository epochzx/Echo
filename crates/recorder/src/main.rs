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
use replay_core::control::{RELOAD, Status, is_ours};
use replay_core::library::{ClipTime, Library};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::SetEvent;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
};
use windows::core::BOOL;

use crate::clock::SECOND;
use crate::control::Control;
use crate::recorder::{Clip, Recorder};

const USAGE: &str = "usage: replay-recorder          record until stopped
       replay-recorder clip     save a clip from the running recorder
       replay-recorder reload   have the running recorder read the settings again
       replay-recorder stop     stop the running recorder";

/// Triggers closer together than this make one clip, as in Medal.
const CLIP_COOLDOWN: Duration = Duration::from_secs(1);

/// How often the recorder looks at which app is in front.
const LOOK: Duration = Duration::from_secs(1);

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
        ["reload"] => signal(RELOAD),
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
    let mut config = Config::load(&Config::path())?;
    let Some(control) = Control::claim()? else {
        return Err("replay-recorder is already running".into());
    };
    com::enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };

    let mut recorder = Recorder::start(&config.capture, &config.audio)?;
    let mut library = Library::new(&config.library_dir);
    keys::listen(config.hotkeys.clip, control.clip)?;
    STOP.store(control.stop.0 as isize, Ordering::Release);
    unsafe { SetConsoleCtrlHandler(Some(on_console_signal), true)? };

    // The last app in front that is not part of this one: where a clip is filed.
    let mut app = Front::default();
    app.look();
    announce(&recorder, &config, &library);
    control.publish(&status(&recorder, &config, &app.name));

    let (clips, saver) = start_saver();
    let mut last_clip: Option<Instant> = None;
    let mut last_look = Instant::now();
    loop {
        let woken = wait(
            &[control.clip, control.stop, control.reload],
            LOOK.saturating_sub(last_look.elapsed()),
        );
        if last_look.elapsed() >= LOOK || matches!(woken, Wake::Event(0)) {
            last_look = Instant::now();
            if app.look() {
                control.publish(&status(&recorder, &config, &app.name));
            }
        }
        match woken {
            Wake::Event(0) => {
                if last_clip.is_some_and(|at| at.elapsed() < CLIP_COOLDOWN) {
                    continue;
                }
                last_clip = Some(Instant::now());
                match recorder.clip() {
                    Ok(clip) if clip.frames.is_empty() => println!("nothing recorded yet"),
                    Ok(clip) => {
                        let _ = clips.send((library.clip_path(&app.name, &local_time()), clip));
                    }
                    Err(e) => eprintln!("clip not saved: {e}"),
                }
            }
            Wake::Event(2) => {
                let changed = match Config::load(&Config::path()) {
                    Ok(changed) if changed != config => changed,
                    Ok(_) => continue,
                    Err(e) => {
                        eprintln!("settings not applied: {e}");
                        continue;
                    }
                };
                if changed.capture != config.capture || changed.audio != config.audio {
                    // The new recording starts before the old one stops, so settings that
                    // cannot be recorded with leave the old one running.
                    match Recorder::start(&changed.capture, &changed.audio) {
                        Ok(started) => std::mem::replace(&mut recorder, started).stop(),
                        Err(e) => {
                            eprintln!("settings not applied: {e}");
                            continue;
                        }
                    }
                }
                keys::rebind(changed.hotkeys.clip);
                library = Library::new(&changed.library_dir);
                config = changed;
                announce(&recorder, &config, &library);
                control.publish(&status(&recorder, &config, &app.name));
            }
            Wake::Event(_) | Wake::Failed => break,
            Wake::Messages => pump_messages(),
            Wake::Nothing => {}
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

fn announce(recorder: &Recorder, config: &Config, library: &Library) {
    println!("recording {}", recorder.describe());
    println!("sound: {}", recorder.sound());
    println!(
        "{} saves the last {} s under {}",
        config.hotkeys.clip,
        config.capture.clip_seconds,
        library.root().display()
    );
}

fn status(recorder: &Recorder, config: &Config, app: &str) -> Status {
    Status {
        app: app.to_owned(),
        recording: recorder.describe(),
        config: config.clone(),
    }
}

/// The last app in front that is not part of this one, so a clip asked for with the viewer
/// in front is still filed under the game.
struct Front {
    name: String,
    /// The process in front at the last look, whoever it belonged to.
    process: Option<u32>,
}

impl Default for Front {
    fn default() -> Self {
        Self {
            name: "Desktop".to_owned(),
            process: None,
        }
    }
}

impl Front {
    /// Looks at what is in front now. True if the app to file clips under changed. The
    /// process's name is only looked up when a different process has come to the front.
    fn look(&mut self) -> bool {
        let process = foreground::process();
        if process == self.process {
            return false;
        }
        self.process = process;
        match process.and_then(foreground::name_of) {
            Some(name) if !is_ours(&name) && name != self.name => {
                self.name = name;
                true
            }
            _ => false,
        }
    }
}

enum Wake {
    /// The event at this index was set.
    Event(usize),
    /// The thread's message queue has something in it.
    Messages,
    /// The time ran out.
    Nothing,
    Failed,
}

fn wait(events: &[HANDLE], at_most: Duration) -> Wake {
    let woken = unsafe {
        MsgWaitForMultipleObjects(Some(events), false, at_most.as_millis() as u32, QS_ALLINPUT)
    };
    if woken == WAIT_TIMEOUT {
        return Wake::Nothing;
    }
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
