//! Sound: what the PC plays and what the microphone hears, compressed and kept in replay
//! buffers beside the video.
//!
//! One thread does all of it. It reads both devices, lays each on a gapless timeline (see
//! `timeline`), and whenever both timelines have a block ready it writes the tracks: the mix
//! first, because most players only play a file's first track, then each source on its own
//! so a clip can be rebalanced later.
//!
//! A device that is missing, refused or unplugged never stops the recording. Its track
//! carries silence and the device is tried again every few seconds. A device chosen in the
//! settings that cannot be used gives way to Windows' default until it is back.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use replay_core::config::{self, PcAudio};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, DEVICE_STATE_ACTIVE,
    EDataFlow, IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole,
    eRender,
};
use windows::Win32::Media::MediaFoundation::{IMFMediaType, IMFSample};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::{HSTRING, Interface, PWSTR, Ref, Result, implement};

use crate::aac::{Aac, FRAME, FRAME_TIME};
use crate::buffer::{Frame, ReplayBuffer, Tap as FileTap};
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
    ///
    /// `game` is the process of the game being recorded, if there is one. When the settings
    /// ask for the game's sound alone, that process is all the PC track holds; with no
    /// game, or where Windows cannot single it out, the track holds everything instead.
    pub fn start(
        settings: &config::Audio,
        game: Option<u32>,
        origin: i64,
        window: i64,
    ) -> Result<Option<Self>> {
        let game = game.filter(|_| settings.pc == PcAudio::Game);
        // The playback device chosen is also where a game's sound is looked for when
        // Windows will not single the game out.
        let pc = || match game {
            Some(process) => {
                Source::new("game audio", Tap::Process(process), &settings.output_device)
            }
            None => Source::new("pc audio", Tap::Device(eRender), &settings.output_device),
        };
        let mic = || Source::new("microphone", Tap::Device(eCapture), &settings.input_device);
        let (summary, sources, plan) = match (settings.pc != PcAudio::Off, settings.mic) {
            (true, true) => (
                if game.is_some() {
                    "game audio and microphone, mixed and on their own tracks"
                } else {
                    "pc audio and microphone, mixed and on their own tracks"
                },
                vec![pc(), mic()],
                vec![
                    (Recipe::Mix, FULL_BITRATE),
                    (Recipe::Only(0), FULL_BITRATE),
                    (Recipe::Only(1), VOICE_BITRATE),
                ],
            ),
            (true, false) => (
                if game.is_some() {
                    "game audio"
                } else {
                    "pc audio"
                },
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
    /// Each track's stream type, in the order the tracks go in a file.
    pub fn streams(&self) -> Vec<Agile<IMFMediaType>> {
        self.0.iter().map(|track| track.stream.clone()).collect()
    }

    /// Has every track's frames go to a session's file too: the ones held now, then each
    /// as it is made. `tap` gives the tap for the track with this number, counted from 0.
    /// The file leaves out what is from before its picture starts.
    pub fn tap(&self, tap: impl Fn(usize) -> FileTap<Agile<IMFSample>>) {
        for (number, track) in self.0.iter().enumerate() {
            let mut tap = tap(number);
            // Under the one lock, so no frame is missed and none goes twice.
            let mut buffer = track.buffer.lock().unwrap();
            if buffer.snapshot().iter().all(&mut tap) {
                buffer.tap(tap);
            }
        }
    }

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

/// Where a source's sound comes from.
#[derive(Clone, Copy, PartialEq)]
enum Tap {
    /// A device of this kind: what a playback device plays, or what a microphone hears.
    /// Which one is the source's `chosen`.
    Device(EDataFlow),
    /// What this process and the processes it started play, and nothing else.
    Process(u32),
}

/// One device being recorded, or waiting to be.
struct Source {
    label: &'static str,
    from: Tap,
    /// The device the settings name, by Windows' id for it. Empty for Windows' default.
    chosen: String,
    timeline: Timeline,
    open: Option<Open>,
    /// When to next try the device, or check it is still the one to record.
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
    fn new(label: &'static str, from: Tap, chosen: &str) -> Self {
        Self {
            label,
            from,
            chosen: chosen.to_owned(),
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
            self.follow_device(devices);
        }
        if self.open.is_some()
            && let Err(e) = unsafe { self.read(origin) }
        {
            self.open = None;
            self.say(format!("lost, recording silence until it is back ({e})"));
        }
        self.timeline.tick(now);
    }

    /// Opens the device to record if none is open, and moves to another when that
    /// changes: the user switched Windows' default, say from speakers to a headset, or
    /// the device chosen in the settings was unplugged or plugged back in.
    fn follow_device(&mut self, devices: &IMMDeviceEnumerator) {
        let flow = match self.from {
            Tap::Device(flow) => flow,
            Tap::Process(process) => {
                if self.open.is_some() {
                    return;
                }
                match unsafe { open_process(process) } {
                    Ok(open) => {
                        self.open = Some(open);
                        self.timeline.resync();
                        self.say("the game's own sound, nothing else".to_owned());
                    }
                    Err(e) => {
                        // Better everything than nothing: the default device from here on.
                        self.say(format!(
                            "cannot single out the game, recording all pc audio ({e})"
                        ));
                        self.from = Tap::Device(eRender);
                        self.recheck = Instant::now();
                    }
                }
                return;
            }
        };
        let (id, device) = match unsafe { device_to_record(devices, flow, &self.chosen) } {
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
        let stand_in = !self.chosen.is_empty() && id != self.chosen;
        match unsafe { open(&device, flow, id) } {
            Ok(open) => {
                self.open = Some(open);
                self.timeline.resync();
                let name = unsafe { name(&device) };
                self.say(if stand_in {
                    format!("{name}, Windows' default, as the device chosen is not connected")
                } else {
                    name
                });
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
                // A stamp is trusted only if it says so and is on our clock: within a few
                // seconds of now. One game's sound alone comes stamped by a different part
                // of Windows, which is not taken on trust.
                let time = (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
                    .then_some(stamp as i64)
                    .filter(|stamp| (clock::now() - stamp).abs() < 5 * SECOND)
                    .map(|stamp| stamp - origin);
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

/// The device a source records, with Windows' id for it: the one chosen in the settings
/// while it can be used, and Windows' default of that kind when none is chosen or the one
/// chosen is unplugged, turned off or gone.
unsafe fn device_to_record(
    devices: &IMMDeviceEnumerator,
    flow: EDataFlow,
    chosen: &str,
) -> Result<(String, IMMDevice)> {
    unsafe {
        if !chosen.is_empty()
            && let Ok(device) = devices.GetDevice(&HSTRING::from(chosen))
            && device.GetState() == Ok(DEVICE_STATE_ACTIVE)
        {
            return Ok((chosen.to_owned(), device));
        }
        let device = devices.GetDefaultAudioEndpoint(flow, eConsole)?;
        Ok((take_string(device.GetId()?), device))
    }
}

/// Starts a stream from the device as 48 kHz 16-bit stereo, whatever the device itself runs
/// at: Windows converts. A playback device is recorded as a loopback of what it plays.
unsafe fn open(device: &IMMDevice, flow: EDataFlow, id: String) -> Result<Open> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = stream_format();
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

/// Starts a stream of what one process and the processes it started play, in the same
/// format as a device's. Windows does the singling out, in its own audio engine: the
/// process is named by id and never opened.
unsafe fn open_process(process: u32) -> Result<Open> {
    /// Told when Windows has the stream ready.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Ready(Mutex<Sender<()>>);
    impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
        fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
            let _ = self.0.lock().unwrap().send(());
            Ok(())
        }
    }
    /// The settings travel as a `PROPVARIANT` holding a block of bytes, laid out by hand
    /// because the binding's own type cannot be built around a block.
    #[repr(C)]
    struct Block {
        kind: u16,
        reserved: [u16; 3],
        bytes: u32,
        data: *const c_void,
    }
    const BLOCK: u16 = 65; // VT_BLOB

    unsafe {
        let wanted = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: process,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let block = Block {
            kind: BLOCK,
            reserved: [0; 3],
            bytes: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            data: (&raw const wanted).cast(),
        };
        let (ready, readied) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Ready(Mutex::new(ready)).into();
        let asked = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&raw const block).cast()),
            &handler,
        )?;
        if readied.recv_timeout(Duration::from_secs(3)).is_err() {
            return Err(windows::core::Error::new(
                E_FAIL,
                "Windows did not answer in time",
            ));
        }
        let mut outcome = windows::core::HRESULT(0);
        let mut made = None;
        asked.GetActivateResult(&mut outcome, &mut made)?;
        outcome.ok()?;
        let client: IAudioClient = made
            .ok_or_else(|| windows::core::Error::new(E_FAIL, "Windows gave no stream"))?
            .cast()?;
        let format = stream_format();
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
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
            id: format!("process {process}"),
        })
    }
}

/// 48 kHz 16-bit stereo, which every stream here is asked for.
fn stream_format() -> WAVEFORMATEX {
    let block = (CHANNELS * size_of::<i16>()) as u16;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * u32::from(block),
        nBlockAlign: block,
        wBitsPerSample: 16,
        cbSize: 0,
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
