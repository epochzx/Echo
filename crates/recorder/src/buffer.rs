use std::collections::VecDeque;

use crate::clock::SECOND;
use crate::spill::{Held, Spill};

// max replay buffer duration kept in ram before spilling to disk
pub const MEMORY: i64 = echo_core::config::MEMORY_SECONDS as i64 * SECOND;

pub use crate::bytes::Bytes;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame<T> {
    // presentation time in 100 ns units
    pub time: i64,
    pub keyframe: bool,
    pub payload: T,
}

// always starts on keyframe so spans up to one gop longer than window
pub struct ReplayBuffer {
    frames: VecDeque<Frame<Bytes>>,
    memory: i64,
    window: i64,
    // frames older than ram window
    older: Option<Spill>,
    // receives every pushed frame during session recording
    tap: Option<Tap<Bytes>>,
}

// frame observer returning false to detach
pub type Tap<T> = Box<dyn FnMut(&Frame<T>) -> bool + Send>;

impl ReplayBuffer {
    pub fn new(window: i64) -> Self {
        Self {
            frames: VecDeque::new(),
            memory: window,
            window,
            older: None,
            tap: None,
        }
    }

    // memory=0 keeps only current gop in ram, falls back to ram cap on disk failure
    pub fn spilling(window: i64, memory: i64, older: Spill) -> Self {
        Self {
            memory: memory.min(window),
            older: Some(older),
            ..Self::new(window)
        }
    }

    // replaces active tap, hold lock across tap and read for gapless handoff
    pub fn tap(&mut self, tap: Tap<Bytes>) {
        self.tap = Some(tap);
    }

    pub fn untap(&mut self) {
        self.tap = None;
    }

    pub fn since_keyframe(&self) -> Vec<Frame<Bytes>> {
        let Some(newest) = self.frames.iter().rposition(|frame| frame.keyframe) else {
            return Vec::new();
        };
        self.frames.iter().skip(newest).cloned().collect()
    }

    pub fn push(&mut self, time: i64, keyframe: bool, payload: Bytes) {
        let frame = Frame {
            time,
            keyframe,
            payload,
        };
        if self.tap.as_mut().is_some_and(|tap| !tap(&frame)) {
            self.tap = None;
        }
        self.frames.push_back(frame);
        if self.older.as_ref().is_some_and(Spill::gave_out) {
            self.older = None;
            self.memory = MEMORY.min(self.window);
        }
        // spill or drop frames before newest keyframe at least memory old
        let cutoff = time - self.memory;
        let mut start = None;
        for (index, frame) in self.frames.iter().enumerate() {
            if frame.time > cutoff {
                break;
            }
            if frame.keyframe {
                start = Some(index);
            }
        }
        let window = time - self.window;
        if let Some(start) = start {
            for frame in self.frames.drain(..start) {
                if let Some(older) = &self.older {
                    older.push(frame, window);
                }
            }
        }
        // clear spill when ram already covers full window
        if let Some(older) = &self.older
            && self
                .frames
                .front()
                .is_some_and(|first| first.keyframe && first.time <= window)
        {
            older.clear();
        }
    }

    pub fn snapshot(&self) -> Vec<Frame<Held>> {
        let older = self.older.as_ref().map_or_else(Vec::new, Spill::held);
        let newer = self.frames.iter().map(|frame| Frame {
            time: frame.time,
            keyframe: frame.keyframe,
            payload: Held::Memory(Bytes::clone(&frame.payload)),
        });
        older
            .into_iter()
            .chain(newer)
            .skip_while(|frame| !frame.keyframe)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(time: i64) -> Bytes {
        time.to_le_bytes().as_slice().into()
    }

    fn fill(buffer: &mut ReplayBuffer, from: i64, to: i64, gop: i64) {
        for time in from..=to {
            buffer.push(time, time % gop == 0, bytes(time));
        }
    }

    fn times(buffer: &ReplayBuffer) -> Vec<i64> {
        buffer.snapshot().iter().map(|frame| frame.time).collect()
    }

    #[test]
    fn keeps_everything_until_the_window_is_full() {
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 20, 10);
        assert_eq!(times(&buffer), (0..=20).collect::<Vec<_>>());
    }

