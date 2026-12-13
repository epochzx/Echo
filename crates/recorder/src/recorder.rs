//! The running pipeline: capture, convert, encode, buffer. Everything from the screen to
//! the replay buffer happens here, with sound running beside it on the same clock; saving a
//! clip reads the buffers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use echo_core::{config, displays};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::Media::MediaFoundation::IMFMediaType;
use windows::core::Result;

use crate::aac::FRAME_TIME;
use crate::audio::{Audio, Tracks};
use crate::buffer::{Frame, MEMORY, ReplayBuffer};
use crate::capture::{Capture, Source};
use crate::clip::{Frames, Stream, write_mp4};
use crate::clock::{self, SECOND};
use crate::com::{Agile, enter_apartment};
use crate::convert::Converter;
use crate::encoder::{Encoder, EncoderSettings};
use crate::gpu::Gpu;
use crate::session::{self, SessionFile};
use crate::spill::{Folder, Held, Spill};

/// How early a frame may be and still count as on time. Frames arrive on the display's
/// refresh, which never lines up exactly with the capture rate.
const EARLY: i64 = SECOND / 500;

/// The most slots filled with a repeated picture in one go.
const FILL_BURST: i64 = 4;

/// Slots that pass with no new picture before the screen counts as standing still and the
/// last picture is repeated. At 60 fps that is 67 ms, so anything moving at 15 fps or more
/// is left to capture alone.
const STILL_SLOTS: i64 = 4;

/// Looks in a row (one a second) with no new frame after which a recording that has made
/// frames counts as stopped (`Heartbeat`).
const STALLED_LOOKS: u32 = 5;

/// Whether a recording's picture has stopped coming, told how many frames it has made
/// once a look. A still screen is recorded as its last picture repeated, so frames come
/// all the time while the pipeline works, the game's window minimised or not; a picture
/// that fails to convert or submit, or an encoder whose thread has ended, makes none.
#[derive(Default)]
struct Heartbeat {
    frames: u64,
    /// Looks in a row that found no new frame.
    quiet: u32,
}

impl Heartbeat {
    /// True when frames were made once and none has been for `STALLED_LOOKS` looks, or
    /// the encoder's thread has `ended` since. Looks are counted, not time, so a PC asleep
    /// between two looks is not a stopped recording. One that has made no frame yet (a
    /// window that has drawn nothing since it was minimised) is left alone.
    fn stopped(&mut self, frames: u64, ended: bool) -> bool {
        if frames == self.frames {
            self.quiet = self.quiet.saturating_add(1);
        } else {
            self.frames = frames;
            self.quiet = 0;
        }
        frames > 0 && (ended || self.quiet >= STALLED_LOOKS)
    }
}

#[derive(Default)]
pub struct Stats {
    /// Frames handed to the encoder that were the previous picture again because the
    /// screen stood still.
    pub repeated: AtomicU64,
    /// Frames that were due but skipped because the encoder was not ready.
    pub skipped: AtomicU64,
    /// Frames that failed to convert or submit.
    pub failed: AtomicU64,
    /// Compressed frames that came back.
    pub encoded: AtomicU64,
}

pub struct Recorder {
    // Field order is drop order: capture stops delivering before anything it feeds goes.
    capture: Option<Capture>,
    /// The thread that repeats the picture while the screen stands still, and its off switch.
    pacer: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    encoder: Arc<Encoder>,
    audio: Option<Audio>,
    buffer: Arc<Mutex<ReplayBuffer>>,
    /// The file the session is being written to whole, while it is.
    file: Option<SessionFile>,
    stats: Arc<Stats>,
    /// The moment recording started, which every timestamp counts from.
    origin: i64,
    interval: i64,
    settings: EncoderSettings,
    heartbeat: Heartbeat,
    _gpu: Gpu,
}

