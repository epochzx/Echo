//! Sound: what the PC plays, what the microphone hears and, apart, what Discord plays,
//! compressed and kept in replay buffers beside the video.
//!
//! One thread does all of it. It reads every source, lays each on a gapless timeline (see
//! `timeline`), and whenever every timeline has a block ready it writes the tracks: one for
//! every way of hearing the sources together (`echo_core::tracks::layout`), all of them
//! mixed first because most players only play a file's first track, so the viewer can
//! mute any of them by playing another.
//!
//! Discord kept apart means the PC's sound is everything but Discord while Discord runs,
//! and Discord's own stream beside it; both change together when Discord starts, ends or
//! starts again.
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

use echo_core::config::{self, PcAudio};
use echo_core::tracks::{self, DISCORD, GAME, MIC};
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
    IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole, eRender,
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
/// Bits a second for a track of voices only: the microphone, Discord, or both. Speech
/// needs far less.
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
    summary: String,
}

/// The sound replay buffers, one per track, in the order the tracks go in a file.
pub struct Tracks(Vec<Track>);

struct Track {
    stream: Agile<IMFMediaType>,
    /// The sounds the track holds, as `echo_core::tracks` writes them.
    holds: u8,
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
    ///
    /// With Discord kept apart, it is left out of the PC's sound and has tracks of its own,
    /// silent while it is not running. Not with a playback device named in the settings:
    /// Windows' stream of everything but one program holds what every device plays.
    pub fn start(
        settings: &config::Audio,
        game: Option<u32>,
        origin: i64,
        window: i64,
    ) -> Result<Option<Self>> {
        let game = game.filter(|_| settings.pc == PcAudio::Game);
        let apart =
            settings.discord && settings.pc != PcAudio::Off && settings.output_device.is_empty();
        // What the PC's sound is when it is not the game's alone. The playback device
        // chosen is also where a game's sound is looked for when Windows will not single
        // the game out.
        let everything = if apart { Tap::Pc } else { Tap::Device(eRender) };
        let mut sources = Vec::new();
        let mut said = Vec::new();
        if settings.pc != PcAudio::Off {
            let (label, from) = match game {
                Some(process) => ("game audio", Tap::Process(process)),
                None => ("pc audio", everything),
            };
            let mut pc = Source::new(label, from, &settings.output_device, GAME);
            pc.instead = everything;
            sources.push(pc);
            said.push(label);
        }
        if settings.mic {
            sources.push(Source::new(
                "microphone",
                Tap::Device(eCapture),
                &settings.input_device,
                MIC,
            ));
            said.push("microphone");
        }
        if apart {
            sources.push(Source::new("discord", Tap::Discord, "", DISCORD));
            said.push("discord");
        }
        let sounds = sources.iter().fold(0, |all, source| all | source.sound);
        if sounds == 0 {
            return Ok(None);
        }
        let summary = match said.as_slice() {
            [one] => (*one).to_owned(),
            [first @ .., last] => {
                format!(
                    "{} and {last}, mixed and on their own tracks",
                    first.join(", ")
                )
            }
            [] => unreachable!("a sound is on"),
        };

        let mut tracks = Vec::new();
        let mut outputs = Vec::new();
        for holds in tracks::layout(sounds) {
            let bitrate = if holds & GAME != 0 {
                FULL_BITRATE
            } else {
                VOICE_BITRATE
            };
            let encoder = Aac::new(bitrate)?;
            tracks.push(Track {
                stream: Agile(encoder.stream()?),
                holds,
                buffer: Mutex::new(ReplayBuffer::new(window + SLACK)),
            });
            outputs.push(Output { holds, encoder });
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
            apart,
            discord: None,
            look_for_discord: Instant::now(),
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

    pub fn describe(&self) -> &str {
        &self.summary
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

    /// What each track holds, in the order the tracks go in a file: the sounds' bits as
    /// `echo_core::mp4::mark_sounds` writes them.
    pub fn held(&self) -> Vec<u8> {
        self.0.iter().map(|track| track.holds).collect()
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

struct Output {
    /// The sounds the track is made of: one alone as it is, or several mixed with the
    /// microphone at its level.
    holds: u8,
    encoder: Aac,
}

struct Engine {
    origin: i64,
    /// Those on, in this order: the PC, the microphone, Discord.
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
    /// Discord is kept apart, and looked for.
    apart: bool,
    /// Discord's first process, while it runs.
    discord: Option<u32>,
    /// When to next look for Discord.
    look_for_discord: Instant,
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
        if self.apart && Instant::now() >= self.look_for_discord {
            self.look_for_discord = Instant::now() + RECHECK;
            let discord = crate::foreground::discord();
            if discord != self.discord {
                self.discord = discord;
                // The PC's sound and Discord's change together, or Discord would be in
                // both for a moment, or in neither.
                for source in &mut self.sources {
                    source.recheck = Instant::now();
                }
            }
        }
        for source in &mut self.sources {
            source.poll(devices, self.origin, now, self.discord);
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
            let mut parts = Vec::with_capacity(self.sources.len());
            for (source, block) in self.sources.iter().zip(&self.blocks) {
                if output.holds & source.sound != 0 {
                    let level = if source.sound == MIC {
                        self.mic_gain
                    } else {
                        1.0
                    };
                    parts.push((&block[..], level));
                }
            }
            // A sound alone is as it is, the microphone at full level too.
            let pcm = if let [(alone, _)] = parts.as_slice() {
                *alone
            } else {
                mix(&parts, &mut mixed);
                &mixed[..]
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
    /// Everything the PC plays but Discord: the default playback device while Discord is
    /// not running, and Windows' stream of everything but Discord while it is.
    Pc,
    /// What Discord plays, and silence while it is not running.
    Discord,
}

/// One device being recorded, or waiting to be.
struct Source {
    label: &'static str,
    from: Tap,
    /// What a game's sound gives way to when Windows will not single the game out.
    instead: Tap,
    /// Which sound this is, as `echo_core::tracks` names them.
    sound: u8,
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
    fn new(label: &'static str, from: Tap, chosen: &str, sound: u8) -> Self {
        Self {
            label,
            from,
            instead: Tap::Device(eRender),
            sound,
            chosen: chosen.to_owned(),
            timeline: Timeline::new(),
            open: None,
            recheck: Instant::now(),
            said: String::new(),
            silence: Vec::new(),
        }
    }

    /// Reads whatever the device has, and keeps the timeline moving when it has nothing.
    /// `discord` is Discord's first process while it runs, when it is looked for.
    fn poll(&mut self, devices: &IMMDeviceEnumerator, origin: i64, now: i64, discord: Option<u32>) {
        if Instant::now() >= self.recheck {
            self.recheck = Instant::now() + RECHECK;
            self.follow_device(devices, discord);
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
    /// the device chosen in the settings was unplugged or plugged back in. A source of
    /// one program's sound, or of everything but Discord, moves when Discord starts, ends
    /// or starts again.
    fn follow_device(&mut self, devices: &IMMDeviceEnumerator, discord: Option<u32>) {
        let flow = match self.from {
            Tap::Device(flow) => flow,
            Tap::Process(process) => {
                if let Err(e) = self.follow_process(process, true, "the game's own sound") {
                    // Better everything than nothing: the PC's sound from here on.
                    self.say(format!(
                        "cannot single out the game, recording all pc audio ({e})"
                    ));
                    self.from = self.instead;
                    self.recheck = Instant::now();
                }
                return;
            }
            Tap::Pc => match discord {
                Some(discord) => {
                    match self.follow_process(discord, false, "everything but discord") {
                        Ok(()) => return,
                        // Discord twice in the mix is better than nothing at all.
                        Err(e) => self.say(format!(
                            "cannot leave discord out, recording all pc audio ({e})"
                        )),
                    }
                    eRender
                }
                None => eRender,
            },
            Tap::Discord => {
                match discord {
                    Some(discord) => {
                        if let Err(e) = self.follow_process(discord, true, "discord's own sound") {
                            self.say(format!(
                                "cannot single out discord, recording silence ({e})"
                            ));
                        }
                    }
                    None => {
                        self.open = None;
                        self.say("not running, recording silence".to_owned());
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

    /// Opens Windows' stream of what `process` and the processes it started play
    /// (`include`), or of everything but them, unless it is open already. Says `what` it
    /// records once it is.
    fn follow_process(&mut self, process: u32, include: bool, what: &str) -> Result<()> {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.id == process_stream(process, include))
        {
            return Ok(());
        }
        // The stream recorded until now is kept until the new one is open, so one that
        // will not open leaves no gap.
        let open = unsafe { open_process(process, include) }?;
        self.open = Some(open);
        self.timeline.resync();
        self.say(what.to_owned());
        Ok(())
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
                let time = placed(flags, stamp, origin);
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

/// Where on the clock that began at `origin` a packet starts, by the stamp Windows gave it.
/// A stamp is trusted only if it says so and is on our clock: within a few seconds of now.
/// One program's sound alone comes stamped by a different part of Windows, which is not
/// taken on trust.
fn placed(flags: u32, stamp: u64, origin: i64) -> Option<i64> {
    (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
        .then_some(stamp as i64)
        .filter(|stamp| (clock::now() - stamp).abs() < 5 * SECOND)
        .map(|stamp| stamp - origin)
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
        start(client, flow == eRender, id)
    }
}

/// Starts the stream Windows has given, in the one format every stream here is asked for.
/// A `loopback` is of what is played, not of what a device hears.
unsafe fn start(client: IAudioClient, loopback: bool, id: String) -> Result<Open> {
    unsafe {
        let format = stream_format();
        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if loopback {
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

/// Starts a stream of what one process and the processes it started play (`include`), or
/// of what everything but them plays, in the same format as a device's. Windows does the
/// singling out, in its own audio engine: the process is named by id and never opened.
unsafe fn open_process(process: u32, include: bool) -> Result<Open> {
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
                    ProcessLoopbackMode: if include {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    },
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
        start(client, true, process_stream(process, include))
    }
}

/// What a stream of one program's sound, or of everything but it, is known by.
fn process_stream(process: u32, include: bool) -> String {
    if include {
        format!("process {process}")
    } else {
        format!("all but process {process}")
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

#[cfg(test)]
mod tests {
    use super::*;

    /// One stream read for a measurement: laid on a timeline as the recorder lays it, with
    /// what Windows said of each packet's time beside it.
    struct Measured {
        name: String,
        open: Open,
        timeline: Timeline,
        /// Per packet: its stamp less the clock when it was read, in 100 ns units, and
        /// whether the recorder believed the stamp.
        stamps: Vec<(i64, bool)>,
        /// The left channel with every packet put exactly where its stamp says.
        exact: Vec<f32>,
        /// Where the last packet ended by its stamp, and how many began more than 1 ms
        /// away from there.
        ended: Option<i64>,
        jumps: usize,
    }

    impl Measured {
        fn read(&mut self, origin: i64, now: i64) {
            unsafe {
                while self.open.capture.GetNextPacketSize().unwrap() > 0 {
                    let mut data = std::ptr::null_mut();
                    let (mut frames, mut flags, mut stamp) = (0, 0, 0);
                    self.open
                        .capture
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut stamp))
                        .unwrap();
                    let time = placed(flags, stamp, origin);
                    self.stamps
                        .push((stamp as i64 - clock::now(), time.is_some()));
                    let samples = frames as usize * CHANNELS;
                    let silent = data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                    let packet = if silent {
                        vec![0; samples]
                    } else {
                        std::slice::from_raw_parts(data.cast::<i16>(), samples).to_vec()
                    };
                    if let Some(time) = time {
                        let start = frame_at(time);
                        if self
                            .ended
                            .is_some_and(|end| (start - end).abs() > RATE / 1000)
                        {
                            self.jumps += 1;
                        }
                        self.ended = Some(start + i64::from(frames));
                        if start >= 0 {
                            let start = start as usize;
                            let end = start + frames as usize;
                            if self.exact.len() < end {
                                self.exact.resize(end, 0.);
                            }
                            for (slot, sample) in self.exact[start..end]
                                .iter_mut()
                                .zip(packet.iter().step_by(CHANNELS))
                            {
                                *slot = f32::from(*sample) / 32768.;
                            }
                        }
                    }
                    self.timeline.push(time, &packet);
                    self.open.capture.ReleaseBuffer(frames).unwrap();
                }
            }
            self.timeline.tick(now);
        }

        /// The left channel of everything laid down, as numbers from -1 to 1.
        fn left(&mut self) -> Vec<f32> {
            let mut all = vec![0; self.timeline.available() * CHANNELS];
            self.timeline.pop(&mut all);
            all.iter()
                .step_by(CHANNELS)
                .map(|&sample| f32::from(sample) / 32768.)
                .collect()
        }
    }

    /// How far `late` lags `early`, in sample frames, within `reach` either way, and how
    /// alike the two are there (1 is the same sound).
    fn lag(early: &[f32], late: &[f32], reach: usize) -> (i64, f32) {
        // Without its average, so a steady offset in near silence does not look alike.
        let centred = |part: &[f32]| {
            let mean = part.iter().sum::<f32>() / part.len().max(1) as f32;
            part.iter().map(|x| x - mean).collect::<Vec<f32>>()
        };
        let (early, late) = (&centred(early)[..], &centred(late)[..]);
        let span = early.len().min(late.len()) - 2 * reach;
        let a = &early[reach..reach + span];
        let a_energy = a.iter().map(|x| f64::from(x * x)).sum::<f64>();
        // Kept up as the window slides, rather than summed again at every shift.
        let mut b_energy = late[..span].iter().map(|x| f64::from(x * x)).sum::<f64>();
        let mut best = (0, f32::MIN);
        for shift in 0..=2 * reach {
            if shift > 0 {
                b_energy +=
                    f64::from(late[shift + span - 1].powi(2)) - f64::from(late[shift - 1].powi(2));
            }
            let b = &late[shift..shift + span];
            let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let alike = (f64::from(dot) / (a_energy * b_energy).sqrt().max(1e-12)) as f32;
            if alike > best.1 {
                best = (shift as i64 - reach as i64, alike);
            }
        }
        best
    }

    /// Ms in 100 ns units, for printing.
    fn ms(time: i64) -> f64 {
        time as f64 / 10_000.
    }

    /// The program other than this one that Windows' volume mixer shows loudest on
    /// `speakers` this moment, by process id. Asked of the mixer: the program is never
    /// opened.
    unsafe fn playing(speakers: &IMMDevice) -> Option<u32> {
        use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
        use windows::Win32::Media::Audio::{IAudioSessionControl2, IAudioSessionManager2};
        unsafe {
            let sessions = speakers
                .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
                .ok()?
                .GetSessionEnumerator()
                .ok()?;
            (0..sessions.GetCount().ok()?)
                .filter_map(|n| {
                    let session = sessions.GetSession(n).ok()?;
                    let process = session
                        .cast::<IAudioSessionControl2>()
                        .ok()?
                        .GetProcessId()
                        .ok()?;
                    let peak = session
                        .cast::<IAudioMeterInformation>()
                        .ok()?
                        .GetPeakValue()
                        .ok()?;
                    println!("mixer: process {process} at {peak:.4}");
                    (process != 0 && process != std::process::id()).then_some((process, peak))
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(process, _)| process)
        }
    }

    fn measured(name: String, open: Open) -> Measured {
        Measured {
            name,
            open,
            timeline: Timeline::new(),
            stamps: Vec::new(),
            exact: Vec::new(),
            ended: None,
            jumps: 0,
        }
    }

    /// Below this level (about -54 dB) a stream is too quiet for its lag to mean anything.
    const QUIET: f32 = 0.002;

    #[test]
    #[ignore = "records what the PC plays, three ways at once, for 8 s, keeps none of it, and \
                says nothing unless something is playing; ECHO_TEST_PROCESS names the program \
                singled out, or the first one playing is"]
    fn one_programs_sound_lands_where_the_devices_does() {
        enter_apartment();
        let origin = clock::now();
        let mut streams = unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let speakers = devices.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
            let mut streams = vec![
                measured(
                    "device loopback".into(),
                    open(&speakers, eRender, String::new()).unwrap(),
                ),
                measured(
                    "all but this test".into(),
                    open_process(std::process::id(), false).unwrap(),
                ),
            ];
            let chosen = std::env::var("ECHO_TEST_PROCESS")
                .ok()
                .and_then(|process| process.parse().ok())
                .or_else(|| playing(&speakers));
            match chosen {
                Some(process) => streams.push(measured(
                    format!("process {process} alone"),
                    open_process(process, true).unwrap(),
                )),
                None => println!("no program is playing, so none is singled out"),
            }
            streams
        };
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            std::thread::sleep(POLL);
            let now = frame_at(clock::now() - origin);
            for stream in &mut streams {
                stream.read(origin, now);
            }
        }

        let mut lefts = Vec::new();
        for stream in &mut streams {
            let mut ahead: Vec<i64> = stream.stamps.iter().map(|(ahead, _)| *ahead).collect();
            ahead.sort_unstable();
            let left = stream.left();
            let loud = (left.iter().map(|x| x * x).sum::<f32>() / left.len().max(1) as f32).sqrt();
            println!(
                "{}: {} packets, {} stamps believed, stamp less read time {:.1} / {:.1} / \
                 {:.1} ms (least, middle, most), level {loud:.6}",
                stream.name,
                stream.stamps.len(),
                stream
                    .stamps
                    .iter()
                    .filter(|(_, believed)| *believed)
                    .count(),
                ahead.first().copied().map_or(f64::NAN, ms),
                ahead.get(ahead.len() / 2).copied().map_or(f64::NAN, ms),
                ahead.last().copied().map_or(f64::NAN, ms),
            );
            println!(
                "  {} packets began more than 1 ms from where the last ended",
                stream.jumps
            );
            lefts.push(left);
        }
        let level = |part: &[f32]| {
            (part.iter().map(|x| x * x).sum::<f32>() / part.len().max(1) as f32).sqrt()
        };
        let ms_of = |frames: i64| frames as f64 * 1000. / RATE as f64;
        let compare = |name: &str, device: &[f32], other: &[f32]| {
            // The middle 4 s: the first packets are placed before the timelines settle.
            let middle = |left: &[f32]| left[2 * RATE as usize..6 * RATE as usize].to_vec();
            if level(&middle(device)) < QUIET || level(&middle(other)) < QUIET {
                println!("{name}: too quiet to say");
                return;
            }
            let (frames, alike) = lag(&middle(device), &middle(other), RATE as usize / 5);
            // The same in half seconds, for whether the lag holds still.
            let half = RATE as usize / 2;
            let windows: Vec<String> = (2..12)
                .map(|n| {
                    let part = |left: &[f32]| left[n * half..(n + 1) * half + half / 2].to_vec();
                    let (a, b) = (part(device), part(other));
                    if level(&a) < QUIET || level(&b) < QUIET {
                        return "quiet".to_owned();
                    }
                    let (frames, alike) = lag(&a, &b, RATE as usize / 20);
                    format!("{:.1} ({alike:.2})", ms_of(frames))
                })
                .collect();
            println!(
                "{name} lags the device by {:.1} ms, alike {alike:.3}; by half seconds: {}",
                ms_of(frames),
                windows.join(", ")
            );
        };
        for stream in &mut streams {
            stream.exact.resize(8 * RATE as usize, 0.);
        }
        for (stream, left) in streams.iter().zip(&lefts).skip(1) {
            compare(&format!("{} on the timeline", stream.name), &lefts[0], left);
            compare(
                &format!("{} by stamp", stream.name),
                &streams[0].exact,
                &stream.exact,
            );
        }
    }
}
