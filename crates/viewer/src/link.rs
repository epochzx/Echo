//! The viewer's side of talking to the recorder: is one running, what does it say about
//! itself, asking it for things, and hearing what its tray icon asks of the viewer. The
//! names are in `echo_core::control`.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use echo_core::config::Config;
use echo_core::control::{
    INSTANCE, RECORDER_EXE, RELOAD, REPLACE_CALLED_OFF, STATUS, STATUS_HEADER, STATUS_SIZE, STOP,
    STOPPING, SWITCH, Status, VIEWER, VIEWER_CLOSE, VIEWER_LOOK, VIEWER_SHOW, WANTED, WANTED_SIZE,
    newer_build,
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
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::HSTRING;

use crate::update;

/// Starts a program with no console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How long the recorder is given to stop.
const STOP_PATIENCE: Duration = Duration::from_secs(10);

/// How long a window waits to open for a recorder on its way out, so that opened straight
/// after Exit it is still a cold start and looks for an update. A recorder is gone well
/// within it; one finishing a long file is waited for behind the open window instead.
const OPEN_PATIENCE: Duration = Duration::from_secs(2);

/// How long a recorder on its way out is waited for before the next is started anyway.
const GONE_PATIENCE: Duration = Duration::from_secs(60);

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

/// Hears the recorder say its note has changed ([`VIEWER_LOOK`]), so the open viewer reads
/// it then rather than at its next look: a clip's card shows the moment its key is
/// pressed. Each change told comes once, however many were made since the last.
pub fn told_to_look() -> Option<UnboundedReceiver<()>> {
    let (tell, told) = mpsc::unbounded();
    // Auto-reset: changes made together are one look.
    let event = unsafe { CreateEventW(None, false, false, &HSTRING::from(VIEWER_LOOK)) }.ok()?;
    let event = event.0 as isize;
    std::thread::Builder::new()
        .name("told to look".into())
        .spawn(move || {
            let event = HANDLE(event as _);
            while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                if tell.unbounded_send(()).is_err() {
                    break;
                }
            }
            let _ = unsafe { CloseHandle(event) };
        })
        .ok()?;
    Some(told)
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

/// Why a recorder that did not start did not, on one line, from its `log`. One that ends
/// at once prints only why (a settings file it cannot read runs to a few lines, with the
/// file's own line shown under a `|`, which is left out); one that got further prints
/// what it records first, and why last. `None` when it printed nothing.
pub fn why_not_started(log: &str) -> Option<String> {
    let lines: Vec<&str> = log
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        // The settings file's own line, as TOML shows it: `37 | key = value`, `|  ^^^`.
        .filter(|line| {
            !line
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start()
                .starts_with('|')
        })
        .collect();
    match lines.len() {
        0 => None,
        1..=3 => Some(lines.join(": ")),
        _ => lines.last().map(|line| (*line).to_owned()),
    }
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

/// Opens the log for a recorder started in another's place, after what that one wrote:
/// its record is kept whole however often a window is opened. Begun anew only past
/// [`LOG_LIMIT`]. Opened to append, so what the one going still writes and what the new
/// one writes once it has gone both land at the end; the new one marks where it begins.
fn go_on_log(log: &Path) -> io::Result<File> {
    if fs::metadata(log).is_ok_and(|file| file.len() > LOG_LIMIT) {
        return begin_log(log);
    }
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    OpenOptions::new().create(true).append(true).open(log)
}

/// Starts the recorder, with no window. It outlives the viewer, which is the point: only
/// the recorder runs while a game is open. Exit on its tray icon stops it, and so does
/// closing the viewer's window with Quit on Close on ([`stop`]).
pub fn start() -> io::Result<()> {
    spawn(begin_log(&log_path())?, &[]).map(drop)
}

/// Starts the recorder once one on its way out has gone: started beside it, the new one
/// finds a recorder running and leaves. What an open window starts its recorder with.
pub fn start_once_gone() -> io::Result<()> {
    wait_while_named(STOPPING, GONE_PATIENCE);
    start()
}

/// If a recorder is already shutting down (after Exit on its tray icon or Quit on Close),
/// waits for it to finish exiting before checking whether one is running. Returns at once
/// when no recorder is stopping. ⚠️ Only where no window is about to open: nothing shows
/// for as long as this waits.
pub fn wait_if_stopping() {
    wait_while_named(STOPPING, STOP_PATIENCE);
}

/// The same before a window opens, for no longer than a window may be late
/// (`OPEN_PATIENCE`). True if no recorder is on its way out any more.
pub fn wait_briefly_if_stopping() -> bool {
    wait_while_named(STOPPING, OPEN_PATIENCE)
}

/// Whether a recorder is on its way out, told to stop and finishing its files, with none
/// waiting to take its place. One being replaced (`echo-recorder replace`, which a window
/// does to a recorder it did not start) is a recorder running throughout: the next holds
/// its place already, and the top bar goes on saying what is recorded.
pub fn stopping() -> bool {
    named(STOPPING) && !replacing()
}

/// Whether a recorder waits to take the running one's place.
fn replacing() -> bool {
    let name = HSTRING::from(echo_core::control::REPLACING);
    let Ok(handle) = (unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name) }) else {
        return false;
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    true
}

/// What an open window goes by: [`look`], but a recorder on its way out is none running.
/// Taken for one running, it would be gone a moment later with none started in its place.
pub fn seen() -> Option<Option<Status>> {
    if stopping() { None } else { look() }
}

/// Whether anything holds the event of this name.
fn named(event: &str) -> bool {
    let Ok(handle) =
        (unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(event)) })
    else {
        return false;
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    true
}

