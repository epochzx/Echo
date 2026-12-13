//! The viewer's side of talking to the recorder: is one running, what does it say about
//! itself, asking it for things, and hearing what its tray icon asks of the viewer. The
//! names are in `echo_core::control`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use echo_core::config::Config;
use echo_core::control::{
    INSTANCE, RECORDER_EXE, RELOAD, STATUS, STATUS_HEADER, STATUS_SIZE, STOP, SWITCH, Status,
    VIEWER, VIEWER_CLOSE, VIEWER_SHOW, WANTED, WANTED_SIZE, newer_build,
};
use futures::channel::mpsc::{self, UnboundedReceiver};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenMutexW,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::HSTRING;

/// Starts a program with no console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How long the recorder is given to stop.
const STOP_PATIENCE: Duration = Duration::from_secs(10);

/// How long the log grows across recorders started again before it is begun anew.
const LOG_LIMIT: u64 = 4 << 20;

/// What another program asks of the open viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// To come to the front: Open Echo on the tray icon, or the viewer opened again.
    Show,
    /// To close: Exit on the tray icon.
    Close,
}

/// Becomes the one open viewer, and hears what is asked of it from then on. `None` if a
/// viewer is open already: that one has been asked to come to the front instead.
pub fn claim() -> Option<UnboundedReceiver<Asked>> {
    let (asked, heard) = mpsc::unbounded();
    unsafe {
        // Held and never let go: it goes when the viewer does.
        let instance = CreateMutexW(None, false, &HSTRING::from(VIEWER));
        if instance.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            // Being opened by the user lets this process put a window in front. This
            // hands that on to the viewer already open.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            signal(VIEWER_SHOW);
            return None;
        }
        // Auto-reset: each signal is one request.
        let show = CreateEventW(None, false, false, &HSTRING::from(VIEWER_SHOW));
        let close = CreateEventW(None, false, false, &HSTRING::from(VIEWER_CLOSE));
        if let (Ok(show), Ok(close)) = (show, close) {
            let events = [show.0 as isize, close.0 as isize];
            let waiting = std::thread::Builder::new()
                .name("asked".into())
                .spawn(move || {
                    let events = events.map(|event| HANDLE(event as _));
                    loop {
                        let woken = WaitForMultipleObjects(&events, false, INFINITE);
                        let wanted = match woken.0.checked_sub(WAIT_OBJECT_0.0) {
                            Some(0) => Asked::Show,
                            Some(1) => Asked::Close,
                            _ => break,
                        };
                        if asked.unbounded_send(wanted).is_err() {
                            break;
                        }
                    }
                });
            if let Err(e) = waiting {
                eprintln!("the viewer will not hear the tray icon: {e}");
            }
        }
    }
    Some(heard)
}

/// Puts the viewer's window in front of the others, out of the taskbar if it was there.
/// Windows allows it because whoever asked handed on its right to (the tray icon's click,
/// or the user opening the viewer again); where it does not, the taskbar button flashes.
///
/// GPUI's `activate_window` is not used: it sends a keypress of its own to be let in
/// front, and nothing here sends input.
pub fn come_forward(window: HWND) {
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
    }
}

/// What the running recorder says about itself, or `None` if none is running. The inner
/// `None` is a recorder that has not said anything yet.
///
/// Nothing is kept open between calls: shared memory held here would outlive the recorder
/// and go on saying it runs.
pub fn look() -> Option<Option<Status>> {
    unsafe {
        let instance =
            OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(INSTANCE)).ok()?;
        let _ = CloseHandle(instance);

        let Ok(memory) = OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(STATUS)) else {
            return Some(None);
        };
        let view = MapViewOfFile(memory, FILE_MAP_READ, 0, 0, STATUS_SIZE);
        let status = if view.Value.is_null() {
            None
        } else {
            let status = read(view.Value.cast());
            let _ = UnmapViewOfFile(view);
            status
        };
        let _ = CloseHandle(memory);
        Some(status)
    }
}

/// Copies the status out. The counter at the front is odd while the recorder is rewriting
/// the text, and moves on when it has, so a copy is kept only if the counter was even and
/// still the same afterwards.
unsafe fn read(memory: *const u8) -> Option<Status> {
    unsafe {
        let counter = &*memory.cast::<AtomicU32>();
        let length = &*memory.add(4).cast::<AtomicU32>();
        for _ in 0..8 {
            let before = counter.load(Ordering::Acquire);
            if before % 2 == 1 {
                std::thread::yield_now();
                continue;
            }
            let length = (length.load(Ordering::Acquire) as usize).min(STATUS_SIZE - STATUS_HEADER);
            let text = std::slice::from_raw_parts(memory.add(STATUS_HEADER), length).to_vec();
            if counter.load(Ordering::Acquire) == before {
                return Status::decode(&text);
            }
        }
        None
    }
}

/// Asks the running recorder to read the settings file again. False if none is running.
pub fn reload() -> bool {
    signal(RELOAD)
}

/// Asks the running recorder to stop, as Exit on its tray icon does. False if none is
/// running.
pub fn stop() -> bool {
    signal(STOP)
}

/// Asks the running recorder to clip another of the games that are open: the one with
/// this process id, as its status lists it. False if none is running.
pub fn switch_to(process: u32) -> bool {
    unsafe {
        let Ok(memory) = OpenFileMappingW(FILE_MAP_WRITE.0, false, &HSTRING::from(WANTED)) else {
            return false;
        };
        let view = MapViewOfFile(memory, FILE_MAP_WRITE, 0, 0, WANTED_SIZE);
        let named = !view.Value.is_null();
        if named {
            (*view.Value.cast::<AtomicU32>()).store(process, Ordering::Release);
            let _ = UnmapViewOfFile(view);
        }
        let _ = CloseHandle(memory);
        named && signal(SWITCH)
    }
}

