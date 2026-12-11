//! The running pipeline: capture, convert, encode, buffer. Everything from the screen to
//! the replay buffer happens here; saving a clip reads the buffer.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use replay_core::config;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::Media::MediaFoundation::{IMFMediaType, IMFSample};
use windows::core::Result;

use crate::buffer::{Frame, ReplayBuffer};
use crate::capture::{Capture, Source};
use crate::clip::{Written, write_mp4};
use crate::com::Agile;
use crate::convert::Converter;
use crate::encoder::{Encoder, EncoderSettings};
use crate::gpu::Gpu;

/// 100 ns units in a second, the unit of every timestamp here.
pub const SECOND: i64 = 10_000_000;

/// How early a frame may be and still count as on time. Frames arrive on the display's
/// refresh, which never lines up exactly with the capture rate.
const EARLY: i64 = SECOND / 500;

#[derive(Default)]
pub struct Stats {
    /// Frames handed to the encoder.
    pub submitted: AtomicU64,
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
    encoder: Arc<Encoder>,
    buffer: Arc<Mutex<ReplayBuffer<Agile<IMFSample>>>>,
    stats: Arc<Stats>,
    interval: i64,
    settings: EncoderSettings,
    _gpu: Gpu,
}

impl Recorder {
    /// Starts recording the primary monitor into the replay buffer.
    pub fn start(capture: &config::Capture) -> Result<Self> {
        let gpu = Gpu::new()?;
        let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let source = Source::monitor(monitor)?;
        let settings = EncoderSettings {
            // The encoder's NV12 format needs even dimensions.
            width: source.width & !1,
            height: source.height & !1,
            fps: capture.fps,
            bitrate: capture.bitrate_mbps * 1_000_000,
            codec: capture.codec,
        };
        let interval = SECOND / i64::from(capture.fps);

        let stats = Arc::new(Stats::default());
        let buffer = Arc::new(Mutex::new(ReplayBuffer::new(
            i64::from(capture.clip_seconds) * SECOND,
        )));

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

        let mut feed = Agile(Feed {
            encoder: Arc::clone(&encoder),
            converter: Converter::new(&gpu, settings.width, settings.height, settings.fps)?,
            interval,
            next: 0,
            origin: None,
            stats: Arc::clone(&stats),
        });
        let capture = Capture::start(&gpu, &source, interval - EARLY, move |texture, time| {
            // Capture `feed` whole, so the closure owns the `Agile` and not its fields.
            let feed = &mut feed;
            feed.0.frame(texture, time);
        })?;

        Ok(Self {
            capture: Some(capture),
            encoder,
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

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Takes what the replay buffer holds right now. Cheap: the frames are shared with the
    /// buffer, not copied, so the slow part, writing the file, can happen elsewhere.
    pub fn clip(&self) -> Result<Clip> {
        Ok(Clip {
            frames: self.buffer.lock().unwrap().snapshot(),
            stream: Agile(self.encoder.output_type()?),
            last_duration: self.interval,
        })
    }

    pub fn stop(mut self) {
        self.capture = None;
        self.encoder.stop();
    }
}

/// The frames of one clip, ready to be written to a file on any thread.
pub struct Clip {
    pub frames: Vec<Frame<Agile<IMFSample>>>,
    stream: Agile<IMFMediaType>,
    last_duration: i64,
}

impl Clip {
    pub fn write(&self, path: &Path) -> Result<Written> {
        write_mp4(path, &self.stream.0, &self.frames, self.last_duration)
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
    /// Capture time of the first frame; timestamps in the stream count from it.
    origin: Option<i64>,
    stats: Arc<Stats>,
}

impl Feed {
    fn frame(&mut self, texture: &ID3D11Texture2D, time: i64) {
        let now = time - *self.origin.get_or_insert(time);
        let current = (now + EARLY).div_euclid(self.interval);
        if current < self.next {
            return;
        }
        if !self.encoder.wants_frame() {
            self.stats.skipped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Frames arrive on the display's refresh, a slot late as often as not. One that is a
        // single slot late still fills the slot that was waiting, so the rate holds; later
        // than that means the screen stood still, and the gap is real.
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
