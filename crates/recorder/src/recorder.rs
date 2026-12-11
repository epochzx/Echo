//! The running pipeline: capture, convert, encode, buffer. Everything from the screen to
//! the replay buffer happens here, with sound running beside it on the same clock; saving a
//! clip reads the buffers.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use replay_core::{config, displays};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::Media::MediaFoundation::{IMFMediaType, IMFSample};
use windows::core::Result;

use crate::aac::FRAME_TIME;
use crate::audio::{Audio, Tracks};
use crate::buffer::{Frame, ReplayBuffer};
use crate::capture::{Capture, Source};
use crate::clip::{Stream, write_mp4};
use crate::clock::{self, SECOND};
use crate::com::{Agile, enter_apartment};
use crate::convert::Converter;
use crate::encoder::{Encoder, EncoderSettings};
use crate::gpu::Gpu;

/// How long a clip being saved waits for its last moment of sound. Sound is buffered in
/// blocks and a silent source is only filled in after a pause, so it trails the picture.
const SOUND_PATIENCE: Duration = Duration::from_millis(600);

/// How early a frame may be and still count as on time. Frames arrive on the display's
/// refresh, which never lines up exactly with the capture rate.
const EARLY: i64 = SECOND / 500;

/// The most slots filled with a repeated picture in one go.
const FILL_BURST: i64 = 4;

/// Slots that pass with no new picture before the screen counts as standing still and the
/// last picture is repeated. At 60 fps that is 67 ms, so anything moving at 15 fps or more
/// is left to capture alone.
const STILL_SLOTS: i64 = 4;

#[derive(Default)]
pub struct Stats {
    /// Frames handed to the encoder.
    pub submitted: AtomicU64,
    /// Of those, frames that were the previous picture again because the screen stood still.
    pub repeated: AtomicU64,
    /// Frames that were due but skipped because the encoder was not ready.
    pub skipped: AtomicU64,
    /// Frames that failed to convert or submit.
    pub failed: AtomicU64,
    /// Compressed frames that came back.
    pub encoded: AtomicU64,
    pub bytes: AtomicU64,
}

pub struct Recorder {
    // Field order is drop order: capture stops delivering before anything it feeds goes.
    capture: Option<Capture>,
    /// The thread that repeats the picture while the screen stands still, and its off switch.
    pacer: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
    encoder: Arc<Encoder>,
    audio: Option<Audio>,
    buffer: Arc<Mutex<ReplayBuffer<Agile<IMFSample>>>>,
    stats: Arc<Stats>,
    interval: i64,
    settings: EncoderSettings,
    _gpu: Gpu,
}

impl Recorder {
    /// Starts recording picture and sound into the replay buffers. The picture is `only`,
    /// one window alone, or the whole primary monitor when there is none. `game` is the
    /// process whose sound is wanted when the settings ask for the game's sound alone.
    pub fn start(
        capture: &config::Capture,
        audio: &config::Audio,
        only: Option<HWND>,
        game: Option<u32>,
    ) -> Result<Self> {
        // Zero for every timestamp, picture and sound alike.
        let origin = clock::now();
        let window = i64::from(capture.clip_seconds) * SECOND;
        let audio = Audio::start(audio, game, origin, window)?;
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
        let buffer = Arc::new(Mutex::new(ReplayBuffer::new(window)));

        let encoder = {
            let buffer = Arc::clone(&buffer);
            let stats = Arc::clone(&stats);
            Encoder::start(&gpu, settings, move |frame| {
                stats.encoded.fetch_add(1, Ordering::Relaxed);
                stats
                    .bytes
                    .fetch_add(u64::from(frame.bytes), Ordering::Relaxed);
                buffer
                    .lock()
                    .unwrap()
                    .push(frame.time, frame.keyframe, frame.sample);
            })?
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

        Ok(Self {
            capture: Some(capture),
            pacer: Some((stopping, pacer)),
            encoder,
            audio,
            buffer,
            stats,
            interval,
            settings,
            _gpu: gpu,
        })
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
    pub fn sound(&self) -> &'static str {
        self.audio.as_ref().map_or("none", Audio::describe)
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Takes what the replay buffer holds right now. Cheap: the frames are shared with the
    /// buffer, not copied, so the slow part, writing the file, can happen elsewhere. The
    /// sound is collected when the clip is written, once it has caught up with the picture.
    pub fn clip(&self) -> Result<Clip> {
        Ok(Clip {
            frames: self.buffer.lock().unwrap().snapshot(),
            stream: Agile(self.encoder.output_type()?),
            last_duration: self.interval,
            sound: self.audio.as_ref().map(Audio::tracks),
        })
    }

    pub fn stop(mut self) {
        if let Some((stopping, pacer)) = self.pacer.take() {
            stopping.store(true, Ordering::Release);
            let _ = pacer.join();
        }
        self.capture = None;
        self.encoder.stop();
        if let Some(audio) = self.audio.take() {
            audio.stop();
        }
    }
}

/// The picture of one clip, and where to get its sound, ready to be written to a file on
/// any thread.
pub struct Clip {
    pub frames: Vec<Frame<Agile<IMFSample>>>,
    stream: Agile<IMFMediaType>,
    last_duration: i64,
    sound: Option<Arc<Tracks>>,
}

pub struct Written {
    /// Length of the clip in 100 ns units.
    pub duration: i64,
    pub sound_tracks: usize,
}

impl Clip {
    pub fn write(&self, path: &Path) -> Result<Written> {
        let (Some(first), Some(last)) = (self.frames.first(), self.frames.last()) else {
            return Ok(Written {
                duration: 0,
                sound_tracks: 0,
            });
        };
        // The picture decides where the clip starts and ends; sound is cut to fit.
        let start = first.time;
        let end = last.time + self.last_duration;
        let sound = self.sound.as_ref().map_or_else(Vec::new, |tracks| {
            tracks.between(start, end, SOUND_PATIENCE)
        });

        let mut streams = vec![Stream {
            media: &self.stream.0,
            frames: &self.frames,
            last_duration: self.last_duration,
        }];
        streams.extend(sound.iter().map(|track| Stream {
            media: &track.stream.0,
            frames: &track.frames,
            last_duration: FRAME_TIME,
        }));
        write_mp4(path, start, &streams)?;
        Ok(Written {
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
                    self.stats.submitted.fetch_add(1, Ordering::Relaxed);
                    self.stats.repeated.fetch_add(1, Ordering::Relaxed);
                    self.next += 1;
                }
                _ => break,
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
            Ok(true) => {
                self.stats.submitted.fetch_add(1, Ordering::Relaxed);
                self.next = slot + 1;
            }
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