fn signal(event: &str) -> bool {
    unsafe {
        let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(event)) else {
            return false;
        };
        let set = SetEvent(handle).is_ok();
        let _ = CloseHandle(handle);
        set
    }
}

/// The recorder to start for the viewer at `viewer`: the one beside it, or the one in the
/// `release` folder next to the viewer's own, whichever was built last. The viewer runs
/// from the ordinary build and the recorder is at its best in the release build.
fn recorder_program(viewer: &Path) -> PathBuf {
    newer_build(viewer, RECORDER_EXE, "release")
}

/// Where a recorder started from here writes what it would have printed.
pub fn log_path() -> PathBuf {
    Config::folder().join("recorder.log")
}

/// Begins the log a recorder about to start writes to, keeping the last one's beside it
/// (`recorder.previous.log`): a friend's recording that failed is often only reported
/// after the recorder was started again.
fn begin_log(log: &Path) -> io::Result<File> {
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    // None yet, or one still held by a recorder on its way out: the new log begins anyway.
    let _ = fs::rename(log, log.with_extension("previous.log"));
    File::create(log)
}

/// Opens the log for a recorder started again in another's place, after what that one
/// wrote: its record is kept whole however often a window is opened. Begun anew only
/// past [`LOG_LIMIT`].
fn go_on_log(log: &Path) -> io::Result<File> {
    if fs::metadata(log).is_ok_and(|file| file.len() > LOG_LIMIT) {
        return begin_log(log);
    }
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    writeln!(file, "--- started again by the window, to be its own ---")?;
    Ok(file)
}

/// Starts the recorder, with no window. It outlives the viewer, which is the point: only
/// the recorder runs while a game is open. Exit on its tray icon stops it, and so does
/// closing the viewer's window with Quit on Close on ([`stop`]).
pub fn start() -> io::Result<()> {
    spawn(begin_log(&log_path())?)
}

/// Asks the running recorder to stop and waits until it has. True when none is running.
pub fn stop_and_wait() -> bool {
    if !stop() {
        return look().is_none();
    }
    let asked = Instant::now();
    while asked.elapsed() < STOP_PATIENCE {
        if look().is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Stops the running recorder and starts another as this viewer's own child: Task Manager
/// shows a program's children in its row, and shows a recorder started any other way (at
/// sign-in, by the tray icon's window, by a window since closed) in a row of its own.
/// Only for a recorder with nothing to lose (`update::may_apply`). `Ok(false)` when the
/// recorder did not stop in time and is left running.
pub fn restart() -> io::Result<bool> {
    if !stop_and_wait() {
        return Ok(false);
    }
    spawn(go_on_log(&log_path())?)?;
    Ok(true)
}

fn spawn(log: File) -> io::Result<()> {
    let program = recorder_program(&std::env::current_exe()?);
    Command::new(program)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format;

    #[test]
    fn the_last_recorders_log_is_kept() {
        let folder = std::env::temp_dir().join(format!("echo-log-test-{}", std::process::id()));
        let log = folder.join("recorder.log");
        let previous = folder.join("recorder.previous.log");
        let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();

        // The first start: no folder yet, and nothing to keep.
        io::Write::write_all(&mut begin_log(&log).unwrap(), b"first").unwrap();
        assert!(!previous.exists());
        io::Write::write_all(&mut begin_log(&log).unwrap(), b"second").unwrap();
        assert_eq!(
            (read(&log), read(&previous)),
            ("second".into(), "first".into())
        );
        // Only the one before is kept.
        begin_log(&log).unwrap();
        assert_eq!(
            (read(&log), read(&previous)),
            (String::new(), "second".into())
        );

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_recorder_started_again_writes_after_the_last_ones_log() {
        let folder =
            std::env::temp_dir().join(format!("echo-log-again-test-{}", std::process::id()));
        let log = folder.join("recorder.log");
        let previous = folder.join("recorder.previous.log");
        let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();

        io::Write::write_all(&mut begin_log(&log).unwrap(), b"first\n").unwrap();
        io::Write::write_all(&mut go_on_log(&log).unwrap(), b"again\n").unwrap();
        let both = read(&log);
        assert!(
            both.starts_with("first\n") && both.ends_with("again\n"),
            "{both}"
        );
        assert!(!previous.exists());
        // Past the limit, it is begun anew and the long one kept as the one before.
        fs::write(&log, vec![b'x'; LOG_LIMIT as usize + 1]).unwrap();
        io::Write::write_all(&mut go_on_log(&log).unwrap(), b"fresh").unwrap();
        assert_eq!(read(&log), "fresh");
        assert_eq!(fs::metadata(&previous).unwrap().len(), LOG_LIMIT + 1);

        fs::remove_dir_all(&folder).unwrap();
    }

    /// Prints what the top bar would say of the recorder that is running, for checking
    /// the two against each other with no window:
    /// `cargo test -p echo-viewer says_of_the_running_recorder -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a recorder running"]
    fn what_the_top_bar_says_of_the_running_recorder() {
        let status = look()
            .expect("a recorder running")
            .expect("its status note");
        let (state, game) = format::clipping(Some(&status));
        println!(
            "top bar: {state} {} (session: {}, a game played: {:?})",
            game.unwrap_or_default(),
            status.session,
            format::played(Some(&status))
        );
    }
}