impl Recorder {
    /// Starts recording picture and sound into the replay buffers. The picture is `only`,
    /// one window alone, or the whole primary monitor when there is none. `game` is the
    /// process whose sound is wanted when the settings ask for the game's sound alone.
    /// What a buffer longer than memory holds is kept on the drive of the capture folder
    /// `library`.
    pub fn start(
        capture: &config::Capture,
        audio: &config::Audio,
        only: Option<HWND>,
        game: Option<u32>,
        library: &Path,
    ) -> Result<Self> {
        // Zero for every timestamp, picture and sound alike.
        let origin = clock::now();
        let mut window = i64::from(capture.clip_seconds) * SECOND;
        let folder = if window > MEMORY {
            Folder::make(library)
                .inspect_err(|e| {
                    eprintln!(
                        "buffer: nothing can be kept in {} ({e}), so clips are {} s long",
                        library.display(),
                        MEMORY / SECOND
                    );
                    window = MEMORY;
                })
                .ok()
        } else {
            None
        };
        let mut starting = Starting {
            audio: Audio::start(audio, game, origin, window, folder.as_ref())?,
            encoder: None,
        };
        let gpu = Gpu::new()?;
        let source = match only {
            Some(only) => Source::window(only)?,
            // The display the settings name, or the primary one if that one is not there.
            None => Source::monitor(
                displays::chosen(&displays::connected(), capture.monitor).map_or_else(
                    || unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) },
                    |display| HMONITOR(display.handle as _),
                ),
            )?,
        };
        // The display is captured whole and scaled, if at all, on its way to the encoder.
        let (width, height) = capture.picture_size(source.width, source.height);
        let settings = EncoderSettings {
            width,
            height,
            fps: capture.fps,
            bitrate: capture.bitrate_mbps * 1_000_000,
            codec: capture.codec,
        };
        let interval = SECOND / i64::from(capture.fps);

        let stats = Arc::new(Stats::default());
        let buffer = Arc::new(Mutex::new(match &folder {
            Some(folder) => ReplayBuffer::spilling(window, MEMORY, Spill::start(folder, "video")),
            None => ReplayBuffer::new(window),
        }));

        let encoder = {
            let buffer = Arc::clone(&buffer);
            let stats = Arc::clone(&stats);
            Encoder::start(&gpu, settings, move |frame| {
                stats.encoded.fetch_add(1, Ordering::Relaxed);
                buffer
                    .lock()
                    .unwrap()
                    .push(frame.time, frame.keyframe, frame.bytes);
            })?
        };
        starting.encoder = Some(Arc::clone(&encoder));
        // H.264 where the card has no H.265 to give.
        let settings = EncoderSettings {
            codec: encoder.codec(),
            ..settings
        };

        let feed = Arc::new(Mutex::new(Agile(Feed {
            encoder: Arc::clone(&encoder),
            converter: Converter::new(
                &gpu,
                (source.width, source.height),
                (settings.width, settings.height),
                settings.fps,
            )?,
            interval,
            next: 0,
            origin,
            last: None,
            stats: Arc::clone(&stats),
        })));
        let capture = {
            let feed = Arc::clone(&feed);
            Capture::start(&gpu, &source, interval - EARLY, move |texture, time| {
                feed.lock().unwrap().0.frame(texture, time);
            })?
        };
        let stopping = Arc::new(AtomicBool::new(false));
        let pacer = {
            let stopping = Arc::clone(&stopping);
            std::thread::Builder::new()
                .name("frame pacer".into())
                .spawn(move || {
                    enter_apartment();
                    while !stopping.load(Ordering::Acquire) {
                        let wait = feed.lock().unwrap().0.fill(clock::now());
                        std::thread::sleep(wait);
                    }
                })
                .expect("spawning a thread")
        };

        // All of it is running: from here `stop` is what ends them.
        starting.encoder = None;
        Ok(Self {
            capture: Some(capture),
            pacer: Some((stopping, pacer)),
            encoder,
            audio: starting.audio.take(),
            buffer,
            file: None,
            stats,
            origin,
            interval,
            settings,
            heartbeat: Heartbeat::default(),
            _gpu: gpu,
        })
    }

    /// Whether the picture has stopped coming (`Heartbeat`): a graphics driver that reset,
    /// an encoder that failed. Asked once a look; nothing is recorded meanwhile, though the
    /// recording runs on.
    pub fn stalled(&mut self) -> bool {
        let frames = self.stats.encoded.load(Ordering::Relaxed);
        self.heartbeat.stopped(frames, self.encoder.ended())
    }

    pub fn describe(&self) -> String {
        format!(
            "{}x{} at {} fps, {} Mbps {} on {}",
            self.settings.width,
            self.settings.height,
            self.settings.fps,
            self.settings.bitrate / 1_000_000,
            self.settings.codec,
            self.encoder.name(),
        )
    }

    /// What sound is recorded.
    pub fn sound(&self) -> &str {
        self.audio.as_ref().map_or("none", Audio::describe)
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Takes what the replay buffer holds right now. Cheap: the frames are shared with the
    /// buffer, not copied, and those on the drive stay there until the file is written,
    /// so the slow part can happen elsewhere. The sound is collected when the clip is
    /// written, once it has caught up with the picture.
    pub fn clip(&self) -> Result<Clip> {
        let sound = self.audio.as_ref().map(Audio::tracks);
        Ok(Clip {
            frames: self.buffer.lock().unwrap().snapshot(),
            stream: Agile(self.encoder.output_type()?),
            last_duration: self.interval,
            pinned: sound.as_ref().map_or_else(Vec::new, |tracks| tracks.pin()),
            sound,
        })
    }

    /// Starts writing the session to `path` whole, from the newest keyframe the replay
    /// buffer holds: up to a keyframe interval before now, so that nothing of the moment
    /// it was asked for is missed. The replay buffers go on as they were. A session
    /// already being written is ended first.
    ///
    /// With `hold`, the file starts that long from now instead, on a keyframe asked for
    /// then, and holds nothing from before: the time in which the sound that says the
    /// recording has started is played, which is thereby not in the file.
    pub fn record(&mut self, path: &Path, hold: Option<Duration>) {
        self.end_recording();
        let from = hold.map(|hold| {
            let ticks = i64::try_from(hold.as_nanos() / 100).unwrap_or(i64::MAX);
            (clock::now() - self.origin).saturating_add(ticks)
        });
        let encoder = Arc::clone(&self.encoder);
        let sound = self.audio.as_ref().map(Audio::tracks);
        let file = SessionFile::start(
            path,
            move || encoder.output_type(),
            sound
                .as_ref()
                .map_or_else(Vec::new, |sound| sound.streams()),
            sound.as_ref().map_or_else(Vec::new, |sound| sound.held()),
            self.interval,
            from,
        );
        {
            // Under the one lock, so no frame is missed and none goes twice.
            let mut buffer = self.buffer.lock().unwrap();
            let mut tap = file.tap(session::PICTURE);
            // A file held off wants nothing the buffer already holds.
            if from.is_some() || buffer.since_keyframe().iter().all(&mut tap) {
                buffer.tap(tap);
            }
        }
        if let Some(from) = from {
            self.encoder.keyframe_from(from);
        }
        if let Some(sound) = sound {
            sound.tap(|track| file.tap(session::PICTURE + 1 + track));
        }
        self.file = Some(file);
    }

    /// The file the session is being written to, while it is.
    pub fn recording(&self) -> Option<&Path> {
        self.file.as_ref().map(SessionFile::path)
    }

    /// Whether the session's file has stopped being written without being asked to.
    pub fn recording_gave_out(&self) -> bool {
        self.file.as_ref().is_some_and(SessionFile::gave_out)
    }

    /// Marks, in the session's file, the clip a press of the clip key has just taken:
    /// where its first picture is, which is the keyframe it starts on, and now. Nothing
    /// if the session is not being written.
    pub fn bookmark(&self, clip: &Clip) {
        if let (Some(file), Some(first)) = (&self.file, clip.frames.first()) {
            file.bookmark(first.time, clock::now() - self.origin);
        }
    }

    /// Ends the session's file with the newest picture. The file is finished off on a
    /// thread of its own. What comes back hears when it has the sound of its last moment.
    pub fn end_recording(&mut self) -> Option<Receiver<()>> {
        let file = self.file.take()?;
        self.buffer.lock().unwrap().untap();
        Some(file.end())
    }

    pub fn stop(mut self) {
        if let Some((stopping, pacer)) = self.pacer.take() {
            stopping.store(true, Ordering::Release);
            let _ = pacer.join();
        }
        self.capture = None;
        // What is still inside the encoder comes out, and goes to a session's file too.
        self.encoder.stop();
        // The file has its last picture: the sound runs on until it has caught up.
        if let Some(collected) = self.end_recording() {
            let _ = collected.recv_timeout(2 * session::SOUND_PATIENCE);
        }
        if let Some(audio) = self.audio.take() {
            audio.stop();
        }
    }
}

