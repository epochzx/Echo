//! Sound: what the PC plays and what the microphone hears, compressed and kept in replay
//! buffers beside the video.
//!
//! One thread does all of it. It reads both devices, lays each on a gapless timeline (see
//! `timeline`), and whenever both timelines have a block ready it writes the tracks: the mix
//! first, because most players only play a file's first track, then each source on its own
//! so a clip can be rebalanced later.
//!
//! A device that is missing, refused or unplugged never stops the recording. Its track
//! carries silence and the device is tried again every few seconds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use replay_core::config;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, EDataFlow, IAudioCaptureClient, IAudioClient,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture,
    eConsole, eRender,
};
use windows::Win32::Media::MediaFoundation::{IMFMediaType, IMFSample};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{PWSTR, Result};

use crate::aac::{Aac, FRAME, FRAME_TIME};
use crate::buffer::{Frame, ReplayBuffer};
use crate::clock::{self, SECOND};
use crate::com::{Agile, enter_apartment};
use crate::timeline::{CHANNELS, JUMP, LAG, RATE, Timeline, frame_at, mix};

/// Bits a second for a track with game sound in it: the encoder's highest setting.
const FULL_BITRATE: u32 = 192_000;
/// Bits a second for the microphone alone. Speech needs far less.
const VOICE_BITRATE: u32 = 96_000;

/// How often the devices are read. They hold half a second, so this has room to be late.
const POLL: Duration = Duration::from_millis(20);
/// How much sound a device holds for us between reads, in 100 ns units.
const DEVICE_BUFFER: i64 = SECOND / 2;
/// How often a missing device is tried again, and a working one checked against the default.
const RECHECK: Duration = Duration::from_secs(2);
/// The sound buffers reach this much further back than the video's, which starts on a
/// keyframe up to a keyframe interval before the clip length.
const SLACK: i64 = 3 * SECOND;

pub struct Audio {
    tracks: Arc<Tracks>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    summary: &'static str,
}

/// The sound replay buffers, one per track, in the order the tracks go in a file.
pub struct Tracks(Vec<Track>);

struct Track {
    stream: Agile<IMFMediaType>,
    buffer: Mutex<ReplayBuffer<Agile<IMFSample>>>,
}

/// One track's share of a clip.
pub struct TrackClip {
    pub stream: Agile<IMFMediaType>,
    pub frames: Vec<Frame<Agile<IMFSample>>>,
}

