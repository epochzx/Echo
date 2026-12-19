use std::collections::VecDeque;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use echo_core::library::{complete, drive, unfinished};
use echo_core::mp4::{self, Bookmark};
use echo_core::tracks;
use echo_core::writer::{add_copied, mp4_writer};
use windows::Win32::Media::MediaFoundation::{IMFMediaType, IMFSinkWriter};
use windows::core::Result;

use crate::aac::FRAME_TIME;
use crate::buffer::{Bytes, Frame, Tap};
use crate::clip::stamped;
use crate::clock::SECOND;
use crate::com::{Agile, enter_apartment};

// video stream index, audio tracks follow
pub const PICTURE: usize = 0;

// wait for trailing audio packets after video ends
pub const SOUND_PATIENCE: Duration = Duration::from_millis(600);

// max pre-keyframe audio frames queued (~10 s across 3 tracks)
const WAITING_MOST: usize = 1500;

// audio lag before sending stream tick so muxer flushes
const STARVED: i64 = 2 * SECOND;

// min free bytes on drive to leave room for mp4 finalization
const LEAST_FREE: u64 = 256 << 20;

// recording interval between free-space checks
const LOOK_EVERY: i64 = SECOND;

type Sample = Frame<Bytes>;

enum Message {
    Frame(usize, Sample),
    // recorder clock timestamps
    Bookmark { start: i64, pressed: i64 },
    End,
}

// background finalizer threads waited on by finish
static FINISHING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

pub struct SessionFile {
    path: PathBuf,
    to: Sender<Message>,
    // signaled once all frames including trailing audio are collected
    collected: Option<Receiver<()>>,
    thread: Option<JoinHandle<()>>,
}

impl SessionFile {
    // waits for first keyframe (at or after from) before creating file
    pub fn start(
        path: &Path,
        picture: impl Fn() -> Result<IMFMediaType> + Send + 'static,
        sound: Vec<Agile<IMFMediaType>>,
        held: Vec<u8>,
        frame_time: i64,
        from: Option<i64>,
    ) -> Self {
        Self::start_leaving(LEAST_FREE, path, picture, sound, held, frame_time, from)
    }