/// The parts of a recording that run on threads of their own, while the rest of it is still
/// being started. Dropped, it stops them: a recording that fails to start part way would
/// otherwise leave its sound being recorded, and its encoder waiting, for as long as the
/// recorder runs.
struct Starting {
    audio: Option<Audio>,
    encoder: Option<Arc<Encoder>>,
}

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(encoder) = self.encoder.take() {
            encoder.stop();
        }
        if let Some(audio) = self.audio.take() {
            audio.stop();
        }
    }
}

/// The picture of one clip, and where to get its sound, ready to be written to a file on
/// any thread.
pub struct Clip {
    pub frames: Vec<Frame<Held>>,
    stream: Agile<IMFMediaType>,
    last_duration: i64,
    sound: Option<Arc<Tracks>>,
    /// The sound held for it when it was asked for, where the buffer keeps sound on the
    /// drive (`Tracks::pin`).
    pinned: Vec<Frame<Held>>,
}

pub struct Written {
    /// Where it was written: `path`, or the next free name where a file was there.
    pub path: PathBuf,
    /// Length of the clip in 100 ns units.
    pub duration: i64,
    pub sound_tracks: usize,
}

impl Clip {
    pub fn write(&self, path: &Path) -> Result<Written> {
        let (Some(first), Some(last)) = (self.frames.first(), self.frames.last()) else {
            return Ok(Written {
                path: path.to_owned(),
                duration: 0,
                sound_tracks: 0,
            });
        };
        // The picture decides where the clip starts and ends; sound is cut to fit.
        let start = first.time;
        let end = last.time + self.last_duration;
        let sound = self.sound.as_ref().map_or_else(Vec::new, |tracks| {
            tracks.between_pinned(&self.pinned, start, end, session::SOUND_PATIENCE)
        });

        let mut streams = vec![Stream {
            media: &self.stream.0,
            frames: Frames::Held(&self.frames),
            last_duration: self.last_duration,
        }];
        streams.extend(sound.iter().map(|track| Stream {
            media: &track.stream.0,
            frames: Frames::Kept(&track.frames),
            last_duration: FRAME_TIME,
        }));
        let held = match &self.sound {
            Some(tracks) if !sound.is_empty() => tracks.held(),
            _ => Vec::new(),
        };
        Ok(Written {
            path: write_mp4(path, start, &streams, &held)?,
            duration: end - start,
            sound_tracks: sound.len(),
        })
    }
}