/// Waits for as long as anything holds the event of this name, `patience` at most. True
/// if nothing holds it any more.
fn wait_while_named(event: &str, patience: Duration) -> bool {
    let started = Instant::now();
    while named(event) {
        if started.elapsed() >= patience {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Lets the next program that asks put its window in front. A process may do that only
/// while it has the window in front or has just been opened by the user, and one about to
/// end hands the right on to whatever opens in its place.
pub fn hand_on_the_front() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Asks the running recorder to stop and waits until it has. True when none is running.
/// A recorder [`restart`] started that is still waiting to take over is called off first.
pub fn stop_and_wait() -> bool {
    call_off_restart();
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

/// Whether a window should start the running recorder again as its own ([`restart`]): one
/// it did not start, that has said what it is doing, with nothing a restart would lose
/// but the desktop kept for clips (`update::may_apply`). Never from a window opened to be
/// looked at, which leaves the user's recorder alone.
pub fn may_adopt(recorder: Option<Option<&Status>>, ours: bool, looked_at: bool) -> bool {
    !ours && !looked_at && matches!(recorder, Some(Some(_))) && update::may_apply(recorder)
}

/// The recorder [`restart`] started, and the event that calls off its wait for the old one
/// to go. The event is held here so a call made before that recorder looks for it is
/// still there when it does.
static REPLACING: Mutex<Option<(Child, isize)>> = Mutex::new(None);

/// Starts a recorder as this viewer's own child to take the running one's place
/// (`echo-recorder replace`): Task Manager shows a program's children in its row, and a
/// recorder started any other way (at sign-in, by the tray icon's window, by a window
/// since closed) in a row of its own. The new one asks the old to stop and takes over the
/// moment it has gone, however long that takes, so there is never a moment with none and
/// the window may close at any time. Only when [`may_adopt`] says so.
pub fn restart() -> io::Result<()> {
    let called_off =
        unsafe { CreateEventW(None, true, false, &HSTRING::from(REPLACE_CALLED_OFF)) }?;
    match spawn(go_on_log(&log_path())?, &["replace"]) {
        Ok(child) => {
            *REPLACING.lock().unwrap_or_else(PoisonError::into_inner) =
                Some((child, called_off.0 as isize));
            Ok(())
        }
        Err(e) => {
            unsafe {
                let _ = CloseHandle(called_off);
            }
            Err(e)
        }
    }
}

/// Before the viewer ends with the recorder (Exit, Quit on Close, an update): a recorder
/// [`restart`] started is called off if it is still waiting to take over, and stopped if
/// it has. Waits for it to end, so it reads the call before the viewer, and the event with
/// it, goes. Returns at once when no restart was made.
pub fn call_off_restart() {
    let Some((child, called_off)) = REPLACING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    else {
        return;
    };
    unsafe {
        let called_off = HANDLE(called_off as _);
        let _ = SetEvent(called_off);
        let ended = || {
            WaitForSingleObject(
                HANDLE(child.as_raw_handle()),
                STOP_PATIENCE.as_millis() as u32,
            ) == WAIT_OBJECT_0
        };
        // Stopped too in case it has taken over; asked again if it took over just as the
        // call was made, before its stop event was there to be set.
        stop();
        if !ended() {
            stop();
            ended();
        }
        let _ = CloseHandle(called_off);
    }
}

fn spawn(log: File, arguments: &[&str]) -> io::Result<Child> {
    let program = recorder_program(&std::env::current_exe()?);
    Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format;

    #[test]
    fn a_recorder_on_its_way_out_is_waited_for_only_so_long() {
        // A name of this test's own: tests run side by side.
        let name = format!("Local\\Echo.Test.Patience.{}", std::process::id());
        // None on its way out: no wait at all.
        let asked = Instant::now();
        assert!(!named(&name));
        assert!(wait_while_named(&name, Duration::from_secs(5)));
        assert!(asked.elapsed() < Duration::from_secs(1));

        // One that takes longer than the patience is not waited out.
        let held = unsafe { CreateEventW(None, true, false, &HSTRING::from(name.as_str())) }
            .expect("an event");
        assert!(named(&name));
        let asked = Instant::now();
        assert!(!wait_while_named(&name, Duration::from_millis(200)));
        assert!(asked.elapsed() >= Duration::from_millis(200));
        assert!(asked.elapsed() < Duration::from_secs(2));

        // One that goes meanwhile ends the wait.
        let held = held.0 as isize;
        let going = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            unsafe {
                let _ = CloseHandle(windows::Win32::Foundation::HANDLE(held as _));
            }
        });
        let asked = Instant::now();
        assert!(wait_while_named(&name, Duration::from_secs(5)));
        assert!(asked.elapsed() < Duration::from_secs(2));
        going.join().unwrap();
        assert!(!named(&name));
    }

    #[test]
    fn why_the_recorder_did_not_start_is_one_line() {
        // A settings file a recorder from before a setting cannot read.
        let log = r"C:\Users\x\AppData\Roaming\Echo\config.toml is not valid: TOML parse error at line 37, column 1
   |
37 | auto_update = false
   | ^^^^^^^^^^^
unknown field `auto_update`, expected `start_minimized` or `quit_on_close`
";
        assert_eq!(
            why_not_started(log).unwrap(),
            r"C:\Users\x\AppData\Roaming\Echo\config.toml is not valid: TOML parse error at line 37, column 1: unknown field `auto_update`, expected `start_minimized` or `quit_on_close`"
        );
        // One that got as far as saying what it records: why is the last line.
        let log = "F7 saves the last 30 s under D:\\Echo\n\
                   pc audio: everything\n\
                   microphone: Mic\n\
                   discord: discord's own sound\n\
                   cannot record: no encoder\n";
        assert_eq!(why_not_started(log).unwrap(), "cannot record: no encoder");
        assert_eq!(why_not_started("\n  \n"), None);
    }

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

    fn status(game: Option<u32>, session: bool) -> Status {
        Status {
            app: if game.is_some() { "Wardogs" } else { "Desktop" }.into(),
            recording: "2560x1440 60 fps".into(),
            whole_display: game.is_none(),
            session,
            game,
            logo: Vec::new(),
            art: String::new(),
            config: Config::default(),
            games: Vec::new(),
            saving: Vec::new(),
        }
    }

    #[test]
    fn a_window_adopts_only_another_idle_recorder() {
        let idle = status(None, false);
        // Started otherwise, keeping only the desktop for clips: started again as its own.
        assert!(may_adopt(Some(Some(&idle)), false, false));
        // Its own already, or a window opened to be looked at: left alone.
        assert!(!may_adopt(Some(Some(&idle)), true, false));
        assert!(!may_adopt(Some(Some(&idle)), false, true));
        // A game open or a session being written: it waits.
        assert!(!may_adopt(
            Some(Some(&status(Some(7), false))),
            false,
            false
        ));
        assert!(!may_adopt(Some(Some(&status(None, true))), false, false));
        // None running, or one that has not said what it is doing yet.
        assert!(!may_adopt(None, false, false));
        assert!(!may_adopt(Some(None), false, false));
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

    #[test]
    fn waiting_on_a_stopping_recorder_returns_as_soon_as_it_goes() {
        let name = format!("Local\\Echo.Test.Stopping.{}", std::process::id());
        // Not stopping: returns at once.
        let started = Instant::now();
        wait_while_named(&name, Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(200));

        // Stopping: waits until the handle closes, then returns at once.
        let event = unsafe { CreateEventW(None, true, true, &HSTRING::from(name.as_str())) }
            .expect("test event");
        let raw = event.0 as isize;
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            unsafe {
                let _ = CloseHandle(HANDLE(raw as _));
            }
        });
        let started = Instant::now();
        wait_while_named(&name, Duration::from_secs(2));
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(1));
        releaser.join().unwrap();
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
