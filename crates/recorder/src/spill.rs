//! The part of a replay buffer kept on the drive of the capture folder: what has aged out
//! of memory is written to files there as it goes, and read back when a clip wants it. A
//! buffer of 30 s or less comes here only when it is set to be kept on the drive.
//!
//! Each file is opened to be deleted when it is closed, so nothing outlives the recorder,
//! not even one that is killed: the files hold the user's screen and microphone.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

use crate::buffer::{Bytes, Frame};

/// The folder in the capture folder that holds the buffers' files, a folder of its own for
/// each recording.
pub const FOLDER: &str = "Buffer";
/// A file is ended at the first frame that can start one once it has grown this big.
const SEGMENT: u64 = 16 << 20;
/// The most bytes left waiting for the drive. Past it the oldest are given up, with
/// everything on the drive before them: 40 s of 50 Mbps.
const WAITING_MOST: usize = 256 << 20;

/// One recording's folder of files, taken away once nothing is left in it.
pub struct Folder(PathBuf);

impl Folder {
    /// Makes a folder for one recording's files in the capture folder `library`.
    pub fn make(library: &Path) -> io::Result<Arc<Self>> {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "{}-{}",
            std::process::id(),
            MADE.fetch_add(1, Ordering::Relaxed)
        );
        let path = library.join(FOLDER).join(name);
        fs::create_dir_all(&path)?;
        Ok(Arc::new(Self(path)))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
        if let Some(parent) = self.0.parent() {
            // Only goes if no other recording is using it.
            let _ = fs::remove_dir(parent);
        }
    }
}