    #[test]
    fn starts_on_the_newest_keyframe_a_full_window_old() {
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 65, 10);
        assert_eq!(times(&buffer), (30..=65).collect::<Vec<_>>());
    }

    #[test]
    fn never_holds_less_than_the_window_once_full() {
        let mut buffer = ReplayBuffer::new(30);
        for time in 0..=200 {
            buffer.push(time, time % 10 == 0, bytes(time));
            if time >= 30 {
                let held = times(&buffer);
                assert!(
                    time - held[0] >= 30,
                    "at {time} the buffer starts at {}",
                    held[0]
                );
                assert!(
                    time - held[0] < 40,
                    "at {time} the buffer starts at {}",
                    held[0]
                );
            }
        }
    }

    #[test]
    fn a_keyframe_exactly_a_window_old_is_the_start() {
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 40, 10);
        assert_eq!(times(&buffer)[0], 10);
    }

    #[test]
    fn leading_frames_before_the_first_keyframe_are_left_out() {
        let mut buffer = ReplayBuffer::new(30);
        buffer.push(1, false, bytes(1));
        buffer.push(2, false, bytes(2));
        buffer.push(3, true, bytes(3));
        buffer.push(4, false, bytes(4));
        assert_eq!(times(&buffer), vec![3, 4]);
    }

    #[test]
    fn nothing_is_dropped_without_a_keyframe_to_start_on() {
        let mut buffer = ReplayBuffer::new(30);
        buffer.push(0, true, bytes(0));
        for time in 1..=100 {
            buffer.push(time, false, bytes(time));
        }
        assert_eq!(times(&buffer).len(), 101);
    }

    #[test]
    fn a_tap_is_shown_every_frame_until_it_has_had_enough() {
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut buffer = ReplayBuffer::new(30);
        fill(&mut buffer, 0, 4, 10);
        let record = Arc::clone(&seen);
        buffer.tap(Box::new(move |frame: &Frame<Bytes>| {
            record.lock().unwrap().push(frame.time);
            frame.time < 7
        }));
        fill(&mut buffer, 5, 9, 10);
        assert_eq!(*seen.lock().unwrap(), vec![5, 6, 7]);
        assert_eq!(times(&buffer), (0..=9).collect::<Vec<_>>());

        let record = Arc::clone(&seen);
        buffer.tap(Box::new(move |frame: &Frame<Bytes>| {
            record.lock().unwrap().push(frame.time);
            true
        }));
        buffer.push(10, true, bytes(10));
        buffer.untap();
        buffer.push(11, false, bytes(11));
        assert_eq!(*seen.lock().unwrap(), vec![5, 6, 7, 10]);
    }

    #[test]
    fn a_file_can_start_at_the_newest_keyframe() {
        let mut buffer = ReplayBuffer::new(30);
        assert!(buffer.since_keyframe().is_empty());
        buffer.push(1, false, bytes(1));
        assert!(buffer.since_keyframe().is_empty(), "no keyframe yet");
        fill(&mut buffer, 2, 27, 10);
        let since: Vec<i64> = buffer
            .since_keyframe()
            .iter()
            .map(|frame| frame.time)
            .collect();
        assert_eq!(since, (20..=27).collect::<Vec<_>>());
    }

    #[test]
    fn empty_buffer_gives_an_empty_clip() {
        assert!(ReplayBuffer::new(30).snapshot().is_empty());
    }

    fn spilling(name: &str, window: i64, memory: i64) -> (ReplayBuffer, std::path::PathBuf) {
        use crate::spill::Folder;
        let library =
            std::env::temp_dir().join(format!("echo-buffer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&library);
        let folder = Folder::make(&library).unwrap();
        let buffer = ReplayBuffer::spilling(window, memory, Spill::start(&folder, "video"));
        (buffer, library)
    }

    #[test]
    fn a_long_buffer_is_the_drive_then_memory_and_reads_back_whole() {
        let (mut buffer, library) = spilling("long", 100, 30);
        for time in 0..=300 {
            buffer.push(time, time % 10 == 0, bytes(time));
            if time >= 100 {
                let held = times(&buffer);
                assert!(time - held[0] >= 100 && time - held[0] < 110, "at {time}");
                assert_eq!(held, (held[0]..=time).collect::<Vec<_>>(), "at {time}");
            }
        }
        assert_eq!(buffer.frames.front().unwrap().time, 270);
        let clip = buffer.snapshot();
        assert_eq!(clip.first().unwrap().time, 200);
        for frame in &clip {
            assert_eq!(*frame.payload.bytes().unwrap(), *bytes(frame.time));
        }
        drop((clip, buffer));
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn a_buffer_on_the_drive_has_only_the_newest_keyframe_interval_in_memory() {
        let (mut buffer, library) = spilling("disk", 30, 0);
        for time in 0..=200 {
            buffer.push(time, time % 10 == 0, bytes(time));
            assert_eq!(buffer.frames.front().unwrap().time, time / 10 * 10);
            assert_eq!(buffer.since_keyframe().len() as i64, time % 10 + 1);
            let held = times(&buffer);
            assert_eq!(held, (held[0]..=time).collect::<Vec<_>>(), "at {time}");
            if time >= 30 {
                assert!(time - held[0] >= 30 && time - held[0] < 40, "at {time}");
            }
        }
        for frame in buffer.snapshot() {
            assert_eq!(*frame.payload.bytes().unwrap(), *bytes(frame.time));
        }
        drop(buffer);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn memory_holds_the_buffer_once_the_drive_has_given_out() {
        use std::time::{Duration, Instant};

        let (mut buffer, library) = spilling("gave-out", 30, 0);
        // force disk write failure
        std::fs::remove_dir_all(library.join(crate::spill::FOLDER)).unwrap();
        fill(&mut buffer, 0, 20, 10);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !buffer.older.as_ref().unwrap().gave_out() {
            assert!(Instant::now() < deadline, "the drive never gave out");
            std::thread::sleep(Duration::from_millis(5));
        }
        fill(&mut buffer, 21, 45, 10);
        assert_eq!(times(&buffer), (20..=45).collect::<Vec<_>>());
        fill(&mut buffer, 46, 200, 10);
        assert_eq!(times(&buffer), (170..=200).collect::<Vec<_>>());
        drop(buffer);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    #[ignore = "churns 30 s of 50 Mbps through memory for minutes of frames; prints numbers"]
    fn what_frames_of_every_size_cost_the_heap() {
        const FPS: i64 = 60;
        const MEAN: f64 = 50_000_000.0 / 8.0 / FPS as f64;
        const MB: f64 = 1024.0 * 1024.0;
        let minutes: i64 = std::env::var("ECHO_TEST_MINUTES")
            .ok()
            .and_then(|minutes| minutes.parse().ok())
            .unwrap_or(10);
        let on_heap = std::env::var_os("ECHO_TEST_HEAP").is_some_and(|heap| heap == "1");
        let mut blocks = crate::bytes::Blocks::default();
        let start = crate::memory::private();
        let mut buffer = ReplayBuffer::new(30 * SECOND);
        let scratch = vec![7_u8; (MEAN * 12.0) as usize];
        // deterministic xorshift64
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1_u64 << 53) as f64
        };
        let (mut most_over, mut over_full, mut samples) = (0.0_f64, 0.0_f64, 0);
        for number in 0..minutes * 60 * FPS {
            let time = number * SECOND / FPS;
            let keyframe = number % FPS == 0;
            let scene =
                1.0 + 0.7 * (time as f64 / (20 * SECOND) as f64 * std::f64::consts::TAU).sin();
            // weighted to average 50 mbps with keyframes at 1/12 of total bits
            let size = if keyframe {
                MEAN * 5.0 * scene * (0.8 + 0.4 * random())
            } else {
                MEAN * 55.0 / 59.0 * scene * (0.33 + 2.67 * random() * random())
                    / (0.33 + 2.67 / 4.0)
            };
            let frame = &scratch[..size as usize];
            let payload = if on_heap {
                Bytes::from(frame)
            } else {
                blocks.copy(frame, keyframe)
            };
            buffer.push(time, keyframe, payload);
            if number % FPS == FPS - 1 && time >= 35 * SECOND {
                let held: usize = buffer.frames.iter().map(|frame| frame.payload.len()).sum();
                let over = crate::memory::private() - start - held as f64 / MB;
                most_over = most_over.max(over);
                over_full += over;
                samples += 1;
            }
        }
        let held: usize = buffer.frames.iter().map(|frame| frame.payload.len()).sum();
        let frames = buffer.frames.len();
        println!(
            "{minutes} min of frames {} on the {} heap: the buffer holds {frames} frames, \
             {:.1} MB; the process {:.1} MB above that on average once full, {most_over:.1} MB \
             at the most",
            if on_heap { "each its own" } else { "in blocks" },
            heap_kind(),
            held as f64 / MB,
            over_full / samples as f64
        );
    }

    // undocumented windows heap signature at offset 16, diagnostic only
    fn heap_kind() -> &'static str {
        let heap = unsafe { windows::Win32::System::Memory::GetProcessHeap() }.unwrap();
        match unsafe { (heap.0 as *const u32).add(4).read() } {
            0xDDEE_DDEE => "segment",
            0xFFEE_FFEE => "older",
            _ => "unknown",
        }
    }

    #[test]
    #[ignore = "writes 2 GB to ECHO_TEST_FOLDER's drive, and a 2 GB clip, for a minute"]
    fn a_long_buffer_holds_its_memory_alone_and_saves_whole() {
        use std::time::{Duration, Instant};

        use crate::aac::Aac;
        use crate::clip::{Frames, Stream, write_mp4};
        use crate::spill::Folder;

        const FPS: i64 = 60;
        const SIZE: usize = 50_000_000 / 8 / FPS as usize;
        let minutes: f64 = std::env::var("ECHO_TEST_MINUTES")
            .ok()
            .and_then(|minutes| minutes.parse().ok())
            .unwrap_or(5.0);
        let window = (minutes * 60.0) as i64 * SECOND;
        let memory = std::env::var("ECHO_TEST_MEMORY")
            .ok()
            .and_then(|seconds| seconds.parse::<i64>().ok())
            .map_or(MEMORY, |seconds| seconds * SECOND);
        crate::com::start_media_foundation();
        let library = std::env::var_os("ECHO_TEST_FOLDER")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join(format!("echo-long-buffer-{}", std::process::id()));
        let start = crate::memory::private();

        let folder = Folder::make(&library).unwrap();
        let mut buffer = ReplayBuffer::spilling(window, memory, Spill::start(&folder, "video"));
        drop(folder);
        let frames = (window + 60 * SECOND) * FPS / SECOND;
        let began = Instant::now();
        let mut most = 0.0_f64;
        for number in 0..frames {
            let time = number * SECOND / FPS;
            let payload: Bytes = vec![(number % 251) as u8; SIZE].into();
            buffer.push(time, number % FPS == 0, payload);
            // 10x real-time pace
            let due = Duration::from_micros((number as u64 + 1) * 1_000_000 / (10 * FPS as u64));
            if let Some(wait) = due.checked_sub(began.elapsed()) {
                std::thread::sleep(wait);
            }
            if number % FPS == 0 {
                most = most.max(crate::memory::private());
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        let full = crate::memory::private();

        let clip = buffer.snapshot();
        let on_drive = clip
            .iter()
            .filter(|frame| matches!(frame.payload, Held::Disk(_)))
            .count();
        let kind = Aac::new(192_000).unwrap().stream().unwrap();
        let mut path = library.join("echo-long-clip.mp4");
        let writing = Instant::now();
        let mut while_written = 0.0_f64;
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    while_written = while_written.max(crate::memory::private());
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let first = clip[0].time;
            let streams = [Stream {
                media: &kind,
                frames: Frames::Held(&clip),
                last_duration: SECOND / FPS,
            }];
            path = write_mp4(&path, first, &streams, &[]).unwrap();
            done.store(true, std::sync::atomic::Ordering::Release);
        });
        let took = writing.elapsed();
        let size = std::fs::metadata(&path).unwrap().len();
        let about = echo_core::mp4::about(&path);
        std::fs::remove_file(&path).unwrap();

        println!(
            "{frames} frames of {SIZE} bytes given in {:?}; private bytes {:.1} MB at the most \
             while it filled, {:.1} MB once full, {:.1} MB at the most while the clip was \
             written (all above the {start:.1} MB before)",
            began.elapsed(),
            most - start,
            full - start,
            while_written - start
        );
        println!(
            "the clip: {} frames, {on_drive} of them read from the drive, {size} bytes in \
             {took:?}, says it runs {:?}",
            clip.len(),
            about.duration
        );
        let seconds = about.duration.unwrap().as_secs_f64() - minutes * 60.0;
        assert!((0.0..1.5).contains(&seconds), "{seconds} s over");
        assert!(size >= (clip.len() * SIZE) as u64);
        drop((clip, buffer));
        assert!(
            !library.join(crate::spill::FOLDER).exists(),
            "nothing is left on the drive"
        );
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn a_window_memory_can_hold_keeps_nothing_on_the_drive() {
        let (mut buffer, library) = spilling("short", 32, 30);
        fill(&mut buffer, 0, 99, 10);
        let older = buffer.older.as_ref().unwrap().held();
        assert!(older.is_empty(), "{} on the drive", older.len());
        assert_eq!(times(&buffer)[0], 60);
        drop(buffer);
        let _ = std::fs::remove_dir_all(&library);
    }
}
