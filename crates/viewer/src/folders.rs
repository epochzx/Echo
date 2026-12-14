//! Hears the library's clip folders change (`ReadDirectoryChangesW`), so the gallery
//! reads them again the moment a clip comes, goes or is renamed, not at a look every few
//! seconds. Only names are heard: a file growing (a session being recorded whole) wakes
//! nothing. Changes that come together are told as one.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::HSTRING;

/// How long after a change others are waited for, to be told with it: a save, a trim
/// or a copy in Explorer is several.
const SETTLE: Duration = Duration::from_millis(150);
/// Bytes Windows may gather changes in between two reads of them. Past it they are
/// lost, and the folders are read again whole.
const GATHERED: usize = 64 << 10;
const HEARD: FILE_NOTIFY_CHANGE =
    FILE_NOTIFY_CHANGE(FILE_NOTIFY_CHANGE_FILE_NAME.0 | FILE_NOTIFY_CHANGE_DIR_NAME.0);

/// Folders being listened to, for as long as this is kept.
pub struct Watch {
    /// Set to have the thread end. Kept as a number, which crosses threads.
    stop: isize,
    /// Cleared by the thread when it can no longer hear them (a drive unplugged).
    hearing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Listens to each of `folders` and what is in them, sending on `changed` once for
    /// each run of changes that matter to the gallery. `None` if any of them cannot be
    /// listened to, as when it is not there: then the folders are to be read now and then.
    pub fn start(folders: &[PathBuf], changed: UnboundedSender<()>) -> Option<Self> {
        let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let mut heard = Vec::new();
        for folder in folders {
            match Folder::open(folder) {
                Some(folder) => heard.push(folder),
                None => {
                    let _ = unsafe { CloseHandle(stop) };
                    return None;
                }
            }
        }
        let hearing = Arc::new(AtomicBool::new(true));
        let stop = stop.0 as isize;
        let thread = {
            let hearing = Arc::clone(&hearing);
            std::thread::Builder::new()
                .name("clip folders".into())
                .spawn(move || {
                    listen(heard, HANDLE(stop as _), &changed);
                    hearing.store(false, Ordering::Release);
                })
                .ok()?
        };
        Some(Self {
            stop,
            hearing,
            thread: Some(thread),
        })
    }

    /// False once the folders can no longer be heard, and a new watch is to be tried.
    pub fn hearing(&self) -> bool {
        self.hearing.load(Ordering::Acquire)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let stop = HANDLE(self.stop as _);
        let _ = unsafe { SetEvent(stop) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = unsafe { CloseHandle(stop) };
    }
}

/// One folder listened to, with a read of its changes always asked for.
struct Folder {
    handle: HANDLE,
    /// Set by Windows when the read has something.
    ready: HANDLE,
    /// Boxed, so they stay where Windows was told they are while it writes to them.
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u32]>,
}

// Only ever used by the one thread it is handed to.
unsafe impl Send for Folder {}

