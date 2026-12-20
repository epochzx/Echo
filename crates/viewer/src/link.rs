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

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// max wait for recorder shutdown
const STOP_PATIENCE: Duration = Duration::from_secs(10);

// max wait before opening window for exiting recorder
const OPEN_PATIENCE: Duration = Duration::from_secs(2);

// max wait for exiting recorder before spawning replacement
const GONE_PATIENCE: Duration = Duration::from_secs(60);

// max log size before rotating on restart
const LOG_LIMIT: u64 = 4 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Show,
    Close,
}

// claims single-instance mutex and listens for tray commands, none if already open
pub fn claim() -> Option<UnboundedReceiver<Asked>> {
    let (asked, heard) = mpsc::unbounded();
    unsafe {
        // intentionally leaked for process lifetime
        let instance = CreateMutexW(None, false, &HSTRING::from(VIEWER));
        if instance.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            // grant foreground rights to existing viewer instance
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            signal(VIEWER_SHOW);
            return None;
        }
        // auto-reset events, one signal per request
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

// notifies when recorder updates shared status
pub fn told_to_look() -> Option<UnboundedReceiver<()>> {
    let (tell, told) = mpsc::unbounded();
    // auto-reset coalesces concurrent updates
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

// restores and focuses window without gpui activate_window, which injects synthetic input
pub fn come_forward(window: HWND) {
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
    }
}

// reads recorder status, none if not running, inner none if not yet written
// handles closed after each read so shared memory does not outlive recorder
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

// seqlock read, odd counter means write in progress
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

pub fn reload() -> bool {
    signal(RELOAD)
}

pub fn stop() -> bool {
    signal(STOP)
}

// requests recorder switch to given process id or desktop sentinel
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

// picks newest recorder binary beside viewer or in sibling release dir
fn recorder_program(viewer: &Path) -> PathBuf {
    newer_build(viewer, RECORDER_EXE, "release")
}

pub fn log_path() -> PathBuf {
    Config::folder().join("recorder.log")
}

// extracts one-line failure reason from recorder log
pub fn why_not_started(log: &str) -> Option<String> {
    let lines: Vec<&str> = log
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        // drop toml error snippet lines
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

// rotates current log to previous and opens fresh log
fn begin_log(log: &Path) -> io::Result<File> {
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    // ignore if missing or still held by exiting recorder
    let _ = fs::rename(log, log.with_extension("previous.log"));
    File::create(log)
}

// appends to existing log across restarts until size limit
fn go_on_log(log: &Path) -> io::Result<File> {
    if fs::metadata(log).is_ok_and(|file| file.len() > LOG_LIMIT) {
        return begin_log(log);
    }
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    OpenOptions::new().create(true).append(true).open(log)
}

// spawns detached recorder process
pub fn start() -> io::Result<()> {
    spawn(begin_log(&log_path())?, &[]).map(drop)
}

// waits for exiting recorder before spawning new one
pub fn start_once_gone() -> io::Result<()> {
    wait_while_named(STOPPING, GONE_PATIENCE);
    start()
}

// blocks up to stop patience while recorder exits, do not call before opening window
pub fn wait_if_stopping() {
    wait_while_named(STOPPING, STOP_PATIENCE);
}

// brief wait before opening window, true if no recorder is stopping
pub fn wait_briefly_if_stopping() -> bool {
    wait_while_named(STOPPING, OPEN_PATIENCE)
}

// true when recorder is exiting without replacement waiting
pub fn stopping() -> bool {
    named(STOPPING) && !replacing()
}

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

// reads status, treating exiting recorder as not running
pub fn seen() -> Option<Option<Status>> {
    if stopping() { None } else { look() }
}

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

// waits until named event handle closes, true if gone within patience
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

// grants foreground window permission to next process
pub fn hand_on_the_front() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

// cancels pending restart, stops recorder, and waits for exit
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

// true when idle unowned recorder can be replaced as child process
pub fn may_adopt(recorder: Option<Option<&Status>>, ours: bool, looked_at: bool) -> bool {
    !ours && !looked_at && matches!(recorder, Some(Some(_))) && update::may_apply(recorder)
}

// pending replacement child and cancel event handle
static REPLACING: Mutex<Option<(Child, isize)>> = Mutex::new(None);

// spawns replacement recorder as child process to group under viewer in task manager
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

// cancels or stops pending replacement recorder and waits for exit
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
        // also signal stop in case replacement already took over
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
        // unique per-process name for parallel tests
        let name = format!("Local\\Echo.Test.Patience.{}", std::process::id());
        let asked = Instant::now();
        assert!(!named(&name));
        assert!(wait_while_named(&name, Duration::from_secs(5)));
        assert!(asked.elapsed() < Duration::from_secs(1));

        let held = unsafe { CreateEventW(None, true, false, &HSTRING::from(name.as_str())) }
            .expect("an event");
        assert!(named(&name));
        let asked = Instant::now();
        assert!(!wait_while_named(&name, Duration::from_millis(200)));
        assert!(asked.elapsed() >= Duration::from_millis(200));
        assert!(asked.elapsed() < Duration::from_secs(2));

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

        io::Write::write_all(&mut begin_log(&log).unwrap(), b"first").unwrap();
        assert!(!previous.exists());
        io::Write::write_all(&mut begin_log(&log).unwrap(), b"second").unwrap();
        assert_eq!(
            (read(&log), read(&previous)),
            ("second".into(), "first".into())
        );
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
            waiting: String::new(),
        }
    }

    #[test]
    fn a_window_adopts_only_another_idle_recorder() {
        let idle = status(None, false);
        assert!(may_adopt(Some(Some(&idle)), false, false));
        assert!(!may_adopt(Some(Some(&idle)), true, false));
        assert!(!may_adopt(Some(Some(&idle)), false, true));
        assert!(!may_adopt(
            Some(Some(&status(Some(7), false))),
            false,
            false
        ));
        assert!(!may_adopt(Some(Some(&status(None, true))), false, false));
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
        fs::write(&log, vec![b'x'; LOG_LIMIT as usize + 1]).unwrap();
        io::Write::write_all(&mut go_on_log(&log).unwrap(), b"fresh").unwrap();
        assert_eq!(read(&log), "fresh");
        assert_eq!(fs::metadata(&previous).unwrap().len(), LOG_LIMIT + 1);

        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn waiting_on_a_stopping_recorder_returns_as_soon_as_it_goes() {
        let name = format!("Local\\Echo.Test.Stopping.{}", std::process::id());
        let started = Instant::now();
        wait_while_named(&name, Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(200));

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

    #[test]
    #[ignore = "needs a recorder running"]
    fn what_the_top_bar_says_of_the_running_recorder() {
        let status = look()
            .expect("a recorder running")
            .expect("its status note");
        let (state, game) = format::clipping(Some(&status));
        println!(
            "top bar: {state} {} (session: {}, a game played: {})",
            game.unwrap_or_default(),
            status.session,
            status.game.is_some()
        );
    }
}
