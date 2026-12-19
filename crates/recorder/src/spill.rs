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

pub const FOLDER: &str = "Buffer";
// roll segment on next keyframe once at least 16 mib
const SEGMENT: u64 = 16 << 20;
// max queued bytes before dropping oldest (~40 s at 50 mbps)
const WAITING_MOST: usize = 256 << 20;

pub struct Folder(PathBuf);

impl Folder {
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
            // fails harmlessly if other recordings still use parent
            let _ = fs::remove_dir(parent);
        }
    }
}

// clean leftover spill files on startup before any recorder runs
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

// delete-on-close file freed once buffer and active saves drop refs
pub struct Segment {
    // drop order, file closes before folder removal
    file: File,
    _folder: Arc<Folder>,
}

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

#[derive(Clone)]
pub enum Held {
    Memory(Bytes),
    Disk(Place),
}

impl Held {
    pub fn bytes(&self) -> io::Result<Bytes> {
        match self {
            Self::Memory(bytes) => Ok(Bytes::clone(bytes)),
            Self::Disk(place) => place.read(),
        }
    }
}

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
    // oldest first
    stored: VecDeque<Frame<Place>>,
    // pending writes oldest first, sequence number detects trimmed frames
    waiting: VecDeque<(u64, Frame<Bytes>)>,
    waiting_bytes: usize,
    numbered: u64,
    // disables disk spill permanently after write failure
    gave_out: bool,
    stopping: bool,
}

impl Spill {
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

    // enqueue frame and trim frames before newest keyframe at or before cutoff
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

    pub fn gave_out(&self) -> bool {
        self.shared.state.lock().unwrap().gave_out
    }

    pub fn clear(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.stored.clear();
        state.waiting.clear();
        state.waiting_bytes = 0;
    }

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
    // drop frames before newest keyframe at or before cutoff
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

    // drop disk data and oldest queued frames to half limit on keyframe to avoid holes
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
                // skip if frame was trimmed while writing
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
        for time in 0..20 {
            spill.push(frame(time, true, size), i64::MIN);
        }
        written(&spill);
        assert_eq!(files(&folder.0), 5);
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