/// The capture callback's side of the pipeline: decides whether a frame is due, and if so
/// converts it and hands it to the encoder.
struct Feed {
    encoder: Arc<Encoder>,
    converter: Converter,
    interval: i64,
    /// The next unused slot. Time is cut into slots one frame interval long, counted from
    /// `origin`, and each slot takes at most one frame.
    next: i64,
    /// The moment recording started, on the clock frames are stamped with. Timestamps in
    /// the stream count from it, as the sound's do.
    origin: i64,
    /// The newest picture, kept for `fill`. Capture keeps it valid until it sends another.
    last: Option<ID3D11Texture2D>,
    stats: Arc<Stats>,
}

impl Feed {
    /// Called on a timer with the time now. Windows sends a frame only when the screen
    /// changes, so on a still screen (a loading screen, a menu, a paused game) the video
    /// would stop while the clock and the sound ran on. Slots capture has left empty are
    /// given the last picture again, which keeps frames flowing, keyframes about a second
    /// apart, and the end of the video at the present.
    ///
    /// Returns how long until it is worth calling again.
    fn fill(&mut self, now: i64) -> Duration {
        let current = (now - self.origin).div_euclid(self.interval);
        // Only once the screen has really stood still. Stepping in sooner competes with
        // capture for the encoder: a repeat takes the opening a new picture was about to
        // use, and the new picture is lost. Measured in a game: 9 pictures in 12 s.
        self.repeat(current - STILL_SLOTS, 0);
        let due = (self.next + STILL_SLOTS) * self.interval + self.origin - now;
        Duration::from_nanos(due.clamp(SECOND / 1000, STILL_SLOTS * self.interval) as u64 * 100)
    }

