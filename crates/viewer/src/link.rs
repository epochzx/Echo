//! The viewer's side of talking to the recorder: is one running, what does it say about
//! itself, and asking it for things. The names are in `replay_core::control`.

use std::fs::{self, File};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use replay_core::config::Config;
use replay_core::control::{
    INSTANCE, RECORDER_EXE, RELOAD, STATUS, STATUS_HEADER, STATUS_SIZE, Status,
};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Memory::{
    FILE_MAP_READ, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
};
use windows::core::HSTRING;

/// Starts a program with no console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
    let file = format!("{RECORDER_EXE}.exe");
    let beside = viewer.with_file_name(&file);
    let release = viewer
        .parent()
        .and_then(Path::parent)
        .map(|builds| builds.join("release").join(&file));
    let built = |program: &Path| fs::metadata(program).and_then(|file| file.modified()).ok();
    match release {
        Some(release) if built(&release) > built(&beside) => release,
        _ => beside,
    }
}

/// Where a recorder started from here writes what it would have printed.
pub fn log_path() -> PathBuf {
    Config::path().with_file_name("recorder.log")
}

/// Starts the recorder, with no window. It outlives the viewer, which is the point: only
/// the recorder runs while a game is open.
pub fn start() -> io::Result<()> {
    let program = recorder_program(&std::env::current_exe()?);
    let log = log_path();
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    let log = File::create(log)?;
    Command::new(program)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}