    fn start_leaving(
        least_free: u64,
        path: &Path,
        picture: impl Fn() -> Result<IMFMediaType> + Send + 'static,
        sound: Vec<Agile<IMFMediaType>>,
        held: Vec<u8>,
        frame_time: i64,
        from: Option<i64>,
    ) -> Self {
        let (to, messages) = mpsc::channel();
        let (collected, told) = mpsc::channel();
        let into = path.to_owned();
        let thread = std::thread::Builder::new()
            .name("session file".into())
            .spawn(move || {
                enter_apartment();
                Writer {
                    path: into,
                    picture: Box::new(picture),
                    sound,
                    held,
                    frame_time,
                    from,
                    least_free,
                    looked: None,
                    open: None,
                    waiting: VecDeque::new(),
                    bookmarks: Vec::new(),
                }
                .run(messages, &collected);
            })
            .expect("spawning a thread");
        Self {
            path: path.to_owned(),
            to,
            collected: Some(told),
            thread: Some(thread),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn tap(&self, stream: usize) -> Tap<Bytes> {
        let to = self.to.clone();
        Box::new(move |frame| to.send(Message::Frame(stream, frame.clone())).is_ok())
    }

    pub fn bookmark(&self, start: i64, pressed: i64) {
        let _ = self.to.send(Message::Bookmark { start, pressed });
    }

    pub fn gave_out(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    // returns channel signaled once trailing audio is collected
    pub fn end(mut self) -> Receiver<()> {
        self.collected.take().expect("a file is ended once")
    }
}

impl Drop for SessionFile {
    fn drop(&mut self) {
        let _ = self.to.send(Message::End);
        if let Some(thread) = self.thread.take() {
            let mut finishing = FINISHING.lock().unwrap();
            finishing.retain(|thread| !thread.is_finished());
            finishing.push(thread);
        }
    }
}

// wait for all background session finalizers
pub fn finish() {
    let finishing = std::mem::take(&mut *FINISHING.lock().unwrap());
    for thread in finishing {
        let _ = thread.join();
    }
}

struct Writer {
    path: PathBuf,
    picture: Box<dyn Fn() -> Result<IMFMediaType> + Send>,
    sound: Vec<Agile<IMFMediaType>>,
    // track bitmasks written on finalize
    held: Vec<u8>,
    frame_time: i64,
    // earliest allowed keyframe time
    from: Option<i64>,
    least_free: u64,
    // last video time when free space was checked
    looked: Option<i64>,
    open: Option<Open>,
    // audio frames queued before first video keyframe
    waiting: VecDeque<(usize, Sample)>,
    bookmarks: Vec<(i64, i64)>,
}

struct Open {
    writer: IMFSinkWriter,
    // sink writer stream indices
    indexes: Vec<u32>,
    // first video frame timestamp, file zero
    start: i64,
    end: Option<i64>,
    // previous frame per stream held to compute duration from next
    held: Vec<Option<Sample>>,
    // end timestamp of latest frame per stream
    reach: Vec<i64>,
}

struct Finished {
    path: PathBuf,
    // 100 ns ticks
    length: i64,
    bookmarks: usize,
}

impl Writer {
    fn partial(&self) -> PathBuf {
        unfinished(&self.path)
    }

    fn run(mut self, from: Receiver<Message>, collected: &Sender<()>) {
        let mut failed = None;
        loop {
            match from.recv() {
                Ok(Message::Frame(stream, frame)) => {
                    let time = frame.time;
                    if let Err(e) = self.frame(stream, frame) {
                        failed = Some(e.to_string());
                        break;
                    }
                    if stream == PICTURE && self.drive_is_full(time) {
                        failed = Some("its drive is almost full".to_owned());
                        break;
                    }
                }
                Ok(Message::Bookmark { start, pressed }) => self.bookmarks.push((start, pressed)),
                Ok(Message::End) | Err(_) => break,
            }
        }
        if failed.is_none() {
            self.collect(&from);
        }
        // closing channel detaches upstream taps
        drop(from);
        let _ = collected.send(());

        if let Some(e) = &failed {
            eprintln!(
                "recording to {} stopped: {e}; keeping what was written",
                self.path.display()
            );
        }
        let (path, partial) = (self.path.clone(), self.partial());
        match self.finish() {
            Ok(Some(finished)) => {
                println!(
                    "recorded {} ({}, {} MB, {})",
                    finished.path.display(),
                    length_in_words(finished.length),
                    std::fs::metadata(&finished.path).map_or(0, |file| file.len() / 1_000_000),
                    match finished.bookmarks {
                        0 => "no bookmarks".to_owned(),
                        1 => "1 bookmark".to_owned(),
                        bookmarks => format!("{bookmarks} bookmarks"),
                    },
                );
                crate::room::make_room(&finished.path);
            }
            Ok(None) => {
                // remove empty placeholder partial
                let _ = std::fs::remove_file(&partial);
                println!("nothing was recorded to {}", path.display());
            }
            Err(e) => eprintln!("recording not saved to {}: {e}", path.display()),
        }
    }

    fn drive_is_full(&mut self, time: i64) -> bool {
        if self.open.is_none() || self.looked.is_some_and(|at| time - at < LOOK_EVERY) {
            return false;
        }
        self.looked = Some(time);
        self.path
            .parent()
            .and_then(drive)
            .is_some_and(|drive| drive.free < self.least_free)
    }

    // drain trailing audio up to video end
    fn collect(&mut self, from: &Receiver<Message>) {
        let Some(open) = &mut self.open else {
            return;
        };
        let end = open.reach[PICTURE];
        open.end = Some(end);
        let deadline = Instant::now() + SOUND_PATIENCE;
        while self
            .open
            .as_ref()
            .is_some_and(|open| open.reach[PICTURE + 1..].iter().any(|reach| *reach < end))
        {
            let left = deadline.saturating_duration_since(Instant::now());
            match from.recv_timeout(left) {
                Ok(Message::Frame(stream, frame)) if stream != PICTURE => {
                    if self.frame(stream, frame).is_err() {
                        break;
                    }
                }
                Ok(Message::Bookmark { start, pressed }) => self.bookmarks.push((start, pressed)),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    fn frame(&mut self, stream: usize, frame: Sample) -> Result<()> {
        if self.open.is_none() {
            if stream != PICTURE {
                if self.waiting.len() == WAITING_MOST {
                    self.waiting.pop_front();
                }
                self.waiting.push_back((stream, frame));
                return Ok(());
            }
            // require keyframe at or after hold time
            if !frame.keyframe || self.from.is_some_and(|from| frame.time < from) {
                return Ok(());
            }
            self.open = Some(self.begin(frame.time)?);
            for (stream, frame) in std::mem::take(&mut self.waiting) {
                self.frame(stream, frame)?;
            }
        }
        let lasts = self.lasts(stream);
        let open = self.open.as_mut().expect("opened above");
        // trim audio to video range
        if frame.time < open.start {
            return Ok(());
        }
        open.reach[stream] = open.reach[stream].max(frame.time + lasts);
        if open.end.is_some_and(|end| frame.time >= end) {
            return Ok(());
        }
        let time = frame.time;
        if let Some(before) = open.held[stream].replace(frame) {
            open.write(stream, &before, (time - before.time).max(1))?;
        }
        if stream == PICTURE {
            open.mind_the_gaps(time)?;
        }
        Ok(())
    }

    fn lasts(&self, stream: usize) -> i64 {
        if stream == PICTURE {
            self.frame_time
        } else {
            FRAME_TIME
        }
    }

    fn begin(&self, start: i64) -> Result<Open> {
        let partial = self.partial();
        if let Some(folder) = partial.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let begun = (|| -> Result<(IMFSinkWriter, Vec<u32>)> {
            let writer = mp4_writer(&partial)?;
            let picture = (self.picture)()?;
            let mut indexes = Vec::with_capacity(1 + self.sound.len());
            for stream in std::iter::once(&picture).chain(self.sound.iter().map(|sound| &sound.0)) {
                indexes.push(add_copied(&writer, stream)?);
            }
            unsafe { writer.BeginWriting()? };
            Ok((writer, indexes))
        })();
        let (writer, indexes) = begun.inspect_err(|_| {
            let _ = std::fs::remove_file(&partial);
        })?;
        let streams = indexes.len();
        Ok(Open {
            writer,
            indexes,
            start,
            end: None,
            held: vec![None; streams],
            reach: vec![start; streams],
        })
    }

    // flush remaining frames, finalize mp4, and delete partial on finalize error
    fn finish(mut self) -> std::result::Result<Option<Finished>, Box<dyn Error>> {
        let Some(mut open) = self.open.take() else {
            return Ok(None);
        };
        // best-effort write for final held frame per stream
        for stream in 0..open.held.len() {
            if let Some(last) = open.held[stream].take()
                && let Err(e) = open.write(stream, &last, self.lasts(stream))
            {
                eprintln!("the last frame of stream {stream} was not written: {e}");
            }
        }
        let closed = unsafe { open.writer.Finalize() };
        let Open {
            writer,
            start,
            reach,
            ..
        } = open;
        // release sink writer handle before modifying or renaming file
        drop(writer);

        let partial = self.partial();
        if let Err(e) = closed {
            let _ = std::fs::remove_file(&partial);
            return Err(e.into());
        }
        // metadata failures are non-fatal since finalized mp4 is playable
        tracks::settle(&partial);
        let length = reach[PICTURE] - start;
        let bookmarks: Vec<Bookmark> = self
            .bookmarks
            .iter()
            .filter(|(_, pressed)| *pressed >= start)
            .map(|(clip, pressed)| Bookmark {
                start: moment(clip - start),
                pressed: moment(pressed - start),
            })
            .collect();
        if let Err(e) = mp4::mark_bookmarks(&partial, &bookmarks) {
            eprintln!("the recording's bookmarks were not written into it: {e}");
        }
        if !self.held.is_empty()
            && let Err(e) = mp4::mark_sounds(&partial, &self.held)
        {
            eprintln!("what the recording's sound tracks hold was not written into it: {e}");
        }
        Ok(Some(Finished {
            // avoid overwriting existing clip from same second
            path: complete(&self.path)
                .map_err(|e| format!("it is whole, and is kept as {}: {e}", partial.display()))?,
            length,
            bookmarks: bookmarks.len(),
        }))
    }
}

impl Open {
    fn write(&self, stream: usize, frame: &Sample, lasts: i64) -> Result<()> {
        let sample = stamped(frame, frame.time - self.start, lasts)?;
        unsafe { self.writer.WriteSample(self.indexes[stream], &sample) }
    }

    // emit stream tick for stalled audio tracks so sink writer does not buffer everything in memory
    fn mind_the_gaps(&mut self, time: i64) -> Result<()> {
        for stream in PICTURE + 1..self.indexes.len() {
            if time - self.reach[stream] > STARVED {
                unsafe {
                    self.writer
                        .SendStreamTick(self.indexes[stream], time - self.start)?;
                }
                self.reach[stream] = time;
            }
        }
        Ok(())
    }
}

// 100 ns ticks clamped at zero
fn moment(ticks: i64) -> Duration {
    Duration::from_nanos(ticks.max(0) as u64 * 100)
}

fn length_in_words(ticks: i64) -> String {
    let seconds = (ticks.max(0) + SECOND / 2) / SECOND;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aac::Aac;
    use crate::com::start_media_foundation;

    #[test]
    fn lengths_are_told_in_hours_minutes_and_seconds() {
        assert_eq!(length_in_words(0), "0:00");
        assert_eq!(length_in_words(125 * SECOND), "2:05");
        assert_eq!(length_in_words(3723 * SECOND + SECOND / 2), "1:02:04");
        assert_eq!(length_in_words(-5), "0:00");
    }

    fn frame(at: i64, bytes: u32) -> Sample {
        Frame {
            time: at * FRAME_TIME,
            keyframe: true,
            payload: (0..bytes).map(filler).collect(),
        }
    }

    fn filler(position: u32) -> u8 {
        (position % 251) as u8
    }

    // verify shared buffer payload was not mutated by writer
    fn untouched(frame: &Sample) -> bool {
        (0..)
            .zip(frame.payload.iter())
            .all(|(position, byte)| *byte == filler(position))
    }

    // serialize tests sharing global finish list
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static FILES: Mutex<()> = Mutex::new(());
        FILES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn scratch(name: &str) -> PathBuf {
        std::env::var_os("ECHO_TEST_FOLDER")
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join(name)
    }

    #[test]
    #[ignore = "writes a large file to ECHO_TEST_FOLDER, or the temporary folder"]
    fn a_long_session_is_a_file_the_viewer_reads() {
        const FRAMES: i64 = 4000;
        let _alone = one_at_a_time();
        start_media_foundation();
        let gigabytes: f64 = std::env::var("ECHO_TEST_GB")
            .ok()
            .and_then(|size| size.parse().ok())
            .unwrap_or(0.2);
        let bytes = (gigabytes * 1e9 / FRAMES as f64) as u32;
        let path = scratch("echo-session-test.mp4");
        let partial = path.with_extension("mp4.partial");
        let _ = std::fs::remove_file(&path);

        // dummy aac media type for all streams
        let kind = || Aac::new(192_000).unwrap().stream().unwrap();
        let picture = Agile(kind());
        let file = SessionFile::start(
            &path,
            // capture whole agile wrapper for send
            move || Ok(Agile::clone(&picture).0),
            vec![Agile(kind()), Agile(kind())],
            vec![tracks::PC, tracks::MIC],
            FRAME_TIME,
            None,
        );
        let mut taps: Vec<_> = (0..3).map(|stream| file.tap(stream)).collect();
        for early in 0..10 {
            taps[1](&frame(early, 300));
        }
        let (large, small) = (frame(0, bytes), frame(0, 300));
        let at = |from: &Sample, at: i64| Frame {
            time: at * FRAME_TIME,
            ..from.clone()
        };
        let mut halfway = 0;
        for number in 10..10 + FRAMES {
            taps[PICTURE](&at(&large, number));
            taps[1](&at(&small, number));
            taps[2](&at(&small, number));
            if number == 10 + FRAMES / 2 {
                // verify streaming write to disk mid-session
                std::thread::sleep(Duration::from_secs(3));
                halfway = std::fs::metadata(&partial).map_or(0, |file| file.len());
            }
        }
        file.bookmark(5 * FRAME_TIME, 110 * FRAME_TIME);
        file.bookmark(1010 * FRAME_TIME, 2010 * FRAME_TIME);
        assert!(!file.gave_out());
        let collected = file.end();
        collected.recv_timeout(Duration::from_secs(60)).unwrap();
        finish();
        assert!(untouched(&large) && untouched(&small));

        let size = std::fs::metadata(&path).unwrap().len();
        let about = mp4::about(&path);
        let bookmarks = mp4::bookmarks(&path);
        println!(
            "{} bytes, {} of them written half way; it says it runs {:?} and holds {bookmarks:?}",
            size, halfway, about.duration
        );
        let muted = mp4::Muted {
            mic: true,
            ..mp4::Muted::default()
        };
        mp4::mark_muted(&path, muted).unwrap();
        assert_eq!(mp4::about(&path).muted, muted);
        assert_eq!(mp4::bookmarks(&path), bookmarks);
        assert_eq!(mp4::sounds(&path), Some(vec![tracks::PC, tracks::MIC]));
        if std::env::var_os("ECHO_TEST_KEEP").is_none() {
            std::fs::remove_file(&path).unwrap();
        }

        assert!(!partial.exists());
        assert!(size as f64 > gigabytes * 1e9);
        assert!(
            halfway as f64 > gigabytes * 1e9 / 4.,
            "little of it was on disk half way"
        );
        let length = about.duration.unwrap().as_secs_f64();
        let expected = (FRAMES * FRAME_TIME) as f64 / SECOND as f64;
        assert!(
            (length - expected).abs() < 0.1,
            "{length} s, not {expected}"
        );
        let milliseconds =
            |frames: i64| Duration::from_millis((frames * FRAME_TIME / 10_000) as u64);
        assert_eq!(
            bookmarks,
            [
                Bookmark {
                    start: Duration::ZERO,
                    pressed: milliseconds(100),
                },
                Bookmark {
                    start: milliseconds(1000),
                    pressed: milliseconds(2000),
                },
            ]
        );
    }

    fn frames_kept(name: &str, from: Option<i64>) -> f64 {
        let path = scratch(name);
        let _ = std::fs::remove_file(&path);
        write_session(&path, from);
        let length = mp4::about(&path).duration.unwrap();
        std::fs::remove_file(&path).unwrap();
        length.as_secs_f64() * SECOND as f64 / FRAME_TIME as f64
    }

    fn write_session(path: &Path, from: Option<i64>) {
        let _alone = one_at_a_time();
        start_media_foundation();
        let kind = || Aac::new(192_000).unwrap().stream().unwrap();
        let picture = Agile(kind());
        let file = SessionFile::start(
            path,
            move || Ok(Agile::clone(&picture).0),
            vec![Agile(kind())],
            Vec::new(),
            FRAME_TIME,
            from,
        );
        let mut taps: Vec<_> = (0..2).map(|stream| file.tap(stream)).collect();
        let small = frame(0, 300);
        for number in 0..200 {
            let at = Frame {
                time: number * FRAME_TIME,
                ..small.clone()
            };
            taps[1](&at);
            taps[PICTURE](&at);
        }
        let collected = file.end();
        collected.recv_timeout(Duration::from_secs(30)).unwrap();
        finish();
        assert!(untouched(&small));
    }

    #[test]
    fn a_recording_never_takes_the_place_of_a_file_of_the_same_second() {
        let folder = scratch(&format!("echo-same-second-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let name = folder.join("Alpha 2026-12-13 20-00-00.mp4");
        let recording = echo_core::library::claim(&name).unwrap();
        assert_eq!(recording, name);
        let clip = echo_core::library::claim(&name).unwrap();
        assert_eq!(clip, folder.join("Alpha 2026-12-13 20-00-00 (2).mp4"));
        std::fs::write(&name, b"not the recording").unwrap();
        write_session(&recording, None);
        assert_eq!(std::fs::read(&name).unwrap(), b"not the recording");
        let third = folder.join("Alpha 2026-12-13 20-00-00 (3).mp4");
        let length = mp4::about(&third).duration.unwrap().as_secs_f64();
        assert!((length * SECOND as f64 / FRAME_TIME as f64 - 200.).abs() < 2.);
        assert!(!unfinished(&name).exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_recording_that_runs_out_of_room_ends_and_is_kept() {
        let folder = scratch(&format!("echo-full-drive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let name = echo_core::library::claim(&folder.join("Alpha.mp4")).unwrap();
        let _alone = one_at_a_time();
        start_media_foundation();
        let kind = || Aac::new(192_000).unwrap().stream().unwrap();
        let picture = Agile(kind());
        let file = SessionFile::start_leaving(
            u64::MAX,
            &name,
            move || Ok(Agile::clone(&picture).0),
            vec![Agile(kind())],
            Vec::new(),
            FRAME_TIME,
            None,
        );
        let mut taps: Vec<_> = (0..2).map(|stream| file.tap(stream)).collect();
        for number in 0..200 {
            let small = frame(number, 300);
            taps[1](&small);
            taps[PICTURE](&small);
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while !file.gave_out() {
            assert!(Instant::now() < deadline, "it never ended by itself");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(file);
        finish();
        assert!(mp4::finished(&name).unwrap());
        assert!(mp4::about(&name).duration.unwrap() > Duration::ZERO);
        assert!(!unfinished(&name).exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_recording_given_no_picture_lets_its_name_go() {
        let folder = scratch(&format!("echo-no-picture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let name = echo_core::library::claim(&folder.join("Alpha.mp4")).unwrap();
        let _alone = one_at_a_time();
        start_media_foundation();
        let kind = Agile(Aac::new(192_000).unwrap().stream().unwrap());
        drop(SessionFile::start(
            &name,
            move || Ok(Agile::clone(&kind).0),
            Vec::new(),
            Vec::new(),
            FRAME_TIME,
            None,
        ));
        finish();
        assert!(!unfinished(&name).exists() && !name.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_held_off_holds_nothing_from_before_its_time() {
        let whole = frames_kept("echo-whole-test.mp4", None);
        assert!((whole - 200.).abs() < 2., "{whole} frames");
        let held = frames_kept("echo-held-test.mp4", Some(120 * FRAME_TIME));
        assert!((held - 80.).abs() < 2., "{held} frames");
        let between = frames_kept("echo-between-test.mp4", Some(120 * FRAME_TIME + 1));
        assert!((between - 79.).abs() < 2., "{between} frames");
    }

    #[test]
    #[ignore = "writes a file to ECHO_TEST_FOLDER, or the temporary folder"]
    fn a_sound_track_that_stops_does_not_hold_the_file_up() {
        const FRAMES: i64 = 2000;
        const BYTES: u32 = 100_000;
        let _alone = one_at_a_time();
        start_media_foundation();
        let path = scratch("echo-starved-test.mp4");
        let partial = path.with_extension("mp4.partial");
        let _ = std::fs::remove_file(&path);
        let kind = || Aac::new(192_000).unwrap().stream().unwrap();
        let picture = Agile(kind());
        let file = SessionFile::start(
            &path,
            // capture whole agile wrapper for send
            move || Ok(Agile::clone(&picture).0),
            vec![Agile(kind())],
            Vec::new(),
            FRAME_TIME,
            None,
        );
        let mut taps: Vec<_> = (0..2).map(|stream| file.tap(stream)).collect();
        let (large, small) = (frame(0, BYTES), frame(0, 300));
        for number in 0..FRAMES {
            taps[PICTURE](&Frame {
                time: number * FRAME_TIME,
                ..large.clone()
            });
            if number < 50 {
                taps[1](&Frame {
                    time: number * FRAME_TIME,
                    ..small.clone()
                });
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        let on_disk = std::fs::metadata(&partial).map_or(0, |file| file.len());
        let sent = FRAMES as u64 * u64::from(BYTES);
        println!("{on_disk} of {sent} bytes on disk before the file ended");
        drop(file);
        finish();
        let length = mp4::about(&path).duration;
        std::fs::remove_file(&path).unwrap();
        println!("it says it runs {length:?}");
        assert!(
            on_disk > sent / 2,
            "the file was held back: {on_disk} bytes"
        );
    }
}