impl Audio {
    /// Starts recording sound on the clock that began at `origin`, keeping enough for a clip
    /// `window` long. `None` when the settings turn every source off.
    pub fn start(settings: &config::Audio, origin: i64, window: i64) -> Result<Option<Self>> {
        let pc = || Source::new("pc audio", eRender);
        let mic = || Source::new("microphone", eCapture);
        let (summary, sources, plan) = match (settings.pc, settings.mic) {
            (true, true) => (
                "pc audio and microphone, mixed and on their own tracks",
                vec![pc(), mic()],
                vec![
                    (Recipe::Mix, FULL_BITRATE),
                    (Recipe::Only(0), FULL_BITRATE),
                    (Recipe::Only(1), VOICE_BITRATE),
                ],
            ),
            (true, false) => (
                "pc audio",
                vec![pc()],
                vec![(Recipe::Only(0), FULL_BITRATE)],
            ),
            (false, true) => (
                "microphone",
                vec![mic()],
                vec![(Recipe::Only(0), VOICE_BITRATE)],
            ),
            (false, false) => return Ok(None),
        };

        let mut tracks = Vec::new();
        let mut outputs = Vec::new();
        for (recipe, bitrate) in plan {
            let encoder = Aac::new(bitrate)?;
            tracks.push(Track {
                stream: Agile(encoder.stream()?),
                buffer: Mutex::new(ReplayBuffer::new(window + SLACK)),
            });
            outputs.push(Output { recipe, encoder });
        }

        let tracks = Arc::new(Tracks(tracks));
        let stop = Arc::new(AtomicBool::new(false));
        let engine = Agile(Engine {
            origin,
            blocks: vec![[0; FRAME * CHANNELS]; sources.len()],
            sources,
            outputs,
            position: 0,
            mic_gain: settings.mic_volume as f32 / 100.0,
            tracks: Arc::clone(&tracks),
            failures: 0,
        });
        let stopping = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                // Take `engine` whole, so the closure owns the `Agile` and not its fields.
                let mut engine = engine;
                engine.0.run(&stopping);
            })
            .expect("spawning a thread");

        Ok(Some(Self {
            tracks,
            stop,
            thread: Some(thread),
            summary,
        }))
    }

    pub fn describe(&self) -> &'static str {
        self.summary
    }

    pub fn tracks(&self) -> Arc<Tracks> {
        Arc::clone(&self.tracks)
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Tracks {
    /// Each track's frames from `start` up to `end`. Sound reaches its buffer a moment after
    /// the picture it belongs to, so this waits up to `patience` for the buffers to get there.
    pub fn between(&self, start: i64, end: i64, patience: Duration) -> Vec<TrackClip> {
        let deadline = Instant::now() + patience;
        while self.reach() < end && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.0
            .iter()
            .map(|track| TrackClip {
                stream: track.stream.clone(),
                frames: track
                    .buffer
                    .lock()
                    .unwrap()
                    .snapshot()
                    .into_iter()
                    .filter(|frame| frame.time >= start && frame.time < end)
                    .collect(),
            })
            .collect()
    }

    /// The time the buffers are filled up to. The last track is written last.
    fn reach(&self) -> i64 {
        self.0
            .last()
            .and_then(|track| track.buffer.lock().unwrap().newest())
            .map_or(i64::MIN, |time| time + FRAME_TIME)
    }
}

enum Recipe {
    /// Every source together, the microphone at its level.
    Mix,
    /// The source at this index alone.
    Only(usize),
}

struct Output {
    recipe: Recipe,
    encoder: Aac,
}

struct Engine {
    origin: i64,
    /// Two with both on: the PC, then the microphone.
    sources: Vec<Source>,
    /// One block per source, taken from its timeline for the tracks to be made from.
    blocks: Vec<[i16; FRAME * CHANNELS]>,
    outputs: Vec<Output>,
    /// The sample frame, counted from `origin`, that the next block starts at. Every
    /// source's timeline has been taken up to here.
    position: i64,
    mic_gain: f32,
    tracks: Arc<Tracks>,
    failures: u64,
}

impl Engine {
    fn run(&mut self, stop: &AtomicBool) {
        enter_apartment();
        let devices: Result<IMMDeviceEnumerator> =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
        let devices = match devices {
            Ok(devices) => devices,
            Err(e) => {
                eprintln!("audio: no access to sound devices, clips will be silent: {e}");
                return;
            }
        };
        while !stop.load(Ordering::Acquire) {
            std::thread::sleep(POLL);
            self.step(&devices);
        }
    }

    fn step(&mut self, devices: &IMMDeviceEnumerator) {
        let now = frame_at(clock::now() - self.origin);
        if now - self.position > JUMP {
            // The clock leapt: the PC slept, or this thread was held up for seconds. Sound
            // for the missing stretch would be an age of silence, so skip over it.
            self.position = now - LAG;
            for source in &mut self.sources {
                source.timeline.restart(self.position);
            }
        }
        for source in &mut self.sources {
            source.poll(devices, self.origin, now);
        }
        while self
            .sources
            .iter()
            .all(|source| source.timeline.available() >= FRAME)
        {
            for (source, block) in self.sources.iter_mut().zip(&mut self.blocks) {
                source.timeline.pop(block);
            }
            self.write_tracks();
            self.position += FRAME as i64;
        }
    }

    fn write_tracks(&mut self) {
        let mut mixed = [0; FRAME * CHANNELS];
        for (output, track) in self.outputs.iter_mut().zip(&self.tracks.0) {
            let pcm = match output.recipe {
                Recipe::Mix => {
                    mix(&self.blocks[0], &self.blocks[1], self.mic_gain, &mut mixed);
                    &mixed
                }
                Recipe::Only(source) => &self.blocks[source],
            };
            let encoded = output.encoder.encode(pcm, self.position, |frame, time| {
                // Every frame of sound can start a clip, so each counts as a keyframe.
                track.buffer.lock().unwrap().push(time, true, Agile(frame));
            });
            if let Err(e) = encoded {
                self.failures += 1;
                if self.failures.is_power_of_two() {
                    eprintln!("audio: frame {} failed: {e}", self.failures);
                }
            }
        }
    }
}

/// One device being recorded, or waiting to be.
struct Source {
    label: &'static str,
    flow: EDataFlow,
    timeline: Timeline,
    open: Option<Open>,
    /// When to next try the device, or check it is still the default.
    recheck: Instant,
    /// The last thing said about this source, so it is said once.
    said: String,
    silence: Vec<i16>,
}

struct Open {
    capture: IAudioCaptureClient,
    /// Kept because dropping it stops the stream.
    _client: IAudioClient,
    id: String,
}

impl Source {
    fn new(label: &'static str, flow: EDataFlow) -> Self {
        Self {
            label,
            flow,
            timeline: Timeline::new(),
            open: None,
            recheck: Instant::now(),
            said: String::new(),
            silence: Vec::new(),
        }
    }

    /// Reads whatever the device has, and keeps the timeline moving when it has nothing.
    fn poll(&mut self, devices: &IMMDeviceEnumerator, origin: i64, now: i64) {
        if Instant::now() >= self.recheck {
            self.recheck = Instant::now() + RECHECK;
            self.follow_default(devices);
        }
        if self.open.is_some()
            && let Err(e) = unsafe { self.read(origin) }
        {
            self.open = None;
            self.say(format!("lost, recording silence until it is back ({e})"));
        }
        self.timeline.tick(now);
    }

    /// Opens the default device if none is open, and moves to a new default if the user
    /// switched, say from speakers to a headset.
    fn follow_default(&mut self, devices: &IMMDeviceEnumerator) {
        let found = unsafe {
            devices
                .GetDefaultAudioEndpoint(self.flow, eConsole)
                .and_then(|device| Ok((take_string(device.GetId()?), device)))
        };
        let (id, device) = match found {
            Ok(found) => found,
            Err(e) => {
                self.open = None;
                self.say(format!("no device, recording silence ({e})"));
                return;
            }
        };
        if self.open.as_ref().is_some_and(|open| open.id == id) {
            return;
        }
        // Dropped first: the old stream is stopped before a new one starts.
        self.open = None;
        match unsafe { open(&device, self.flow, id) } {
            Ok(open) => {
                self.open = Some(open);
                self.timeline.resync();
                self.say(unsafe { name(&device) });
            }
            Err(e) => self.say(format!(
                "cannot record {}, recording silence ({e})",
                unsafe { name(&device) }
            )),
        }
    }

    unsafe fn read(&mut self, origin: i64) -> Result<()> {
        let Self {
            open: Some(open),
            timeline,
            silence,
            ..
        } = self
        else {
            return Ok(());
        };
        unsafe {
            while open.capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags, mut stamp) = (0, 0, 0);
                open.capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    None,
                    Some(&mut stamp),
                )?;
                let time = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
                    .then(|| stamp as i64 - origin);
                let samples = frames as usize * CHANNELS;
                if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    silence.resize(samples, 0);
                    timeline.push(time, silence);
                } else {
                    timeline.push(
                        time,
                        std::slice::from_raw_parts(data.cast::<i16>(), samples),
                    );
                }
                open.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }

    fn say(&mut self, text: String) {
        if self.said != text {
            println!("{}: {text}", self.label);
            self.said = text;
        }
    }
}

/// Starts a stream from the device as 48 kHz 16-bit stereo, whatever the device itself runs
/// at: Windows converts. A playback device is recorded as a loopback of what it plays.
unsafe fn open(device: &IMMDevice, flow: EDataFlow, id: String) -> Result<Open> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let block = (CHANNELS * size_of::<i16>()) as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if flow == eRender {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            DEVICE_BUFFER,
            0,
            &format,
            None,
        )?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok(Open {
            capture,
            _client: client,
            id,
        })
    }
}

/// The device's name as Windows' sound settings show it.
unsafe fn name(device: &IMMDevice) -> String {
    unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .map(|value| value.to_string())
            .unwrap_or_else(|_| "unnamed device".to_owned())
    }
}

/// Copies a string Windows allocated for us, and frees it.
unsafe fn take_string(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as _));
        copy
    }
}