    /// Gives the last picture to every empty slot up to and including `through`, for as
    /// long as the encoder would take more than `spare` frames. A slot left empty plays as
    /// the picture before it held a moment longer, which looks the same.
    fn repeat(&mut self, through: i64, spare: u32) {
        if through - self.next >= FILL_BURST {
            // Held up for a while. The slots missed stay empty, as a pause in the video.
            self.next = through;
        }
        while self.next <= through && self.encoder.wanted() > spare {
            let Some(texture) = self.last.clone() else {
                break;
            };
            match self.encode(&texture, self.next * self.interval) {
                Ok(true) => {
                    self.stats.repeated.fetch_add(1, Ordering::Relaxed);
                    self.next += 1;
                }
                Ok(false) => break,
                Err(_) => {
                    self.stats.failed.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
        }
    }

    fn frame(&mut self, texture: &ID3D11Texture2D, time: i64) {
        let now = time - self.origin;
        let current = (now + EARLY).div_euclid(self.interval);
        if current > self.next + 1 {
            // The screen stood still and has just moved, between two visits of the timer.
            // The slots since belong to the picture that was showing, not to this one. The
            // encoder's last opening is kept for this one: a new picture matters more.
            self.repeat(current - 1, 1);
        }
        self.last = Some(texture.clone());
        if current < self.next {
            return;
        }
        if !self.encoder.wants_frame() {
            self.stats.skipped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Frames arrive on the display's refresh, a slot late as often as not. One that is a
        // single slot late still fills the slot that was waiting, so the rate holds. Later
        // than that, with the slots between not filled above, leaves a pause in the video.
        let slot = if current > self.next + 1 {
            current
        } else {
            self.next
        };
        // Stamping the slot, not the arrival, gives evenly spaced frames like Medal's.
        match self.encode(texture, slot * self.interval) {
            Ok(true) => self.next = slot + 1,
            Ok(false) => {
                self.stats.skipped.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                let failures = self.stats.failed.fetch_add(1, Ordering::Relaxed) + 1;
                if failures.is_power_of_two() {
                    eprintln!("frame {failures} failed: {e}");
                }
            }
        }
    }

    fn encode(&mut self, texture: &ID3D11Texture2D, time: i64) -> Result<bool> {
        let Some((sample, target)) = self.encoder.allocate()? else {
            return Ok(false);
        };
        self.converter.convert(texture, &target)?;
        self.encoder.submit(&sample, time, self.interval)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use echo_core::config::{Audio, Capture, ClipTarget, Codec, PcAudio};
    use windows::Win32::Foundation::{CloseHandle, HLOCAL, LocalFree};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
        IDXGIAdapter3, IDXGIFactory1,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetProcessHandleCount, GetThreadDescription,
        OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };
    use windows::core::Interface;

    use super::*;
    use crate::com::start_media_foundation;

    /// What this process holds: private bytes and GPU memory in MB, and open handles.
    ///
    /// The GPU memory is Direct3D's own count. The `GPU Process Memory` counter is no use
    /// here: it goes up by a picture each time capture starts and stays up, with nothing
    /// held (`docs/benchmarks.md`).
    fn held(adapter: &IDXGIAdapter3) -> (f64, f64, u32) {
        const MB: f64 = 1024.0 * 1024.0;
        unsafe {
            let mut gpu = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut gpu)
                .unwrap();
            let mut handles = 0;
            GetProcessHandleCount(GetCurrentProcess(), &mut handles).unwrap();
            (
                crate::memory::private(),
                gpu.CurrentUsage as f64 / MB,
                handles,
            )
        }
    }

    #[test]
    fn a_recording_whose_picture_stops_coming_is_told_apart() {
        let mut heart = Heartbeat::default();
        // Nothing made yet, however long: a window that has drawn nothing is no fault.
        for _ in 0..20 {
            assert!(!heart.stopped(0, false));
        }
        // Frames coming, then none for the looks it takes.
        for frames in [60, 120, 180] {
            assert!(!heart.stopped(frames, false));
        }
        for _ in 1..STALLED_LOOKS {
            assert!(!heart.stopped(180, false));
        }
        assert!(heart.stopped(180, false));
        // One frame more starts the count again.
        assert!(!heart.stopped(181, false));
        // The encoder's thread ended is told at once, once it had made frames.
        assert!(heart.stopped(240, true));
        assert!(!Heartbeat::default().stopped(0, true));
    }

    #[test]
    #[ignore = "starts the GPU's encoder and gives it nothing"]
    fn an_encoder_given_nothing_stops() {
        start_media_foundation();
        let settings = EncoderSettings {
            width: 1280,
            height: 720,
            fps: 60,
            bitrate: 20_000_000,
            codec: Codec::H265,
        };
        // What a recording does when it fails to start after its encoder has. Were the
        // encoder to wait for a frame before it stopped, this would never return.
        let gpu = Gpu::new().unwrap();
        drop(Starting {
            audio: None,
            encoder: Some(Encoder::start(&gpu, settings, |_| {}).unwrap()),
        });
        assert_eq!(threads_named("encoder events"), 0);
    }

    /// How many of this process's threads carry this name.
    fn threads_named(name: &str) -> usize {
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).unwrap();
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut count = 0;
            let mut more = Thread32First(snapshot, &mut entry);
            while more.is_ok() {
                if entry.th32OwnerProcessID == GetCurrentProcessId()
                    && let Ok(thread) =
                        OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, entry.th32ThreadID)
                {
                    if let Ok(text) = GetThreadDescription(thread) {
                        count += usize::from(text.to_string().is_ok_and(|text| text == name));
                        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
                    }
                    let _ = CloseHandle(thread);
                }
                more = Thread32Next(snapshot, &mut entry);
            }
            let _ = CloseHandle(snapshot);
            count
        }
    }

    #[test]
    #[ignore = "starts recording the PC's sound, not the microphone, and stops at once"]
    fn a_recording_that_fails_to_start_leaves_nothing_running() {
        start_media_foundation();
        let audio = Audio {
            pc: PcAudio::All,
            mic: false,
            ..Audio::default()
        };
        // There is no such window, so the picture cannot start. The sound, which starts
        // first, already has.
        let nowhere = HWND(1 as _);
        for _ in 0..3 {
            assert!(
                Recorder::start(
                    &Capture::default(),
                    &audio,
                    Some(nowhere),
                    None,
                    &std::env::temp_dir()
                )
                .is_err()
            );
        }
        assert_eq!(threads_named("audio"), 0);
        assert_eq!(threads_named("encoder events"), 0);
    }

    /// Records for 45 s with a clip length of a minute, so the oldest 15 s of what is held
    /// are on the drive, and saves a clip of it all. The clip is deleted unless
    /// `ECHO_TEST_KEEP` is set, for `ffprobe` and `ffmpeg` to measure it; it shows the
    /// screen, so it is never looked at.
    #[test]
    #[ignore = "records the main display and the PC's sound, not the microphone, for 45 s, \
                to ECHO_TEST_FOLDER's drive, or the temporary folder's"]
    fn a_clip_longer_than_memory_is_read_back_from_the_drive() {
        start_media_foundation();
        let capture = Capture {
            target: ClipTarget::Desktop,
            clip_seconds: 60,
            ..Capture::default()
        };
        let audio = Audio {
            pc: PcAudio::All,
            mic: false,
            ..Audio::default()
        };
        let library = std::env::var_os("ECHO_TEST_FOLDER")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join(format!("echo-long-recording-{}", std::process::id()));
        let path = library.join("echo-long-clip-test.mp4");

        let recorder = Recorder::start(&capture, &audio, None, None, &library).unwrap();
        std::thread::sleep(Duration::from_secs(45));
        let clip = recorder.clip().unwrap();
        let on_drive = clip
            .frames
            .iter()
            .filter(|frame| matches!(frame.payload, Held::Disk(_)))
            .count();
        let written = clip.write(&path).unwrap();
        recorder.stop();
        drop(clip);
        let left = library.join(crate::spill::FOLDER).exists();

        let path = &written.path;
        let about = echo_core::mp4::about(path);
        println!(
            "{}: {} sound tracks, runs {:?} ({:.2} s by its frames), {on_drive} frames read \
             from the drive",
            path.display(),
            written.sound_tracks,
            about.duration,
            written.duration as f64 / SECOND as f64
        );
        if std::env::var_os("ECHO_TEST_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&library);
        }
        assert!(
            !left,
            "nothing is left on the drive once the recording has stopped"
        );
        assert!(on_drive > 0);
        let length = about.duration.expect("a file that says how long it runs");
        assert!(
            (43.0..46.0).contains(&length.as_secs_f64()),
            "it runs {length:?}"
        );
        assert_eq!(written.sound_tracks, 3);
    }

    /// Records for a quarter of a minute, the session to a file for the last ten seconds
    /// of it, and reads back what the file says. The file is deleted unless
    /// `ECHO_TEST_KEEP` is set, for `ffprobe` to measure it; it shows the screen, so it
    /// is never looked at.
    #[test]
    #[ignore = "records the main display and the PC's sound, and the microphone only with \
                ECHO_TEST_MIC, to a file in ECHO_TEST_FOLDER, or the temporary folder, for a \
                quarter of a minute"]
    fn a_session_is_written_to_a_file_while_clips_are_still_kept() {
        start_media_foundation();
        let capture = Capture {
            target: ClipTarget::Desktop,
            // Short, so that a clip can start after the file does.
            clip_seconds: 5,
            ..Capture::default()
        };
        // `ECHO_TEST_MIC` records the microphone too, for the four tracks of the settings
        // as they ship.
        let mic = std::env::var_os("ECHO_TEST_MIC").is_some();
        let audio = Audio {
            pc: PcAudio::All,
            mic,
            ..Audio::default()
        };
        let path = std::env::var_os("ECHO_TEST_FOLDER")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join("echo-recorded-test.mp4");
        let _ = std::fs::remove_file(&path);

        let mut recorder =
            Recorder::start(&capture, &audio, None, None, &std::env::temp_dir()).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert!(recorder.recording().is_none());
        recorder.record(&path, None);
        assert_eq!(recorder.recording(), Some(path.as_path()));
        std::thread::sleep(Duration::from_secs(3));
        // The clip key: the clip is saved from the buffer as ever, and marked in the file.
        let clip = recorder.clip().unwrap();
        recorder.bookmark(&clip);
        // And again once the buffer has moved on past the file's start.
        std::thread::sleep(Duration::from_secs(6));
        let later = recorder.clip().unwrap();
        recorder.bookmark(&later);
        let (first, last) = (later.frames.first().unwrap(), later.frames.last().unwrap());
        let held = Duration::from_nanos((last.time - first.time) as u64 * 100);
        std::thread::sleep(Duration::from_secs(1));
        assert!(!recorder.recording_gave_out());
        recorder.stop();
        session::finish();

        let about = echo_core::mp4::about(&path);
        let bookmarks = echo_core::mp4::bookmarks(&path);
        let sounds = echo_core::mp4::sounds(&path);
        let size = std::fs::metadata(&path).map_or(0, |file| file.len());
        println!(
            "{}: {size} bytes, runs {:?}, holds {bookmarks:?}; the clip holds {} frames",
            path.display(),
            about.duration,
            clip.frames.len()
        );
        if std::env::var_os("ECHO_TEST_KEEP").is_none() {
            let _ = std::fs::remove_file(&path);
        }
        // From the keyframe before it was asked for, up to a second early, to the end.
        let length = about.duration.expect("a file that says how long it runs");
        assert!(
            (9.9..11.6).contains(&length.as_secs_f64()),
            "it runs {length:?}"
        );
        // The PC's sound with Discord kept apart, as it always is with no playback device
        // named: the two mixed, then each alone.
        use echo_core::tracks::{DISCORD, GAME, MIC, layout};
        let wanted = if mic {
            layout(GAME | MIC | DISCORD)
        } else {
            vec![GAME | DISCORD, GAME, DISCORD]
        };
        assert_eq!(sounds, Some(wanted));
        // The first clip starts before the file does, so its mark is at the file's start.
        assert_eq!(bookmarks.len(), 2);
        assert_eq!(bookmarks[0].start, Duration::ZERO);
        assert!(
            (2.9..4.2).contains(&bookmarks[0].pressed.as_secs_f64()),
            "pressed at {:?}",
            bookmarks[0].pressed
        );
        // The second starts inside it, and is marked at its own first picture: from the
        // mark to the press is as long as the clip's pictures run, give or take a frame.
        let marked = bookmarks[1].pressed - bookmarks[1].start;
        assert!(bookmarks[1].start > Duration::from_secs(2), "{bookmarks:?}");
        assert!(
            marked.abs_diff(held) < Duration::from_millis(100),
            "marked {marked:?} before the press, the clip holds {held:?}"
        );
        assert!(
            (5.0..6.3).contains(&held.as_secs_f64()),
            "the clip holds {held:?}"
        );
        // The replay buffer went on holding everything since the start.
        assert!(clip.frames.len() > 200, "{} frames", clip.frames.len());
    }

    /// A session's file held off for 0.7 s, then recorded until 3 s after it was asked
    /// for: prints how long the file runs, which says how soon after its time was up it
    /// started. That is at once where the encoder gives a keyframe when asked, and up
    /// to a second later where it does not. The file shows the screen, is never looked
    /// at, and is deleted.
    #[test]
    #[ignore = "records the main display, without sound, to a file in ECHO_TEST_FOLDER, \
                or the temporary folder, for three seconds"]
    fn a_file_held_off_starts_when_its_time_is_up() {
        const HOLD: Duration = Duration::from_millis(700);
        const ASKED: Duration = Duration::from_secs(3);
        start_media_foundation();
        let capture = Capture {
            target: ClipTarget::Desktop,
            ..Capture::default()
        };
        let audio = Audio {
            pc: PcAudio::Off,
            mic: false,
            ..Audio::default()
        };
        let path = std::env::var_os("ECHO_TEST_FOLDER")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join("echo-held-off-test.mp4");
        let _ = std::fs::remove_file(&path);

        let mut recorder =
            Recorder::start(&capture, &audio, None, None, &std::env::temp_dir()).unwrap();
        std::thread::sleep(Duration::from_millis(2300));
        recorder.record(&path, Some(HOLD));
        std::thread::sleep(ASKED);
        recorder.stop();
        session::finish();

        let length = echo_core::mp4::about(&path).duration;
        let _ = std::fs::remove_file(&path);
        let length = length.expect("a file that says how long it runs");
        let most = ASKED - HOLD;
        println!(
            "it runs {length:?}: it started {:?} after its time was up",
            most.saturating_sub(length)
        );
        // Not before its time, give or take what stopping takes, and no later than the
        // next keyframe the clock brings.
        assert!(length <= most + Duration::from_millis(300), "{length:?}");
        assert!(length >= most - Duration::from_millis(1200), "{length:?}");
    }

    /// What a recording started before the last has stopped holds, against one started
    /// after: the new one's start, beside the last one whole.
    #[test]
    #[ignore = "records the main display, without sound, into memory five times"]
    fn a_recording_started_beside_the_last() {
        start_media_foundation();
        let adapter: IDXGIAdapter3 = unsafe {
            CreateDXGIFactory1::<IDXGIFactory1>()
                .unwrap()
                .EnumAdapters1(0)
                .unwrap()
                .cast()
                .unwrap()
        };
        let capture = Capture {
            target: ClipTarget::Desktop,
            ..Capture::default()
        };
        let audio = Audio {
            pc: PcAudio::Off,
            mic: false,
            ..Audio::default()
        };
        let start = || {
            let recorder =
                Recorder::start(&capture, &audio, None, None, &std::env::temp_dir()).unwrap();
            std::thread::sleep(Duration::from_secs(3));
            recorder
        };
        // The first loads the encoder and the capture machinery for good.
        start().stop();

        let last = start();
        let alone = held(&adapter);
        last.stop();
        let next = start();
        let after = held(&adapter);
        let beside = start();
        let both = held(&adapter);
        next.stop();
        beside.stop();
        for (label, (private, gpu, _)) in [
            ("one recording", alone),
            ("the next, started after", after),
            ("the next, started beside", both),
        ] {
            println!("{label}: {private:.0} MB private, {gpu:.0} MB on the GPU");
        }
    }

    #[test]
    #[ignore = "records the main display, without sound, into memory ten times over"]
    fn a_stopped_recording_gives_its_memory_back() {
        const WARM_UP: usize = 2;
        const RECORDINGS: usize = 8;
        start_media_foundation();
        let adapter: IDXGIAdapter3 = unsafe {
            CreateDXGIFactory1::<IDXGIFactory1>()
                .unwrap()
                .EnumAdapters1(0)
                .unwrap()
                .cast()
                .unwrap()
        };
        let capture = Capture {
            target: ClipTarget::Desktop,
            ..Capture::default()
        };
        let audio = Audio {
            pc: PcAudio::Off,
            mic: false,
            ..Audio::default()
        };
        let record = |label: &str| {
            let recorder =
                Recorder::start(&capture, &audio, None, None, &std::env::temp_dir()).unwrap();
            std::thread::sleep(Duration::from_secs(2));
            recorder.stop();
            // The GPU lets go of what was released a moment later.
            std::thread::sleep(Duration::from_millis(500));
            let now = held(&adapter);
            println!(
                "{label}: {:.0} MB private, {:.0} MB on the GPU, {} handles",
                now.0, now.1, now.2
            );
            now
        };

        // The first recordings load the encoder and the capture machinery for good.
        let mut before = (0.0, 0.0, 0);
        for round in 1..=WARM_UP {
            before = record(&format!("warm-up {round}"));
        }
        let mut after = before;
        for round in 1..=RECORDINGS {
            after = record(&format!("recording {round}"));
        }

        let each = |from: f64, to: f64| (to - from) / RECORDINGS as f64;
        let (private, gpu) = (each(before.0, after.0), each(before.1, after.1));
        assert!(
            private < 5.0 && gpu < 5.0,
            "each stopped recording left {private:.1} MB private and {gpu:.1} MB on the GPU behind"
        );
    }
}