impl Folder {
    fn open(folder: &Path) -> Option<Self> {
        unsafe {
            // Every kind of sharing, so nothing anyone does to the folder is refused for
            // its being listened to: renamed, deleted, or its files written.
            let handle = CreateFileW(
                &HSTRING::from(folder.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
            .ok()?;
            let Ok(ready) = CreateEventW(None, true, false, None) else {
                let _ = CloseHandle(handle);
                return None;
            };
            let mut folder = Self {
                handle,
                ready,
                overlapped: Box::new(OVERLAPPED {
                    hEvent: ready,
                    ..Default::default()
                }),
                buffer: vec![0; GATHERED / 4].into_boxed_slice(),
            };
            folder.ask().then_some(folder)
        }
    }

    /// Asks Windows for the next changes. False if it will not give them.
    fn ask(&mut self) -> bool {
        unsafe {
            ReadDirectoryChangesW(
                self.handle,
                self.buffer.as_mut_ptr().cast(),
                (self.buffer.len() * 4) as u32,
                true,
                HEARD,
                None,
                Some(&mut *self.overlapped),
                None,
            )
            .is_ok()
        }
    }

    /// What the read that is ready says: `Some(true)` if any change matters to the
    /// gallery, which changes too many to have been kept are taken to; `None` if the
    /// folder can no longer be heard.
    fn take(&mut self) -> Option<bool> {
        let mut bytes = 0;
        unsafe { GetOverlappedResult(self.handle, &*self.overlapped, &mut bytes, false) }.ok()?;
        let matters = bytes == 0 || names(&self.buffer, bytes as usize).any(|name| matters(&name));
        self.ask().then_some(matters)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        unsafe {
            // The read asked for is called off and waited out before what it writes to goes.
            if CancelIoEx(self.handle, Some(&*self.overlapped)).is_ok() {
                let mut bytes = 0;
                let _ = GetOverlappedResult(self.handle, &*self.overlapped, &mut bytes, true);
            }
            let _ = CloseHandle(self.handle);
            let _ = CloseHandle(self.ready);
        }
    }
}

/// The thread: waits for any folder's changes, or `stop`, and tells `changed` once each
/// run of changes that matter has settled.
fn listen(mut folders: Vec<Folder>, stop: HANDLE, changed: &UnboundedSender<()>) {
    let mut events = vec![stop];
    events.extend(folders.iter().map(|folder| folder.ready));
    let mut pending = false;
    loop {
        let wait = if pending {
            SETTLE.as_millis() as u32
        } else {
            INFINITE
        };
        let woken = unsafe { WaitForMultipleObjects(&events, false, wait) };
        if woken == WAIT_TIMEOUT {
            pending = false;
            if changed.unbounded_send(()).is_err() {
                return;
            }
            continue;
        }
        match woken.0.checked_sub(WAIT_OBJECT_0.0).map(|at| at as usize) {
            Some(at) if at > 0 && at < events.len() => match folders[at - 1].take() {
                Some(matters) => pending |= matters,
                None => {
                    // What was heard before it went is still told.
                    if pending {
                        let _ = changed.unbounded_send(());
                    }
                    return;
                }
            },
            _ => return,
        }
    }
}

/// The names of the files and folders a read of `bytes` bytes says changed, each as a
/// path within the folder listened to.
fn names(buffer: &[u32], bytes: usize) -> impl Iterator<Item = String> + '_ {
    let mut at = Some(0usize);
    std::iter::from_fn(move || {
        let start = at?;
        // NextEntryOffset, Action, FileNameLength, then the name: all in 32-bit steps but
        // the name, which starts on one.
        let word = |offset: usize| buffer.get((start + offset) / 4).copied();
        if start + 12 > bytes {
            return None;
        }
        let next = word(0)? as usize;
        let length = word(8)? as usize;
        let name_at = start + 12;
        let end = (name_at + length).min(bytes);
        let units: Vec<u16> = (name_at..end)
            .step_by(2)
            .map(|byte| {
                let word = buffer[byte / 4];
                (if byte % 4 == 0 { word } else { word >> 16 }) as u16
            })
            .collect();
        at = (next != 0).then_some(start + next);
        Some(String::from_utf16_lossy(&units))
    })
}

/// Whether a change to `name`, a path within a clip folder, changes what the gallery
/// lists: a clip, or a game's folder. Not a file being written (`.partial`), nor any other
/// file Echo or anything else keeps there.
fn matters(name: &str) -> bool {
    let lower = name.to_lowercase();
    let game_folder = !name.contains('\\') && !lower.ends_with(".partial");
    game_folder || lower.ends_with(".mp4")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use futures::channel::mpsc;

    use super::*;

    /// A read as Windows writes it: each change's three numbers, then its name.
    fn read_of(changes: &[&str]) -> (Vec<u32>, usize) {
        let mut bytes: Vec<u8> = Vec::new();
        for (index, name) in changes.iter().enumerate() {
            let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let size = (12 + name.len()).next_multiple_of(4);
            let next = if index + 1 == changes.len() { 0 } else { size };
            bytes.extend((next as u32).to_le_bytes());
            bytes.extend(1u32.to_le_bytes());
            bytes.extend((name.len() as u32).to_le_bytes());
            bytes.extend(&name);
            bytes.resize(bytes.len().next_multiple_of(4), 0);
        }
        let length = bytes.len();
        let words = bytes
            .chunks(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect();
        (words, length)
    }

    #[test]
    fn every_name_in_a_read_is_found() {
        let changes = [
            "Battlefield 6\\Battlefield 6 2026-12-14 21-32-32.mp4",
            "Wardogs",
            "Mini Metro\\a.mp4.partial",
            "é",
        ];
        let (buffer, bytes) = read_of(&changes);
        assert_eq!(names(&buffer, bytes).collect::<Vec<_>>(), changes);
        assert_eq!(names(&buffer, 0).count(), 0);
    }

    #[test]
    fn only_clips_and_game_folders_matter() {
        assert!(matters("Wardogs\\Wardogs 2026-12-13 21-32-32.mp4"));
        assert!(matters("Wardogs\\SHOUTED.MP4"));
        assert!(matters("Wardogs"), "a game's folder");
        assert!(!matters("Wardogs\\Wardogs 2026-12-13 21-32-32.mp4.partial"));
        assert!(!matters("Wardogs\\a.mp4.cut.partial"));
        assert!(!matters("Wardogs\\a.mp4.restoring"));
        assert!(!matters("Wardogs\\notes.txt"));
        assert!(!matters("stray.mp4.partial"));
    }

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("echo-folders-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// Whether `changed` is told within a second.
    fn told(changed: &mut mpsc::UnboundedReceiver<()>) -> bool {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if let Ok(()) = changed.try_recv() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_clip_saved_is_told_once_and_its_writing_not_at_all() {
        let root = scratch("saved");
        let clips = root.join("Clips");
        let game = clips.join("Alpha");
        std::fs::create_dir_all(&game).unwrap();
        let (tell, mut changed) = mpsc::unbounded();
        let watch = Watch::start(std::slice::from_ref(&clips), tell).expect("a watch");
        // Written under its unfinished name: nothing to tell.
        let partial = game.join("Alpha 1.mp4.partial");
        std::fs::write(&partial, vec![0; 1 << 20]).unwrap();
        assert!(!told(&mut changed));
        // Given its name: one change, however many Windows sends for it.
        std::fs::rename(&partial, game.join("Alpha 1.mp4")).unwrap();
        assert!(told(&mut changed));
        assert!(!told(&mut changed), "told once");
        // A new game's folder, and a clip in it, together.
        let other = clips.join("Beta");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("Beta 1.mp4"), b"x").unwrap();
        assert!(told(&mut changed));
        assert!(watch.hearing());
        drop(watch);
        // The folder can be renamed once nothing listens: nothing held on to it.
        std::fs::rename(&clips, root.join("Clips gone")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_folder_that_is_not_there_cannot_be_heard() {
        let (tell, _changed) = mpsc::unbounded();
        assert!(Watch::start(&[PathBuf::from(r"Q:\no such folder")], tell).is_none());
    }

    #[test]
    fn a_folder_heard_can_be_renamed_or_deleted() {
        let root = scratch("renamed");
        let clips = root.join("Clips");
        std::fs::create_dir_all(&clips).unwrap();
        let (tell, mut changed) = mpsc::unbounded();
        let watch = Watch::start(std::slice::from_ref(&clips), tell).expect("a watch");
        let moved = root.join("Moved");
        std::fs::rename(&clips, &moved).expect("renamed while listened to");
        // Still heard where it went, which the gallery looks out for.
        std::fs::write(moved.join("a.mp4"), b"x").unwrap();
        assert!(told(&mut changed));
        assert!(watch.hearing());
        std::fs::remove_dir_all(&moved).expect("deleted while listened to");
        let deadline = Instant::now() + Duration::from_secs(2);
        while watch.hearing() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!watch.hearing(), "gone, it can no longer be heard");
        drop(watch);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