/// Takes away what a recorder that ended without tidying up left in the capture folder
/// `library`: its folders and, should Windows have kept any, their files. The recorder's
/// own names alone, so nothing else that is there is touched. Only for when no recorder is
/// running, as at the start of one.
pub fn sweep(library: &Path) {
    let root = library.join(FOLDER);
    let Ok(folders) = fs::read_dir(&root) else {
        return;
    };
    for folder in folders.flatten() {
        let path = folder.path();
        if !path.is_dir() {
            continue;
        }
        if let Ok(files) = fs::read_dir(&path) {
            for file in files.flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                if name.ends_with(".bin")
                    && (name.starts_with("video-") || name.starts_with("sound-"))
                {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
        let _ = fs::remove_dir(&path);
    }
    let _ = fs::remove_dir(&root);
}

/// One file of frames. Closed, it is deleted, which is when the last frame in it has
/// been let go by the buffer and by every clip being saved from it.
pub struct Segment {
    // Field order is drop order: the file goes before its folder is taken away.
    file: File,
    _folder: Arc<Folder>,
}

/// Where a frame is on the drive.
#[derive(Clone)]
pub struct Place {
    segment: Arc<Segment>,
    at: u64,
    length: u32,
}

impl Place {
    pub fn read(&self) -> io::Result<Bytes> {
        let mut bytes = vec![0; self.length as usize];
        let mut done = 0;
        while done < bytes.len() {
            let read = self
                .segment
                .file
                .seek_read(&mut bytes[done..], self.at + done as u64)?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += read;
        }
        Ok(bytes.into())
    }
}

/// A frame of a buffer, wherever it is kept.
#[derive(Clone)]
pub enum Held {
    Memory(Bytes),
    Disk(Place),
}

impl Held {
    /// The frame's bytes, read from the drive if that is where it is.
    pub fn bytes(&self) -> io::Result<Bytes> {
        match self {
            Self::Memory(bytes) => Ok(Bytes::clone(bytes)),
            Self::Disk(place) => place.read(),
        }
    }
}

/// The frames of one kind (the picture, or the sound) that a buffer has let go of,
/// oldest first: written to the drive by a thread of its own, and those it has not got
/// to yet waiting in memory.
pub struct Spill {
    shared: Arc<Shared>,
    writer: Option<JoinHandle<()>>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    /// On the drive, oldest first.
    stored: VecDeque<Frame<Place>>,
    /// Not on the drive yet, oldest first, each numbered: the writer is told by its
    /// number whether the frame it has written is still wanted.
    waiting: VecDeque<(u64, Frame<Bytes>)>,
    waiting_bytes: usize,
    numbered: u64,
    /// The drive could not be written: nothing is kept on it from then on.
    gave_out: bool,
    stopping: bool,
}

impl Spill {
    /// Starts keeping frames in files named after `kind` in `folder`.
    pub fn start(folder: &Arc<Folder>, kind: &'static str) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        });
        let writer = {
            let (shared, folder) = (Arc::clone(&shared), Arc::clone(folder));
            std::thread::Builder::new()
                .name(format!("{kind} spill"))
                .spawn(move || write(&shared, &folder, kind))
                .expect("spawning a thread")
        };
        Self {
            shared,
            writer: Some(writer),
        }
    }

    /// Keeps `frame`, the oldest the buffer had, and lets go of what is older than
    /// `cutoff`: everything before the newest keyframe at or before it.
    pub fn push(&self, frame: Frame<Bytes>, cutoff: i64) {
        let mut state = self.shared.state.lock().unwrap();
        if state.gave_out {
            return;
        }
        state.waiting_bytes += frame.payload.len();
        let number = state.numbered;
        state.numbered += 1;
        state.waiting.push_back((number, frame));
        if state.waiting_bytes > WAITING_MOST {
            state.fell_behind();
        }
        state.trim(cutoff);
        self.shared.wake.notify_one();
    }

    /// Whether the drive could not be written. Nothing is kept here from then on, so
    /// memory has to hold what it can.
    pub fn gave_out(&self) -> bool {
        self.shared.state.lock().unwrap().gave_out
    }

    /// Lets go of everything kept: what memory holds reaches back far enough.
    pub fn clear(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.stored.clear();
        state.waiting.clear();
        state.waiting_bytes = 0;
    }

    /// Every frame kept, oldest first. Those on the drive stay there for as long as
    /// anything holds them.
    pub fn held(&self) -> Vec<Frame<Held>> {
        let state = self.shared.state.lock().unwrap();
        let stored = state.stored.iter().map(|frame| Frame {
            time: frame.time,
            keyframe: frame.keyframe,
            payload: Held::Disk(frame.payload.clone()),
        });
        let waiting = state.waiting.iter().map(|(_, frame)| Frame {
            time: frame.time,
            keyframe: frame.keyframe,
            payload: Held::Memory(Bytes::clone(&frame.payload)),
        });
        stored.chain(waiting).collect()
    }
}

impl Drop for Spill {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stopping = true;
        self.shared.wake.notify_one();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl State {
    /// Lets go of everything before the newest keyframe at or before `cutoff`.
    fn trim(&mut self, cutoff: i64) {
        let mut stored_from = None;
        for (index, frame) in self.stored.iter().enumerate() {
            if frame.time > cutoff {
                break;
            }
            if frame.keyframe {
                stored_from = Some(index);
            }
        }
        let mut waiting_from = None;
        if self.stored.back().is_none_or(|frame| frame.time <= cutoff) {
            for (index, (_, frame)) in self.waiting.iter().enumerate() {
                if frame.time > cutoff {
                    break;
                }
                if frame.keyframe {
                    waiting_from = Some(index);
                }
            }
        }
        if let Some(from) = waiting_from {
            self.stored.clear();
            self.drop_waiting(from);
        } else if let Some(from) = stored_from {
            self.stored.drain(..from);
        }
    }

    fn drop_waiting(&mut self, count: usize) {
        for (_, frame) in self.waiting.drain(..count) {
            self.waiting_bytes -= frame.payload.len();
        }
    }

    /// The drive has fallen far behind. The oldest waiting are given up, down to half
    /// as much as may wait and on a keyframe, and everything on the drive with them: it
    /// is older still, and a picture cannot go on over a hole.
    fn fell_behind(&mut self) {
        self.stored.clear();
        let mut count = 0;
        let mut bytes = self.waiting_bytes;
        for (index, (_, frame)) in self.waiting.iter().enumerate() {
            if bytes <= WAITING_MOST / 2 && frame.keyframe && index > 0 {
                break;
            }
            bytes -= frame.payload.len();
            count = index + 1;
        }
        self.drop_waiting(count);
        eprintln!("buffer: the drive fell behind, so clips leave out what was before now");
    }
}

/// The writer's thread: writes each frame that is waiting to the drive, oldest first.
fn write(shared: &Shared, folder: &Arc<Folder>, kind: &str) {
    let mut current: Option<(Arc<Segment>, u64)> = None;
    let mut made = 0;
    loop {
        let (number, frame) = {
            let mut state = shared.state.lock().unwrap();
            while state.waiting.is_empty() && !state.stopping {
                state = shared.wake.wait(state).unwrap();
            }
            if state.stopping {
                return;
            }
            let (number, frame) = &state.waiting[0];
            (*number, frame.clone())
        };
        let written = (|| -> io::Result<Place> {
            let full = current
                .as_ref()
                .is_none_or(|(_, length)| *length >= SEGMENT && frame.keyframe);
            if full {
                current = Some((open(folder, kind, made)?, 0));
                made += 1;
            }
            let (segment, length) = current.as_mut().expect("a file was opened");
            let at = *length;
            write_all_at(&segment.file, &frame.payload, at)?;
            *length += frame.payload.len() as u64;
            Ok(Place {
                segment: Arc::clone(segment),
                at,
                length: u32::try_from(frame.payload.len()).expect("a frame is under 4 GB"),
            })
        })();
        let mut state = shared.state.lock().unwrap();
        match written {
            Ok(place) => {
                // Still the oldest waiting, unless it was let go while it was written.
                if state.waiting.front().is_some_and(|(at, _)| *at == number) {
                    let (_, frame) = state.waiting.pop_front().expect("it is there");
                    state.waiting_bytes -= frame.payload.len();
                    state.stored.push_back(Frame {
                        time: frame.time,
                        keyframe: frame.keyframe,
                        payload: place,
                    });
                }
            }
            Err(e) => {
                state.gave_out = true;
                state.stored.clear();
                state.waiting.clear();
                state.waiting_bytes = 0;
                eprintln!(
                    "buffer: the {kind} can no longer be kept on the drive ({e}), so clips hold \
                     what memory does"
                );
                return;
            }
        }
    }
}

/// A new file for frames, deleted when it is closed.
fn open(folder: &Arc<Folder>, kind: &str, number: u32) -> io::Result<Arc<Segment>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(folder.0.join(format!("{kind}-{number}.bin")))?;
    Ok(Arc::new(Segment {
        file,
        _folder: Arc::clone(folder),
    }))
}

fn write_all_at(file: &File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = file.seek_write(bytes, at)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        at += written as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("echo-spill-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn frame(time: i64, keyframe: bool, size: usize) -> Frame<Bytes> {
        Frame {
            time,
            keyframe,
            payload: vec![(time % 251) as u8; size].into(),
        }
    }

    /// Waits until the writer has nothing left waiting.
    fn written(spill: &Spill) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !spill.shared.state.lock().unwrap().waiting.is_empty() {
            assert!(Instant::now() < deadline, "the writer never caught up");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn files(folder: &Path) -> usize {
        fs::read_dir(folder).map_or(0, |files| files.count())
    }

    #[test]
    fn frames_read_back_as_they_were_whether_written_yet_or_not() {
        let library = scratch("read");
        let folder = Folder::make(&library).unwrap();
        let spill = Spill::start(&folder, "video");
        for time in 0..50 {
            spill.push(frame(time, time % 10 == 0, 1000 + time as usize), i64::MIN);
        }
        let check = |held: Vec<Frame<Held>>| {
            assert_eq!(held.len(), 50);
            for (time, frame) in held.iter().enumerate() {
                let time = time as i64;
                assert_eq!((frame.time, frame.keyframe), (time, time % 10 == 0));
                assert_eq!(
                    *frame.payload.bytes().unwrap(),
                    *self::frame(time, false, 1000 + time as usize).payload
                );
            }
        };
        check(spill.held());
        written(&spill);
        let held = spill.held();
        assert!(
            held.iter()
                .all(|frame| matches!(frame.payload, Held::Disk(_)))
        );
        check(held);
        drop(spill);
        drop(folder);
        assert!(!library.join(FOLDER).exists(), "everything is taken away");
        fs::remove_dir_all(&library).unwrap();
    }

    #[test]
    fn it_starts_on_the_newest_keyframe_at_or_before_the_cutoff() {
        let library = scratch("trim");
        let folder = Folder::make(&library).unwrap();
        let spill = Spill::start(&folder, "video");
        for time in 0..=40 {
            spill.push(frame(time, time % 10 == 0, 10), time - 25);
            if time == 20 {
                written(&spill);
            }
        }
        // 40 - 25 = 15, and the newest keyframe at or before it is 10.
        let times: Vec<i64> = spill.held().iter().map(|frame| frame.time).collect();
        assert_eq!(times, (10..=40).collect::<Vec<_>>());
        spill.clear();
        assert!(spill.held().is_empty());
        drop(spill);
        drop(folder);
        fs::remove_dir_all(&library).unwrap();
    }

    #[test]
    fn a_file_goes_once_nothing_holds_its_frames() {
        let library = scratch("files");
        let folder = Folder::make(&library).unwrap();
        let spill = Spill::start(&folder, "video");
        let size = 4 << 20;
        // Five files of 16 MB: four frames each, a keyframe at every one.
        for time in 0..20 {
            spill.push(frame(time, true, size), i64::MIN);
        }
        written(&spill);
        assert_eq!(files(&folder.0), 5);
        // A clip being saved holds the first file.
        let clip = spill.held();
        spill.push(frame(20, true, size), 12);
        written(&spill);
        assert_eq!(files(&folder.0), 6, "the clip still holds the first three");
        drop(clip);
        assert_eq!(files(&folder.0), 3, "the files from frame 12 on");
        drop(spill);
        assert_eq!(files(&folder.0), 0);
        drop(folder);
        fs::remove_dir_all(&library).unwrap();
    }

    #[test]
    fn a_drive_that_falls_far_behind_costs_the_oldest_not_memory() {
        let mut state = State::default();
        let size = 8 << 20;
        for time in 0..40 {
            state.waiting_bytes += size;
            state
                .waiting
                .push_back((time as u64, frame(time, time % 4 == 0, size)));
        }
        assert!(state.waiting_bytes > WAITING_MOST);
        state.fell_behind();
        assert!(state.waiting_bytes <= WAITING_MOST / 2);
        let first = &state.waiting[0].1;
        assert!(first.keyframe);
        assert_eq!(state.waiting_bytes, state.waiting.len() * size);
    }

    #[test]
    fn a_drive_that_cannot_be_written_leaves_nothing_kept() {
        let library = scratch("gone");
        let folder = Folder::make(&library).unwrap();
        // The folder taken away under it: no file can be made.
        fs::remove_dir(&folder.0).unwrap();
        let spill = Spill::start(&folder, "video");
        spill.push(frame(0, true, 10), i64::MIN);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !spill.shared.state.lock().unwrap().gave_out {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        spill.push(frame(1, true, 10), i64::MIN);
        assert!(spill.held().is_empty());
        drop(spill);
        drop(folder);
        fs::remove_dir_all(&library).unwrap();
    }

    #[test]
    fn a_sweep_takes_away_only_what_is_the_recorders() {
        let library = scratch("sweep");
        let left = library.join(FOLDER).join("1-0");
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join("video-0.bin"), b"x").unwrap();
        let other = library.join(FOLDER).join("someone");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("notes.txt"), b"x").unwrap();
        sweep(&library);
        assert!(!left.exists());
        assert!(other.join("notes.txt").exists());
        fs::remove_dir_all(&library).unwrap();
    }
}
