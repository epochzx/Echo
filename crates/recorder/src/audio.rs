use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use echo_core::config::{self, PcAudio};
use echo_core::platform;
use echo_core::tracks::{self, DISCORD, GAME, MIC, PC};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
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
use windows::Win32::Media::MediaFoundation::IMFMediaType;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::core::{HSTRING, Interface, PWSTR, Ref, Result, implement};

use crate::aac::{Aac, FRAME, FRAME_TIME};
use crate::buffer::{Bytes, Frame, MEMORY, Tap as FileTap};
use crate::clock::{self, SECOND};
use crate::com::{Agile, enter_apartment};
use crate::foreground;
use crate::listen::Listening;
use crate::programs::Mixer;
use crate::spill::{Folder, Held, Spill};
use crate::timeline::{CHANNELS, JUMP, LAG, RATE, Timeline, frame_at, mix, time_of};

// bps for tracks containing game or pc audio
const FULL_BITRATE: u32 = 192_000;
// bps for voice-only tracks
const VOICE_BITRATE: u32 = 96_000;

// timeline assembly interval, device reads happen on dedicated thread
const POLL: Duration = Duration::from_millis(20);
// requested device buffer in 100 ns units, process loopback ignores and uses 30 ms
const DEVICE_BUFFER: i64 = SECOND / 2;
// device retry and default-switch poll interval
const RECHECK: Duration = Duration::from_secs(2);
// backoff after process loopback activation fails since retries block audio thread
const REFUSED: Duration = Duration::from_secs(10);
// extra audio history past video window to cover leading gop
const SLACK: i64 = 3 * SECOND;
const BLOCK: usize = FRAME * CHANNELS;
// preroll blocks fed before clip start so aac bit reservoir settles
const RUN_UP: usize = 4;
// sample frames of pre-start audio fed to new session recordings
const BACKLOG: i64 = 2 * RATE;
// blocks encoded per chunk (~10 s)
const STRETCH: usize = 469;

pub struct Audio {
    tracks: Arc<Tracks>,
    game_closed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    summary: String,
}

pub struct Tracks {
    tracks: Vec<Track>,
    // sound bitmask per source in block storage order
    sources: Vec<u8>,
    mic_gain: f32,
    kept: Mutex<Kept>,
    // spilled blocks older than ram history
    older: Option<Spill>,
    // total retained span in sample frames
    reach: i64,
    // ram block cap after disk spill failure
    alone: usize,
}

// spill folder and video ram window in 100 ns units
type Drive<'a> = (&'a Arc<Folder>, i64);

struct Track {
    stream: Agile<IMFMediaType>,
    // bitmask of sounds in track
    holds: u8,
    bitrate: u32,
}

struct Kept {
    history: History,
    // pending session taps picked up on next audio block
    wanted: Option<Vec<FileTap<Bytes>>>,
    // active session encoders, dropped when recording stops to free 8.5 mb each
    live: Option<Agile<Vec<Output>>>,
    failures: u64,
}

struct Output {
    encoder: Aac,
    tap: FileTap<Bytes>,
}

// ring buffer of uncompressed pcm blocks per source
struct History {
    most: usize,
    first: usize,
    // start sample frame from origin for each slot, oldest first
    positions: VecDeque<i64>,
    // per-source ring storage of most * block samples
    sound: Vec<Vec<i16>>,
}

impl History {
    fn new(sources: usize, most: usize) -> Self {
        Self {
            most,
            first: 0,
            positions: VecDeque::with_capacity(most),
            sound: vec![vec![0; most * BLOCK]; sources],
        }
    }

    fn push(&mut self, blocks: &[[i16; BLOCK]], position: i64) {
        if self.positions.len() == self.most {
            self.positions.pop_front();
            self.first = (self.first + 1) % self.most;
        }
        let at = (self.first + self.positions.len()) % self.most * BLOCK;
        for (sound, block) in self.sound.iter_mut().zip(blocks) {
            sound[at..at + BLOCK].copy_from_slice(block);
        }
        self.positions.push_back(position);
    }

    fn grow(&mut self, most: usize) {
        if most <= self.most {
            return;
        }
        let kept = self.positions.len();
        self.sound = (0..self.sound.len())
            .map(|source| {
                let mut sound = vec![0; most * BLOCK];
                for index in 0..kept {
                    let at = index * BLOCK;
                    sound[at..at + BLOCK].copy_from_slice(self.block(source, index));
                }
                sound
            })
            .collect();
        (self.first, self.most) = (0, most);
    }

    fn block(&self, source: usize, index: usize) -> &[i16] {
        let at = (self.first + index) % self.most * BLOCK;
        &self.sound[source][at..at + BLOCK]
    }

    // serializes block across all sources as little-endian i16
    fn bytes(&self, index: usize) -> Frame<Bytes> {
        let mut bytes = Vec::with_capacity(self.sound.len() * BLOCK * 2);
        for source in 0..self.sound.len() {
            for sample in self.block(source, index) {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        Frame {
            time: self.positions[index],
            keyframe: true,
            payload: bytes.into(),
        }
    }

    fn full(&self) -> bool {
        self.positions.len() == self.most
    }

    fn stretches(&self, blocks: std::ops::Range<usize>) -> Vec<Stretch> {
        (blocks.start..blocks.end)
            .step_by(STRETCH)
            .map(|first| {
                let part = first..(first + STRETCH).min(blocks.end);
                Stretch {
                    positions: part.clone().map(|index| self.positions[index]).collect(),
                    sound: (0..self.sound.len())
                        .map(|source| {
                            let mut sound = Vec::with_capacity(part.len() * BLOCK);
                            for index in part.clone() {
                                sound.extend_from_slice(self.block(source, index));
                            }
                            sound
                        })
                        .collect(),
                }
            })
            .collect()
    }
}

struct Stretch {
    positions: Vec<i64>,
    sound: Vec<Vec<i16>>,
}

impl Stretch {
    fn part(&self, blocks: std::ops::Range<usize>) -> Self {
        Self {
            positions: self.positions[blocks.clone()].to_vec(),
            sound: self
                .sound
                .iter()
                .map(|sound| sound[blocks.start * BLOCK..blocks.end * BLOCK].to_vec())
                .collect(),
        }
    }

    fn read(blocks: &[Frame<Held>], sources: usize) -> std::io::Result<Self> {
        let mut stretch = Self {
            positions: Vec::with_capacity(blocks.len()),
            sound: vec![Vec::with_capacity(blocks.len() * BLOCK); sources],
        };
        for block in blocks {
            let bytes = block.payload.bytes()?;
            if bytes.len() != sources * BLOCK * 2 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            for (source, sound) in stretch.sound.iter_mut().enumerate() {
                let of = &bytes[source * BLOCK * 2..(source + 1) * BLOCK * 2];
                sound.extend(
                    of.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|sample| i16::from_le_bytes(*sample)),
                );
            }
            stretch.positions.push(block.time);
        }
        Ok(stretch)
    }
}

pub struct TrackClip {
    pub stream: Agile<IMFMediaType>,
    pub frames: Vec<Frame<Bytes>>,
}

impl Audio {
    // returns none if all audio sources disabled
    pub fn start(
        settings: &config::Audio,
        game: Option<u32>,
        origin: i64,
        window: i64,
        drive: Option<Drive>,
    ) -> Result<Option<Self>> {
        let (sources, said, apart) =
            sources_for(settings, game, platform::supports_process_loopback());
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

        let tracks = Arc::new(Tracks::new(
            sources.iter().map(|source| source.sound).collect(),
            settings.mic_volume as f32 / 100.0,
            window + SLACK,
            drive,
        )?);
        let stop = Arc::new(AtomicBool::new(false));
        let game_closed = Arc::new(AtomicBool::new(false));
        let engine = Agile(Engine {
            origin,
            blocks: vec![[0; BLOCK]; sources.len()],
            sources,
            position: 0,
            tracks: Arc::clone(&tracks),
            game_closed: Arc::clone(&game_closed),
            apart,
            programs: Programs::default(),
            mixer: None,
            look_for_discord: Instant::now(),
        });
        let stopping = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                // move wrapper whole so closure captures send wrapper rather than fields
                let mut engine = engine;
                engine.0.run(&stopping);
            })
            .expect("spawning a thread");

        Ok(Some(Self {
            tracks,
            game_closed,
            stop,
            thread: Some(thread),
            summary,
        }))
    }

    pub fn game_closed(&self) {
        self.game_closed.store(true, Ordering::Release);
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
    fn new(sources: Vec<u8>, mic_gain: f32, window: i64, drive: Option<Drive>) -> Result<Self> {
        let sounds = sources.iter().fold(0, |all, sound| all | sound);
        let mut tracks = Vec::new();
        for holds in tracks::layout(sounds) {
            let bitrate = if holds & (PC | GAME) != 0 {
                FULL_BITRATE
            } else {
                VOICE_BITRATE
            };
            tracks.push(Track {
                // probe output media type once per bitrate so encoders stay closed while idle
                stream: Agile(Aac::new(bitrate)?.stream()?),
                holds,
                bitrate,
            });
        }
        let blocks = |time: i64| (time / FRAME_TIME) as usize + 1;
        let drive = drive
            .map(|(folder, memory)| (folder, memory + SLACK))
            .filter(|(_, memory)| window > *memory);
        let held = drive.map_or(window, |(_, memory)| memory);
        let older = drive.map(|(folder, _)| Spill::start(folder, "sound"));
        Ok(Self {
            tracks,
            kept: Mutex::new(Kept {
                history: History::new(sources.len(), blocks(held)),
                wanted: None,
                live: None,
                failures: 0,
            }),
            sources,
            mic_gain,
            older,
            reach: frame_at(window),
            alone: blocks(window.min(MEMORY + SLACK)),
        })
    }

    pub fn streams(&self) -> Vec<Agile<IMFMediaType>> {
        self.tracks
            .iter()
            .map(|track| track.stream.clone())
            .collect()
    }

    // track sound bitmasks in file order
    pub fn held(&self) -> Vec<u8> {
        self.tracks.iter().map(|track| track.holds).collect()
    }

    // attaches per-track session taps starting from backlog on next audio block
    pub fn tap(&self, tap: impl Fn(usize) -> FileTap<Bytes>) {
        let taps = (0..self.tracks.len()).map(tap).collect();
        self.kept.lock().unwrap().wanted = Some(taps);
    }

    fn keep(&self, blocks: &[[i16; BLOCK]], position: i64) {
        let mut kept = self.kept.lock().unwrap();
        let Kept {
            history,
            wanted,
            live,
            failures,
        } = &mut *kept;
        if let Some(older) = &self.older
            && history.full()
        {
            if older.gave_out() {
                history.grow(self.alone);
            } else {
                // spill oldest ram block before overwriting
                older.push(history.bytes(0), position - self.reach);
            }
        }
        history.push(blocks, position);
        let newest = history.positions.len() - 1;
        let mut from = newest;
        if let Some(taps) = wanted.take() {
            // drop previous session encoders before creating new ones
            *live = None;
            let outputs: Result<Vec<Output>> = self
                .tracks
                .iter()
                .zip(taps)
                .map(|(track, tap)| {
                    Ok(Output {
                        encoder: Aac::new(track.bitrate)?,
                        tap,
                    })
                })
                .collect();
            match outputs {
                Ok(outputs) => {
                    *live = Some(Agile(outputs));
                    // encode backlog under same lock for gapless handoff
                    from = history
                        .positions
                        .partition_point(|at| *at < position - BACKLOG);
                }
                Err(e) => eprintln!("audio: the recording gets no sound: {e}"),
            }
        }
        let Some(outputs) = live else {
            return;
        };
        let mut mixed = [0; BLOCK];
        let mut open = true;
        for index in from..=newest {
            let sources: Vec<&[i16]> = (0..self.sources.len())
                .map(|source| history.block(source, index))
                .collect();
            for (output, track) in outputs.0.iter_mut().zip(&self.tracks) {
                let Output { encoder, tap } = output;
                let pcm = self.mixed(track.holds, &sources, &mut mixed);
                let encoded = encoder.encode(pcm, history.positions[index], |payload, time| {
                    // every aac frame is independent
                    open &= tap(&Frame {
                        time,
                        keyframe: true,
                        payload,
                    });
                });
                if let Err(e) = encoded {
                    *failures += 1;
                    if failures.is_power_of_two() {
                        eprintln!("audio: frame {failures} failed: {e}");
                    }
                }
            }
        }
        if !open {
            // drop encoders immediately when session ends to free 8.5 mb each
            *live = None;
        }
    }

    fn mixed<'a>(
        &self,
        holds: u8,
        sources: &[&'a [i16]],
        mixed: &'a mut [i16; BLOCK],
    ) -> &'a [i16] {
        let mut parts = Vec::with_capacity(sources.len());
        for (sound, block) in self.sources.iter().zip(sources) {
            if holds & sound != 0 {
                let level = if *sound == MIC { self.mic_gain } else { 1.0 };
                parts.push((*block, level));
            }
        }
        match parts.as_slice() {
            [(alone, level)] if *level == 1.0 => alone,
            _ => {
                mix(&parts, mixed);
                &mixed[..]
            }
        }
    }

    #[cfg(test)]
    pub fn between(&self, start: i64, end: i64, patience: Duration) -> Vec<TrackClip> {
        self.between_pinned(&Pinned::default(), start, end, patience)
    }

    // snapshots spill refs and ram stretches so queued saves do not lose clip start
    pub fn pin(&self) -> Pinned {
        let kept = self.kept.lock().unwrap();
        let history = &kept.history;
        Pinned {
            held: self.older.as_ref().map_or_else(Vec::new, Spill::held),
            copied: history
                .stretches(0..history.positions.len())
                .into_iter()
                .map(Arc::new)
                .collect(),
        }
    }

    // waits up to patience for trailing audio then encodes tracks in parallel at low priority
    pub fn between_pinned(
        &self,
        pinned: &Pinned,
        start: i64,
        end: i64,
        patience: Duration,
    ) -> Vec<TrackClip> {
        let deadline = Instant::now() + patience;
        while self.reach() < end && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let sources = self.sources.len();
        let in_turn = self
            .blocks(pinned, start, end)
            .into_iter()
            .map(|piece| match piece {
                Piece::Held(blocks) => Stretch::read(&blocks, sources).map(Arc::new),
                Piece::Copied(stretch) => Ok(stretch),
            });
        std::thread::scope(|scope| {
            let (stretches, making): (Vec<_>, Vec<_>) = self
                .tracks
                .iter()
                .map(|track| {
                    let (send, stretches) = mpsc::sync_channel::<Arc<Stretch>>(1);
                    let making = scope.spawn(move || {
                        enter_apartment();
                        give_way();
                        self.track(track, &stretches, start..end)
                            .unwrap_or_else(|e| {
                                eprintln!("audio: a track of the clip is empty: {e}");
                                Vec::new()
                            })
                    });
                    (send, making)
                })
                .unzip();
            for stretch in in_turn {
                let stretch = match stretch {
                    Ok(stretch) => stretch,
                    Err(e) => {
                        eprintln!(
                            "audio: the clip's sound ends early, as it could not be read: {e}"
                        );
                        break;
                    }
                };
                // ignore send errors from failed track threads
                for send in &stretches {
                    let _ = send.send(Arc::clone(&stretch));
                }
            }
            drop(stretches);
            self.tracks
                .iter()
                .zip(making)
                .map(|(track, making)| TrackClip {
                    stream: track.stream.clone(),
                    frames: making.join().unwrap_or_default(),
                })
                .collect()
        })
    }

    // collects pinned then live blocks with preroll while holding lock briefly
    fn blocks(&self, pinned: &Pinned, start: i64, end: i64) -> Vec<Piece> {
        let kept = self.kept.lock().unwrap();
        let history = &kept.history;
        let after = pinned.last().unwrap_or(i64::MIN);
        let older: Vec<Frame<Held>> = self
            .older
            .as_ref()
            .map_or_else(Vec::new, Spill::held)
            .into_iter()
            .filter(|block| block.time > after)
            .collect();
        let newer = history.positions.partition_point(|at| *at <= after);
        // index across four contiguous runs: pinned disk, pinned ram, live disk, live ram
        let mut copied_starts = Vec::with_capacity(pinned.copied.len());
        let mut copied = 0;
        for stretch in &pinned.copied {
            copied_starts.push(copied);
            copied += stretch.positions.len();
        }
        let runs = [
            pinned.held.len(),
            copied,
            older.len(),
            history.positions.len() - newer,
        ];
        let mut bounds = [0; 5];
        for (run, length) in runs.iter().enumerate() {
            bounds[run + 1] = bounds[run] + length;
        }
        let at = |index: usize| {
            let run = bounds.partition_point(|bound| *bound <= index) - 1;
            let within = index - bounds[run];
            match run {
                0 => pinned.held[within].time,
                1 => {
                    let stretch = copied_starts.partition_point(|at| *at <= within) - 1;
                    pinned.copied[stretch].positions[within - copied_starts[stretch]]
                }
                2 => older[within].time,
                _ => history.positions[newer + within],
            }
        };
        let count = bounds[4];
        let first = |time: i64| {
            let (mut low, mut high) = (0, count);
            while low < high {
                let middle = usize::midpoint(low, high);
                if time_of(at(middle)) < time {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            low
        };
        let (wanted, until) = (first(start), first(end));
        let from = wanted.saturating_sub(RUN_UP);
        // clip range local to run
        let within = |start: usize, length: usize| {
            from.clamp(start, start + length) - start..until.clamp(start, start + length) - start
        };
        let mut pieces = Vec::new();
        let held = |pieces: &mut Vec<Piece>, blocks: &[Frame<Held>]| {
            pieces.extend(
                blocks
                    .chunks(STRETCH)
                    .map(|part| Piece::Held(part.to_vec())),
            );
        };
        held(&mut pieces, &pinned.held[within(bounds[0], runs[0])]);
        for (stretch, at) in pinned.copied.iter().zip(&copied_starts) {
            let length = stretch.positions.len();
            let part = within(bounds[1] + at, length);
            if part.len() == length {
                pieces.push(Piece::Copied(Arc::clone(stretch)));
            } else if !part.is_empty() {
                pieces.push(Piece::Copied(Arc::new(stretch.part(part))));
            }
        }
        held(&mut pieces, &older[within(bounds[2], runs[2])]);
        let memory = within(bounds[3], runs[3]);
        pieces.extend(
            history
                .stretches(newer + memory.start..newer + memory.end)
                .into_iter()
                .map(|stretch| Piece::Copied(Arc::new(stretch))),
        );
        pieces
    }

    fn track(
        &self,
        track: &Track,
        stretches: &Receiver<Arc<Stretch>>,
        wanted: std::ops::Range<i64>,
    ) -> Result<Vec<Frame<Bytes>>> {
        let mut encoder = Aac::new(track.bitrate)?;
        let mut frames = Vec::new();
        let mut keep = |payload, time| {
            if wanted.contains(&time) {
                frames.push(Frame {
                    time,
                    keyframe: true,
                    payload,
                });
            }
        };
        let mut mixed = [0; BLOCK];
        for stretch in stretches {
            for (index, position) in stretch.positions.iter().enumerate() {
                let sources: Vec<&[i16]> = stretch
                    .sound
                    .iter()
                    .map(|all| &all[index * BLOCK..(index + 1) * BLOCK])
                    .collect();
                let pcm = self.mixed(track.holds, &sources, &mut mixed);
                encoder.encode(pcm, *position, &mut keep)?;
            }
        }
        // drain buffered tail frames
        encoder.finish(&mut keep)?;
        Ok(frames)
    }

    fn reach(&self) -> i64 {
        let kept = self.kept.lock().unwrap();
        kept.history
            .positions
            .back()
            .map_or(i64::MIN, |at| time_of(at + FRAME as i64))
    }
}

#[derive(Default)]
pub struct Pinned {
    held: Vec<Frame<Held>>,
    copied: Vec<Arc<Stretch>>,
}

impl Pinned {
    fn last(&self) -> Option<i64> {
        self.copied
            .iter()
            .rev()
            .find_map(|stretch| stretch.positions.last().copied())
            .or_else(|| self.held.last().map(|block| block.time))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.held.len()
            + self
                .copied
                .iter()
                .map(|stretch| stretch.positions.len())
                .sum::<usize>()
    }
}

enum Piece {
    Held(Vec<Frame<Held>>),
    Copied(Arc<Stretch>),
}

fn give_way() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

struct Engine {
    origin: i64,
    sources: Vec<Source>,
    blocks: Vec<[i16; BLOCK]>,
    // next block start in sample frames from origin
    position: i64,
    tracks: Arc<Tracks>,
    game_closed: Arc<AtomicBool>,
    // separate discord into own track
    apart: bool,
    programs: Programs,
    // active only when multiple discord instances run alongside pc audio
    mixer: Option<Mixer>,
    look_for_discord: Instant,
}

#[derive(Default, PartialEq)]
struct Programs {
    discords: Vec<u32>,
    // non-discord audio pids when multiple discords run
    others: Option<Vec<u32>>,
}

#[derive(Clone, Copy)]
struct Moment {
    origin: i64,
    // current sample frame from origin
    now: i64,
    // last emitted sample frame from origin
    position: i64,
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
            // skip large clock jumps from sleep or stalls instead of filling silence
            self.position = now - LAG;
            for source in &mut self.sources {
                source.restart(self.position);
            }
        }
        // recheck immediately when mixer reports new audio session
        let readied = self.mixer.as_ref().is_some_and(Mixer::changed);
        if self.apart && (readied || Instant::now() >= self.look_for_discord) {
            self.look_for_discord = Instant::now() + RECHECK;
            let programs = self.look(devices);
            if programs != self.programs {
                self.programs = programs;
                // switch pc and discord streams together to avoid overlap or gap
                for source in &mut self.sources {
                    source.recheck = Instant::now();
                }
            }
        }
        if self.game_closed.swap(false, Ordering::AcqRel) {
            for source in &mut self.sources {
                source.game_closed();
            }
        }
        let at = Moment {
            origin: self.origin,
            now,
            position: self.position,
        };
        for source in &mut self.sources {
            source.poll(devices, at, &self.programs);
        }
        while self
            .sources
            .iter()
            .all(|source| source.available() >= FRAME)
        {
            for (source, block) in self.sources.iter_mut().zip(&mut self.blocks) {
                source.pop(block);
            }
            self.tracks.keep(&self.blocks, self.position);
            self.position += FRAME as i64;
        }
    }

    fn look(&mut self, devices: &IMMDeviceEnumerator) -> Programs {
        let listed = foreground::listed();
        let discords = foreground::discords(&listed);
        if discords.len() < 2 || !self.sources.iter().any(|source| source.from == Tap::Pc) {
            self.mixer = None;
            return Programs {
                discords,
                others: None,
            };
        }
        let others = self
            .mixer
            .get_or_insert_with(Mixer::new)
            .programs(devices, &listed, &discords);
        Programs { discords, others }
    }
}

// windows 10 lacks process loopback so falls back to device loopback + mic only
fn sources_for(
    settings: &config::Audio,
    game: Option<u32>,
    process_loopback: bool,
) -> (Vec<Source>, Vec<&'static str>, bool) {
    // exclude-process loopback captures all devices so skip discord split when output device is pinned
    let apart =
        process_loopback && settings.pc != PcAudio::Off && settings.output_device.is_empty();
    let everything = if apart { Tap::Pc } else { Tap::Device(eRender) };
    let mut sources = Vec::new();
    let mut said = Vec::new();
    match (settings.pc, game, process_loopback) {
        (PcAudio::All, Some(process), true) => {
            sources.push(Source::new(
                "pc audio",
                everything,
                &settings.output_device,
                PC,
            ));
            said.push("pc audio");
            sources.push(Source::new("game audio", Tap::Process(process), "", GAME));
            said.push("game audio");
        }
        (PcAudio::Game, Some(process), true) => {
            let mut only = Source::new(
                "game audio",
                Tap::Process(process),
                &settings.output_device,
                GAME,
            );
            only.instead = Some(everything);
            sources.push(only);
            said.push("game audio");
        }
        (PcAudio::All | PcAudio::Game, _, _) => {
            sources.push(Source::new(
                "pc audio",
                everything,
                &settings.output_device,
                PC,
            ));
            said.push("pc audio");
        }
        (PcAudio::Off, _, _) => {}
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
    (sources, said, apart)
}

#[derive(Clone, Copy, PartialEq)]
enum Tap {
    Device(EDataFlow),
    // process tree loopback
    Process(u32),
    // all pc audio excluding discord
    Pc,
    Discord,
    // game closed, emit silence
    Gone,
}

struct Source {
    label: &'static str,
    from: Tap,
    // fallback if process loopback fails, none when pc audio already recorded separately
    instead: Option<Tap>,
    sound: u8,
    // windows device id, empty means default
    chosen: String,
    timeline: Timeline,
    open: Option<Heard>,
    // per-process streams summed together instead of open
    parts: Vec<Part>,
    recheck: Instant,
    refused: Option<Refused>,
    // last logged status for deduplication
    said: String,
}

struct Refused {
    stream: String,
    why: windows::core::Error,
    until: Instant,
}

struct Part {
    process: u32,
    open: Option<Heard>,
    // none until handoff joins part into source
    timeline: Option<Timeline>,
    retry: Instant,
    // draining remaining samples before removal
    over: bool,
}

impl Part {
    fn new(process: u32) -> Self {
        Self {
            process,
            open: None,
            timeline: None,
            retry: Instant::now(),
            over: false,
        }
    }

    fn read(&mut self, origin: i64) -> Result<()> {
        match (&self.open, &mut self.timeline) {
            (Some(open), Some(timeline)) => open.read(timeline, origin),
            _ => Ok(()),
        }
    }

    fn finish(&mut self, origin: i64) -> Option<i64> {
        let _ = self.read(origin);
        self.open = None;
        self.over = true;
        self.timeline.as_ref().map(Timeline::end)
    }
}

struct Open {
    capture: IAudioCaptureClient,
    // kept alive so stream stays running
    _client: IAudioClient,
    id: String,
}

struct Heard {
    // drop order, stop reader thread before stopping stream
    packets: Listening,
    stream: Open,
}

impl Heard {
    fn new(stream: Open) -> Self {
        Self {
            packets: Listening::to(&stream.capture),
            stream,
        }
    }

    fn read(&self, timeline: &mut Timeline, origin: i64) -> Result<()> {
        while let Some(packet) = self.packets.next() {
            let packet = packet?;
            timeline.push(placed(packet.flags, packet.stamp, origin), &packet.samples);
        }
        Ok(())
    }
}

impl Source {
    fn new(label: &'static str, from: Tap, chosen: &str, sound: u8) -> Self {
        Self {
            label,
            from,
            instead: None,
            sound,
            chosen: chosen.to_owned(),
            timeline: Timeline::new(),
            open: None,
            parts: Vec::new(),
            recheck: Instant::now(),
            refused: None,
            said: String::new(),
        }
    }

    fn available(&self) -> usize {
        self.parts
            .iter()
            .filter(|part| !part.over)
            .filter_map(|part| part.timeline.as_ref())
            .map(Timeline::available)
            .fold(self.timeline.available(), usize::min)
    }

    fn pop(&mut self, block: &mut [i16; BLOCK]) {
        self.timeline.pop(block);
        if self.parts.iter().all(|part| part.timeline.is_none()) {
            return;
        }
        let mut sum = block.map(i32::from);
        let mut one = [0; BLOCK];
        for part in &mut self.parts {
            let Some(timeline) = &mut part.timeline else {
                continue;
            };
            if part.over {
                timeline.pop_rest(&mut one);
            } else {
                timeline.pop(&mut one);
            }
            for (sum, sample) in sum.iter_mut().zip(&one) {
                *sum += i32::from(*sample);
            }
        }
        *block = sum.map(|sum| sum.clamp(i16::MIN.into(), i16::MAX.into()) as i16);
        self.parts.retain(|part| {
            !part.over
                || part
                    .timeline
                    .as_ref()
                    .is_some_and(|held| held.available() > 0)
        });
    }

    fn restart(&mut self, position: i64) {
        self.timeline.restart(position);
        self.parts.retain(|part| !part.over);
        for timeline in self
            .parts
            .iter_mut()
            .filter_map(|part| part.timeline.as_mut())
        {
            timeline.restart(position);
        }
    }

    // stop polling exited game pid since windows stalls for seconds on dead process loopback
    fn game_closed(&mut self) {
        if matches!(self.from, Tap::Process(_)) && self.instead.is_none() {
            self.from = Tap::Gone;
            self.recheck = Instant::now();
        }
    }

    fn poll(&mut self, devices: &IMMDeviceEnumerator, at: Moment, programs: &Programs) {
        if Instant::now() >= self.recheck {
            let next = Instant::now() + RECHECK;
            self.recheck = next;
            self.follow_device(devices, at, programs);
            // schedule next recheck from completion unless follow_device requested immediate retry
            if self.recheck == next {
                self.recheck = Instant::now() + RECHECK;
            }
        }
        if let Err(e) = self.read(at.origin) {
            self.open = None;
            self.say(format!("lost, recording silence until it is back ({e})"));
        }
        self.timeline.tick(at.now);
        for part in self.parts.iter_mut().filter(|part| !part.over) {
            if let Err(e) = part.read(at.origin) {
                part.open = None;
                part.retry = Instant::now() + REFUSED;
                println!("{}: lost process {} ({e})", self.label, part.process);
            }
            if let Some(timeline) = &mut part.timeline {
                timeline.tick(at.now);
            }
        }
    }

    fn follow_device(&mut self, devices: &IMMDeviceEnumerator, at: Moment, programs: &Programs) {
        let flow = match self.from {
            Tap::Device(flow) => flow,
            Tap::Process(process) => {
                if let Err(e) = self.follow_process(process, true, "the game's own sound", at) {
                    if let Some(instead) = self.instead {
                        self.say(format!(
                            "cannot single out the game, recording all pc audio ({e})"
                        ));
                        self.from = instead;
                        self.recheck = Instant::now();
                    } else {
                        self.say(format!(
                            "cannot single out the game, recording silence ({e})"
                        ));
                    }
                }
                return;
            }
            Tap::Pc => match programs.discords.first() {
                Some(&discord) => {
                    if let Some(others) = &programs.others
                        && self.follow_each(others, "but the discords", at)
                    {
                        return;
                    }
                    // fallback excludes only first discord
                    match self.follow_process(discord, false, "everything but discord", at) {
                        Ok(()) => return,
                        Err(e) => self.say(format!(
                            "cannot leave discord out, recording all pc audio ({e})"
                        )),
                    }
                    eRender
                }
                None => eRender,
            },
            Tap::Discord => {
                match programs.discords.as_slice() {
                    [] => {
                        self.finish_parts(at.origin);
                        self.open = None;
                        self.say("not running, recording silence".to_owned());
                    }
                    [discord] => {
                        if let Err(e) =
                            self.follow_process(*discord, true, "discord's own sound", at)
                        {
                            self.say(format!(
                                "cannot single out discord, recording silence ({e})"
                            ));
                        }
                    }
                    discords => {
                        if !self.follow_each(discords, "that are discords", at) {
                            self.say("cannot single out any discord".to_owned());
                        }
                    }
                }
                return;
            }
            Tap::Gone => {
                self.open = None;
                self.say("the game closed, recording silence".to_owned());
                return;
            }
        };
        let (id, device) = match unsafe { device_to_record(devices, flow, &self.chosen) } {
            Ok(found) => found,
            Err(e) => {
                self.finish_parts(at.origin);
                self.open = None;
                self.say(format!("no device, recording silence ({e})"));
                return;
            }
        };
        if self.open.as_ref().is_some_and(|open| open.stream.id == id) {
            return;
        }
        // stop old stream before opening new one
        self.finish_parts(at.origin);
        self.open = None;
        let stand_in = !self.chosen.is_empty() && id != self.chosen;
        match unsafe { open(&device, flow, id) } {
            Ok(open) => {
                self.open = Some(Heard::new(open));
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

    fn follow_process(
        &mut self,
        process: u32,
        include: bool,
        what: &str,
        at: Moment,
    ) -> Result<()> {
        let stream = process_stream(process, include);
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.stream.id == stream)
        {
            return Ok(());
        }
        if let Some(refused) = &self.refused
            && refused.stream == stream
            && Instant::now() < refused.until
        {
            return Err(refused.why.clone());
        }
        // keep current stream open until replacement activates to avoid gap
        let open = match unsafe { open_process(process, include) } {
            Ok(open) => open,
            Err(why) => {
                self.refused = Some(Refused {
                    stream,
                    why: why.clone(),
                    until: Instant::now() + REFUSED,
                });
                return Err(why);
            }
        };
        self.refused = None;
        self.finish_parts(at.origin);
        self.open = Some(Heard::new(open));
        self.timeline.resync();
        self.say(what.to_owned());
        Ok(())
    }

    // opens one process stream per poll to avoid blocking, swaps in once all open
    fn follow_each(&mut self, wanted: &[u32], which: &str, at: Moment) -> bool {
        for &process in wanted {
            if !self
                .parts
                .iter()
                .any(|part| part.process == process && !part.over)
            {
                self.parts.push(Part::new(process));
            }
        }
        self.parts
            .retain(|part| part.timeline.is_some() || wanted.contains(&part.process));

        let to_open = |part: &Part| {
            part.open.is_none()
                && !part.over
                && wanted.contains(&part.process)
                && Instant::now() >= part.retry
        };
        if let Some(part) = self.parts.iter_mut().find(|part| to_open(part)) {
            match unsafe { open_process(part.process, true) } {
                Ok(open) => {
                    part.open = Some(Heard::new(open));
                    if let Some(timeline) = &mut part.timeline {
                        timeline.resync();
                    }
                }
                Err(e) => {
                    part.retry = Instant::now() + REFUSED;
                    println!(
                        "{}: cannot single out process {} ({e})",
                        self.label, part.process
                    );
                }
            }
        }
        let more = self.parts.iter().any(to_open);
        if more {
            self.recheck = Instant::now();
        }
        let leaves = |part: &Part| !part.over && !wanted.contains(&part.process);
        if more && (self.open.is_some() || self.parts.iter().any(leaves)) {
            return true;
        }
        let heard = self
            .parts
            .iter()
            .filter(|part| part.open.is_some() && wanted.contains(&part.process))
            .count();
        if heard == 0 && !wanted.is_empty() {
            return more;
        }

        let mut from = at.position;
        if self.open.is_some() {
            let _ = self.read(at.origin);
            self.open = None;
            from = from.max(self.timeline.end());
        }
        for part in self.parts.iter_mut().filter(|part| leaves(part)) {
            from = from.max(part.finish(at.origin).unwrap_or(from));
        }
        for part in &mut self.parts {
            if part.open.is_some() && part.timeline.is_none() {
                let mut timeline = Timeline::new();
                timeline.restart(at.position);
                timeline.silent_until(from);
                part.timeline = Some(timeline);
            }
        }
        self.say(format!("{heard} programs {which}, added together"));
        true
    }

    fn finish_parts(&mut self, origin: i64) {
        // keep refused entries so retry backoff persists
        self.parts
            .retain(|part| part.timeline.is_some() || part.open.is_none());
        for part in self
            .parts
            .iter_mut()
            .filter(|part| part.timeline.is_some() && !part.over)
        {
            if let Some(end) = part.finish(origin) {
                self.timeline.silent_until(end);
            }
        }
    }

    fn read(&mut self, origin: i64) -> Result<()> {
        match &self.open {
            Some(open) => open.read(&mut self.timeline, origin),
            None => Ok(()),
        }
    }

    fn say(&mut self, text: String) {
        if self.said != text {
            println!("{}: {text}", self.label);
            self.said = text;
        }
    }
}

// accepts qpc timestamp only if valid flag clear and within 5 s of now
fn placed(flags: u32, stamp: u64, origin: i64) -> Option<i64> {
    (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0)
        .then_some(stamp as i64)
        .filter(|stamp| (clock::now() - stamp).abs() < 5 * SECOND)
        .map(|stamp| stamp - origin)
}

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

unsafe fn open(device: &IMMDevice, flow: EDataFlow, id: String) -> Result<Open> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        start(client, flow == eRender, id)
    }
}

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

// activates windows process tree loopback by pid without opening process
unsafe fn open_process(process: u32, include: bool) -> Result<Open> {
    // owns activation params until async callback finishes even if caller times out
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Ready {
        tell: Mutex<Sender<()>>,
        _asked: Asked,
    }
    struct Asked {
        _wanted: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
        _block: Box<Block>,
    }
    // immutable after construction, block points to sibling wanted box
    unsafe impl Send for Asked {}
    unsafe impl Sync for Asked {}
    impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
        fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
            let _ = self.tell.lock().unwrap().send(());
            Ok(())
        }
    }
    // manual propvariant vt_blob layout since windows crate lacks blob constructor
    #[repr(C)]
    struct Block {
        kind: u16,
        reserved: [u16; 3],
        bytes: u32,
        data: *const c_void,
    }
    const BLOCK: u16 = 65; // vt_blob

    unsafe {
        let wanted = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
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
        });
        let block = Box::new(Block {
            kind: BLOCK,
            reserved: [0; 3],
            bytes: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            data: (&raw const *wanted).cast(),
        });
        let asked_with: *const Block = &raw const *block;
        let (ready, readied) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Ready {
            tell: Mutex::new(ready),
            _asked: Asked {
                _wanted: wanted,
                _block: block,
            },
        }
        .into();
        let asked = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(asked_with.cast()),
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

fn process_stream(process: u32, include: bool) -> String {
    if include {
        format!("process {process}")
    } else {
        format!("all but process {process}")
    }
}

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

unsafe fn name(device: &IMMDevice) -> String {
    unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .map(|value| value.to_string())
            .unwrap_or_else(|_| "unnamed device".to_owned())
    }
}

unsafe fn take_string(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as _));
        copy
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;

    use super::*;

    struct Measured {
        name: String,
        open: Open,
        timeline: Timeline,
        // (stamp - read_time in 100 ns, stamp trusted)
        stamps: Vec<(i64, bool)>,
        // left channel placed at raw stamp positions
        exact: Vec<f32>,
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

        fn left(&mut self) -> Vec<f32> {
            let mut all = vec![0; self.timeline.available() * CHANNELS];
            self.timeline.pop(&mut all);
            all.iter()
                .step_by(CHANNELS)
                .map(|&sample| f32::from(sample) / 32768.)
                .collect()
        }
    }

    // cross-correlation lag in sample frames and normalized similarity
    fn lag(early: &[f32], late: &[f32], reach: usize) -> (i64, f32) {
        // remove dc offset
        let centred = |part: &[f32]| {
            let mean = part.iter().sum::<f32>() / part.len().max(1) as f32;
            part.iter().map(|x| x - mean).collect::<Vec<f32>>()
        };
        let (early, late) = (&centred(early)[..], &centred(late)[..]);
        let span = early.len().min(late.len()) - 2 * reach;
        let a = &early[reach..reach + span];
        let a_energy = a.iter().map(|x| f64::from(x * x)).sum::<f64>();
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

    fn ms(time: i64) -> f64 {
        time as f64 / 10_000.
    }

    // loudest active non-self audio session pid matching predicate
    unsafe fn playing(speakers: &IMMDevice, wanted: impl Fn(u32) -> bool) -> Option<u32> {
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
                    (process != 0
                        && process != std::process::id()
                        && peak > QUIET
                        && wanted(process))
                    .then_some((process, peak))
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

    // deterministic xorshift64 noise
    struct Noise(u64);

    impl Noise {
        fn block(&mut self) -> [i16; BLOCK] {
            let mut block = [0; BLOCK];
            for sample in &mut block {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                *sample = (self.0 >> 48) as i16 / 4;
            }
            block
        }
    }

    fn feed(tracks: &Tracks, noise: &mut Noise, position: &mut i64, blocks: usize) {
        for _ in 0..blocks {
            let sound: Vec<[i16; BLOCK]> = tracks.sources.iter().map(|_| noise.block()).collect();
            tracks.keep(&sound, *position);
            *position += FRAME as i64;
        }
    }

    fn noting(
        seen: &Arc<Mutex<Vec<Vec<i64>>>>,
        open: &Arc<AtomicBool>,
    ) -> impl Fn(usize) -> FileTap<Bytes> {
        let (seen, open) = (Arc::clone(seen), Arc::clone(open));
        move |track| {
            let (seen, open) = (Arc::clone(&seen), Arc::clone(&open));
            Box::new(move |frame: &Frame<Bytes>| {
                let mut seen = seen.lock().unwrap();
                if seen.len() <= track {
                    seen.resize(track + 1, Vec::new());
                }
                seen[track].push(frame.time);
                open.load(Ordering::Acquire)
            })
        }
    }

    fn times(blocks: std::ops::Range<i64>) -> Vec<i64> {
        blocks.map(|block| time_of(block * FRAME as i64)).collect()
    }

    #[test]
    fn the_microphone_is_at_its_level_alone_as_in_a_mix() {
        crate::com::start_media_foundation();
        let tracks = Tracks::new(vec![PC, MIC], 0.5, 10 * SECOND, None).unwrap();
        let (pc, mic) = ([1000; BLOCK], [400; BLOCK]);
        let sources = [&pc[..], &mic[..]];
        let mut mixed = [0; BLOCK];
        assert_eq!(tracks.mixed(MIC, &sources, &mut mixed), [200; BLOCK]);
        assert_eq!(tracks.mixed(PC, &sources, &mut mixed), pc);
        assert_eq!(tracks.mixed(PC | MIC, &sources, &mut mixed), [1200; BLOCK]);
    }

    #[test]
    fn all_audio_and_game_only_stay_separate_in_their_tracks() {
        crate::com::start_media_foundation();
        let tracks = Tracks::new(vec![PC, GAME, MIC, DISCORD], 0.5, 10 * SECOND, None).unwrap();
        assert_eq!(tracks.held(), [PC | MIC | DISCORD, PC, GAME, MIC, DISCORD]);
        let (pc, game, mic, discord) = ([1000; BLOCK], [700; BLOCK], [400; BLOCK], [300; BLOCK]);
        let sources = [&pc[..], &game[..], &mic[..], &discord[..]];
        let mut mixed = [0; BLOCK];
        // default mix excludes game since pc already contains it
        assert_eq!(
            tracks.mixed(tracks.held()[0], &sources, &mut mixed),
            [1500; BLOCK]
        );
        assert_eq!(tracks.mixed(PC, &sources, &mut mixed), pc);
        assert_eq!(tracks.mixed(GAME, &sources, &mut mixed), game);
        assert_eq!(tracks.mixed(MIC, &sources, &mut mixed), [200; BLOCK]);
        assert_eq!(tracks.mixed(DISCORD, &sources, &mut mixed), discord);
    }

    #[test]
    fn a_clip_has_a_frame_of_every_track_for_every_block_in_its_span() {
        crate::com::start_media_foundation();
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND, None).unwrap();
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, 200);

        let span = |from: i64, until: i64| {
            tracks.between(
                time_of(from * FRAME as i64),
                time_of(until * FRAME as i64),
                Duration::ZERO,
            )
        };
        let clip = span(50, 150);
        assert_eq!(clip.len(), 3);
        for track in &clip {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(50..150));
            assert!(track.frames.iter().all(|frame| !frame.payload.is_empty()));
        }
        for track in span(0, 500) {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(0..200));
        }
        // 10 s is 469 blocks
        feed(&tracks, &mut noise, &mut position, 400);
        for track in span(0, 1000) {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(600 - 469..600));
        }
    }

    #[test]
    fn a_clip_written_late_from_memory_still_has_the_start_of_its_sound() {
        crate::com::start_media_foundation();
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND, None).unwrap();
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, 469);
        let pinned = tracks.pin();
        assert_eq!(pinned.len(), 469);
        let span = |from: i64, until: i64, pinned: &Pinned| {
            tracks.between_pinned(
                pinned,
                time_of(from * FRAME as i64),
                time_of(until * FRAME as i64),
                Duration::ZERO,
            )
        };
        let at_once = span(10, 469, &Pinned::default());

        feed(&tracks, &mut noise, &mut position, 300);
        assert!(
            kept(&tracks)[0] > 10 * FRAME as i64,
            "memory has let go of it"
        );
        for (late, early) in span(10, 469, &pinned).iter().zip(&at_once) {
            let payloads = |track: &TrackClip| -> Vec<Bytes> {
                track
                    .frames
                    .iter()
                    .map(|frame| frame.payload.clone())
                    .collect()
            };
            assert_eq!(payloads(late), payloads(early));
        }
        let clip = span(10, 600, &pinned);
        assert_eq!(clip.len(), 3);
        for track in &clip {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(10..600));
        }
    }

    #[test]
    fn a_long_clip_is_made_of_the_drive_and_memory_alike() {
        crate::com::start_media_foundation();
        let library = std::env::temp_dir().join(format!("echo-long-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&library);
        let folder = Folder::make(&library).unwrap();
        let drive = Some((&folder, MEMORY));
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 50 * SECOND, drive).unwrap();
        drop(folder);
        let said = |block: i64, source: usize| block as i16 + 5000 * source as i16;
        for block in 0..3000 {
            let sound: Vec<[i16; BLOCK]> =
                (0..2).map(|source| [said(block, source); BLOCK]).collect();
            tracks.keep(&sound, block * FRAME as i64);
        }
        std::thread::sleep(Duration::from_millis(500));

        let pieces = tracks.blocks(&Pinned::default(), i64::MIN, i64::MAX);
        // 50 s is 2343.75 blocks
        let first = 3000 - 2345;
        assert!(
            matches!(&pieces[0], Piece::Held(blocks) if matches!(blocks[0].payload, Held::Disk(_))),
            "the oldest is on the drive"
        );
        assert!(
            matches!(pieces.last(), Some(Piece::Copied(_))),
            "the newest are copied out of memory"
        );
        let stretches = read(pieces, 2);
        let positions: Vec<i64> = stretches
            .iter()
            .flat_map(|stretch| stretch.positions.iter().copied())
            .collect();
        assert_eq!(
            positions,
            (first..3000)
                .map(|block| block * FRAME as i64)
                .collect::<Vec<_>>()
        );
        let whole: Vec<Vec<i16>> = (0..2)
            .map(|source| {
                stretches
                    .iter()
                    .flat_map(|stretch| stretch.sound[source].iter().copied())
                    .collect()
            })
            .collect();
        for (index, block) in (first..3000).enumerate() {
            for (source, sound) in whole.iter().enumerate() {
                assert!(
                    sound[index * BLOCK..(index + 1) * BLOCK]
                        .iter()
                        .all(|sample| *sample == said(block, source)),
                    "block {block} of source {source}"
                );
            }
        }

        let clip = tracks.between(
            time_of(first * FRAME as i64),
            time_of(3000 * FRAME as i64),
            Duration::ZERO,
        );
        assert_eq!(clip.len(), 3);
        for track in &clip {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(first..3000));
        }

        let pinned = tracks.pin();
        let feed_on = |blocks: std::ops::Range<i64>| {
            for block in blocks {
                let sound: Vec<[i16; BLOCK]> = (0..2)
                    .map(|source| [said(block % 3000, source); BLOCK])
                    .collect();
                tracks.keep(&sound, block * FRAME as i64);
            }
        };
        feed_on(3000..3150);
        let tail = tracks.between_pinned(
            &pinned,
            time_of(2900 * FRAME as i64),
            time_of(3100 * FRAME as i64),
            Duration::ZERO,
        );
        assert_eq!(tail[0].frames.len(), 200);
        feed_on(3150..5500);
        assert!(kept(&tracks)[0] > 3000 * FRAME as i64);
        let late = tracks.between_pinned(
            &pinned,
            time_of(first * FRAME as i64),
            time_of(3000 * FRAME as i64),
            Duration::ZERO,
        );
        for track in &late {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(first..3000));
        }
        drop((clip, late, tail, pinned, tracks));
        assert!(
            !library.join(crate::spill::FOLDER).exists(),
            "nothing is left on the drive"
        );
        let _ = std::fs::remove_dir_all(&library);
    }

    fn kept(tracks: &Tracks) -> Vec<i64> {
        let pieces = tracks.blocks(&Pinned::default(), i64::MIN, i64::MAX);
        read(pieces, tracks.sources.len())
            .iter()
            .flat_map(|stretch| stretch.positions.iter().copied())
            .collect()
    }

    fn read(pieces: Vec<Piece>, sources: usize) -> Vec<Arc<Stretch>> {
        pieces
            .into_iter()
            .map(|piece| match piece {
                Piece::Held(blocks) => Arc::new(Stretch::read(&blocks, sources).unwrap()),
                Piece::Copied(stretch) => stretch,
            })
            .collect()
    }

    #[test]
    fn sound_kept_on_the_drive_is_whole_and_a_session_still_gets_its_last_moments() {
        crate::com::start_media_foundation();
        let library = std::env::temp_dir().join(format!("echo-disk-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&library);
        let folder = Folder::make(&library).unwrap();
        // 13 s total, 3 s slack in ram
        let drive = Some((&folder, 0));
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND + SLACK, drive).unwrap();
        drop(folder);
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, 1000);
        assert_eq!(tracks.kept.lock().unwrap().history.positions.len(), 141);
        // 13 s is 609.375 blocks
        let wanted: Vec<i64> = (1000 - 611..1000)
            .map(|block| block * FRAME as i64)
            .collect();
        assert_eq!(kept(&tracks), wanted);

        // 2 s backlog (93.75 blocks) minus 2 buffered encoder frames
        let seen = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(AtomicBool::new(true));
        tracks.tap(noting(&seen, &open));
        feed(&tracks, &mut noise, &mut position, 100);
        for track in seen.lock().unwrap().iter() {
            assert_eq!(*track, times(907..1098));
        }
        drop(tracks);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn memory_holds_the_sound_once_the_drive_has_given_out() {
        crate::com::start_media_foundation();
        let library = std::env::temp_dir().join(format!("echo-gone-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&library);
        let folder = Folder::make(&library).unwrap();
        // force disk write failure
        std::fs::remove_dir_all(library.join(crate::spill::FOLDER)).unwrap();
        let drive = Some((&folder, 0));
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND + SLACK, drive).unwrap();
        drop(folder);
        let feed_on = |blocks: std::ops::Range<i64>| {
            for block in blocks {
                tracks.keep(&[[block as i16; BLOCK]; 2], block * FRAME as i64);
            }
        };
        // 141 ram slots, 142nd triggers first spill write
        feed_on(0..142);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !tracks.older.as_ref().unwrap().gave_out() {
            assert!(Instant::now() < deadline, "the drive never gave out");
            std::thread::sleep(Duration::from_millis(5));
        }
        let positions =
            |blocks: std::ops::Range<i64>| blocks.map(|at| at * FRAME as i64).collect::<Vec<_>>();
        feed_on(142..400);
        assert_eq!(kept(&tracks), positions(1..400));
        {
            let kept = tracks.kept.lock().unwrap();
            for index in 0..399 {
                assert_eq!(kept.history.block(1, index)[0], 1 + index as i16);
            }
        }
        feed_on(400..2000);
        assert_eq!(kept(&tracks), positions(2000 - 610..2000));
        drop(tracks);
        let _ = std::fs::remove_dir_all(&library);
    }

    #[test]
    fn a_sessions_file_is_given_every_frame_once_from_the_last_moments_on() {
        crate::com::start_media_foundation();
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND, None).unwrap();
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, 300);
        assert!(tracks.kept.lock().unwrap().live.is_none());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(AtomicBool::new(true));
        tracks.tap(noting(&seen, &open));
        feed(&tracks, &mut noise, &mut position, 100);
        // 2 s backlog (93.75 blocks) minus 2 buffered encoder frames
        for track in seen.lock().unwrap().iter() {
            assert_eq!(*track, times(207..398));
        }
        assert_eq!(seen.lock().unwrap().len(), 3);

        let again = Arc::new(Mutex::new(Vec::new()));
        tracks.tap(noting(&again, &open));
        feed(&tracks, &mut noise, &mut position, 10);
        assert_eq!(seen.lock().unwrap()[0], times(207..398));
        assert_eq!(again.lock().unwrap()[0], times(307..408));

        open.store(false, Ordering::Release);
        feed(&tracks, &mut noise, &mut position, 1);
        assert!(tracks.kept.lock().unwrap().live.is_none());
        feed(&tracks, &mut noise, &mut position, 10);
        assert_eq!(again.lock().unwrap()[0], times(307..409));
    }

    #[test]
    #[ignore = "keeps a minute of noise and compresses it four times over; no device"]
    fn what_a_clips_sound_costs() {
        const MB: f64 = 1024.0 * 1024.0;
        crate::com::start_media_foundation();
        let (private, working_set) = (crate::memory::private, crate::memory::working_set);
        let window = 30 * SECOND + SLACK;
        let blocks = (window / FRAME_TIME) as usize + 1;

        let (start, start_set) = (private(), working_set());
        let tracks = Tracks::new(vec![PC, GAME, MIC, DISCORD], 0.5, window, None).unwrap();
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, 2 * blocks);
        let (kept, kept_set) = (private(), working_set());

        let end = time_of(position);
        let began = Instant::now();
        let pinned = tracks.pin();
        let pinning = began.elapsed();
        let pinned_mb = (private() - kept).max(0.0);
        let began = Instant::now();
        let clip = tracks.between_pinned(&pinned, end - 31 * SECOND, end, Duration::ZERO);
        let took = began.elapsed();
        drop(pinned);
        let frames: usize = clip.iter().map(|track| track.frames.len()).sum();
        let bytes: usize = clip
            .iter()
            .flat_map(|track| &track.frames)
            .map(|frame| frame.payload.len())
            .sum();
        drop(clip);
        let (saved, most) = (private(), crate::memory::peak());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(AtomicBool::new(true));
        tracks.tap(noting(&seen, &open));
        feed(&tracks, &mut noise, &mut position, 200);
        let recording = private();
        open.store(false, Ordering::Release);
        feed(&tracks, &mut noise, &mut position, 200);
        let ended = private();

        println!(
            "{} sources kept for {} s: {:.1} MB private, {:.1} MB of working set",
            tracks.sources.len(),
            window / SECOND,
            kept - start,
            kept_set - start_set
        );
        println!("pinning a clip's sound took {pinning:?} and {pinned_mb:.1} MB private");
        println!(
            "a clip's {} tracks took {took:?} to make: {frames} frames, {:.1} MB; {:.1} MB \
             private at the most while they were made, {:.1} MB once it was let go",
            tracks.tracks.len(),
            bytes as f64 / MB,
            most - start,
            saved - start
        );
        println!(
            "{:.1} MB private while a session's file is written, {:.1} MB once it has ended",
            recording - start,
            ended - start
        );
    }

    #[test]
    #[ignore = "keeps minutes of noise, on the drive past 33 s, and compresses it four times over"]
    fn what_a_long_clips_sound_costs() {
        crate::com::start_media_foundation();
        let minutes: i64 = std::env::var("ECHO_TEST_MINUTES")
            .ok()
            .and_then(|minutes| minutes.parse().ok())
            .unwrap_or(10);
        let library = std::env::var_os("ECHO_TEST_FOLDER")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join(format!("echo-long-sound-cost-{}", std::process::id()));
        let start = crate::memory::private();
        let folder = Folder::make(&library).unwrap();
        let window = minutes * 60 * SECOND + SLACK;
        let drive = Some((&folder, MEMORY));
        let tracks = Tracks::new(vec![PC, GAME, MIC, DISCORD], 0.5, window, drive).unwrap();
        drop(folder);
        let blocks = (window / FRAME_TIME) as usize + 1;
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, blocks + 100);
        std::thread::sleep(Duration::from_secs(2));
        let kept = crate::memory::private();

        let end = time_of(position);
        let began = Instant::now();
        let clip = tracks.between(end - minutes * 60 * SECOND, end, Duration::ZERO);
        let took = began.elapsed();
        let frames: usize = clip.iter().map(|track| track.frames.len()).sum();
        let bytes: usize = clip
            .iter()
            .flat_map(|track| &track.frames)
            .map(|frame| frame.payload.len())
            .sum();
        let (made, most) = (crate::memory::private(), crate::memory::peak());
        drop(clip);
        drop(tracks);
        let _ = std::fs::remove_dir_all(&library);
        println!(
            "{minutes} min of 3 sources kept: {:.1} MB private; a clip's 7 tracks of it took \
             {took:?}: {frames} frames, {:.1} MB, {:.1} MB private held with them, {:.1} MB at \
             the most",
            kept - start,
            bytes as f64 / (1024.0 * 1024.0),
            made - start,
            most - start
        );
    }

    #[test]
    #[ignore = "records what the PC and Discord play, not the microphone, for 4 s, and \
                keeps none of it"]
    fn the_pcs_sound_is_kept_and_made_into_tracks() {
        crate::com::start_media_foundation();
        let settings = config::Audio {
            pc: PcAudio::All,
            mic: false,
            ..config::Audio::default()
        };
        let origin = clock::now();
        let audio = Audio::start(&settings, None, origin, 5 * SECOND, None)
            .unwrap()
            .expect("the PC's sound is on");
        println!("recording {}", audio.describe());
        let tracks = audio.tracks();
        std::thread::sleep(Duration::from_secs(3));

        let seen = Arc::new(Mutex::new(Vec::new()));
        let open = Arc::new(AtomicBool::new(true));
        tracks.tap(noting(&seen, &open));
        let end = clock::now() - origin;
        let clip = tracks.between(end - SECOND, end, Duration::from_millis(600));
        std::thread::sleep(Duration::from_secs(1));
        open.store(false, Ordering::Release);
        audio.stop();

        assert_eq!(tracks.held(), [PC | DISCORD, PC, DISCORD]);
        let follow_on = |times: &[i64]| {
            times
                .windows(2)
                .all(|pair| frame_at(pair[1]) - frame_at(pair[0]) == FRAME as i64)
        };
        for track in &clip {
            let times: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            println!(
                "a clip's track: {} frames, {} bytes",
                times.len(),
                track
                    .frames
                    .iter()
                    .map(|frame| frame.payload.len())
                    .sum::<usize>()
            );
            // 1 s is 46.9 blocks
            assert!((46..=47).contains(&times.len()), "{} frames", times.len());
            assert!(follow_on(&times));
            assert!(times[0] >= end - SECOND && *times.last().unwrap() < end);
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        for times in seen.iter() {
            println!("a file's track: {} frames", times.len());
            // 2 s backlog plus 1 to 1.6 s capture minus 2 encoder frames
            assert!((135..=172).contains(&times.len()), "{} frames", times.len());
            assert!(follow_on(times));
        }
    }

    #[test]
    #[ignore = "writes a file for ffmpeg to measure where a clip's sound lands"]
    fn clicks_are_where_they_were_in_the_tracks_that_hold_them() {
        const START: i64 = 40 * FRAME as i64;
        const PC_CLICK: i64 = START + 1500;
        const MIC_CLICK: i64 = START + 100_000;
        // in final block, emitted only on encoder drain
        const DISCORD_CLICK: i64 = 190 * FRAME as i64 - 500;
        crate::com::start_media_foundation();
        let tracks = Tracks::new(vec![PC, MIC, DISCORD], 0.5, 10 * SECOND, None).unwrap();
        for block in 0..200 {
            let position = block * FRAME as i64;
            let mut sound = vec![[0i16; BLOCK]; 3];
            for (source, click) in [(0, PC_CLICK), (1, MIC_CLICK), (2, DISCORD_CLICK)] {
                if (position..position + FRAME as i64).contains(&click) {
                    let at = (click - position) as usize * CHANNELS;
                    sound[source][at..at + CHANNELS].fill(i16::MAX);
                }
            }
            tracks.keep(&sound, position);
        }
        let (start, end) = (time_of(START), time_of(190 * FRAME as i64));
        let clip = tracks.between(start, end, Duration::ZERO);
        let streams: Vec<_> = clip
            .iter()
            .map(|track| crate::clip::Stream {
                media: &track.stream.0,
                frames: crate::clip::Frames::Kept(&track.frames),
                last_duration: FRAME_TIME,
            })
            .collect();
        let path = std::env::temp_dir().join("echo-clip-clicks.mp4");
        // remove previous output to avoid auto-numbering
        let _ = std::fs::remove_file(&path);
        let path = crate::clip::write_mp4(&path, start, &streams, &tracks.held()).unwrap();
        println!(
            "{}: tracks hold {:?} (1 the PC, 2 the microphone, 4 Discord); the PC's click \
             belongs at sample frame {}, the microphone's at {}, Discord's at {}",
            path.display(),
            tracks.held(),
            PC_CLICK - START,
            MIC_CLICK - START,
            DISCORD_CLICK - START
        );
    }

    // -54 db floor below which lag correlation is noise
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
                .or_else(|| playing(&speakers, |_| true));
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
            // skip initial 2 s while timelines settle
            let middle = |left: &[f32]| left[2 * RATE as usize..6 * RATE as usize].to_vec();
            if level(&middle(device)) < QUIET || level(&middle(other)) < QUIET {
                println!("{name}: too quiet to say");
                return;
            }
            let (frames, alike) = lag(&middle(device), &middle(other), RATE as usize / 5);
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

    #[test]
    #[ignore = "records what the PC plays for 8 s and keeps none of it; something must be \
                playing"]
    fn a_sound_thread_held_up_loses_none_of_a_programs_sound() {
        enter_apartment();
        let origin = clock::now();
        // exclude-self loopback has 30 ms windows buffer, reader thread must prevent drops
        let heard = Heard::new(unsafe { open_process(std::process::id(), false) }.unwrap());
        let mut ended = None;
        for wait in [150, 400] {
            let began = Instant::now();
            let (mut frames, mut skips, mut lost) = (0, 0, 0);
            while began.elapsed() < Duration::from_secs(4) {
                // simulate stalled audio thread
                std::thread::sleep(Duration::from_millis(wait));
                while let Some(packet) = heard.packets.next() {
                    let packet = packet.unwrap();
                    let count = (packet.samples.len() / CHANNELS) as i64;
                    frames += count;
                    let Some(time) = placed(packet.flags, packet.stamp, origin) else {
                        continue;
                    };
                    let start = frame_at(time);
                    // gap over 5 ms indicates dropped packets
                    if let Some(end) = ended
                        && start - end > RATE / 200
                    {
                        skips += 1;
                        lost += start - end;
                    }
                    ended = Some(start + count);
                }
            }
            let took = began.elapsed().as_secs_f64();
            println!(
                "taken every {wait} ms: {:.1}% of {took:.1} s, {skips} stamps skipped ahead \
                 losing {} ms",
                frames as f64 / RATE as f64 / took * 100.,
                lost * 1000 / RATE
            );
            assert!(frames > 0, "nothing was playing, so nothing was read");
            assert_eq!(skips, 0, "sound was lost");
        }
    }

    fn part_of(process: u32, frames: usize, value: i16) -> Part {
        let mut part = Part::new(process);
        let mut timeline = Timeline::new();
        timeline.push(None, &vec![value; frames * CHANNELS]);
        part.timeline = Some(timeline);
        part
    }

    #[test]
    fn a_program_windows_would_not_give_is_left_alone_for_a_while() {
        let mut source = Source::new("discord", Tap::Discord, "", DISCORD);
        let at = Moment {
            origin: 0,
            now: 0,
            position: 0,
        };
        // invalid pid to avoid hitting real process
        let process = u32::MAX;
        let why = windows::core::Error::new(E_FAIL, "asked before");
        source.refused = Some(Refused {
            stream: process_stream(process, true),
            why: why.clone(),
            until: Instant::now() + REFUSED,
        });
        let again = source.follow_process(process, true, "it", at);
        assert_eq!(again.unwrap_err().message(), why.message());
        assert!(source.open.is_none());
    }

    #[test]
    fn programs_heard_together_are_added_and_wait_for_each_other() {
        let mut source = Source::new("discord", Tap::Discord, "", DISCORD);
        source.timeline.push(None, &vec![0; 3 * FRAME * CHANNELS]);
        source.parts.push(part_of(1, 2 * FRAME, 300));
        source.parts.push(part_of(2, FRAME, 50));
        // unjoined part does not block available frames
        source.parts.push(Part::new(3));
        assert_eq!(source.available(), FRAME);
        let mut block = [0; BLOCK];
        source.pop(&mut block);
        assert_eq!(block, [350; BLOCK]);
        assert_eq!(source.available(), 0);
        assert_eq!(source.parts.len(), 3);
    }

    #[test]
    fn programs_too_loud_together_clip_and_do_not_wrap() {
        let mut source = Source::new("discord", Tap::Discord, "", DISCORD);
        source.timeline.push(None, &vec![0; BLOCK]);
        // intermediate sum exceeds i16 max before third part pulls back in range
        for (process, value) in [(1, 30_000), (2, 30_000), (3, -30_000)] {
            source.parts.push(part_of(process, FRAME, value));
        }
        let mut block = [0; BLOCK];
        source.pop(&mut block);
        assert_eq!(block, [30_000; BLOCK]);
        source.timeline.push(None, &vec![0; BLOCK]);
        source.parts = vec![part_of(1, FRAME, 30_000), part_of(2, FRAME, 30_000)];
        source.pop(&mut block);
        assert_eq!(block, [i16::MAX; BLOCK]);
    }

    #[test]
    fn a_program_that_ended_is_heard_to_its_end_and_then_gone() {
        let mut source = Source::new("discord", Tap::Discord, "", DISCORD);
        source.timeline.push(None, &vec![0; 2 * BLOCK]);
        source.parts.push(part_of(1, 2 * FRAME, 300));
        source.parts.push(part_of(2, FRAME + 10, 50));
        let end = source.parts[1].finish(0);
        assert_eq!(end, Some(FRAME as i64 + 10));
        assert_eq!(source.available(), 2 * FRAME);
        let mut block = [0; BLOCK];
        source.pop(&mut block);
        assert_eq!(block, [350; BLOCK]);
        source.pop(&mut block);
        assert_eq!(block[..10 * CHANNELS], [350; 10 * CHANNELS]);
        assert_eq!(block[10 * CHANNELS..], [300; BLOCK - 10 * CHANNELS]);
        assert_eq!(source.parts.len(), 1);
    }

    #[test]
    fn one_stream_takes_over_where_several_programs_end() {
        let mut source = Source::new("pc audio", Tap::Pc, "", PC);
        source.parts.push(part_of(1, 500, 300));
        source.parts.push(part_of(2, 700, 50));
        // unjoined refused part retained for backoff
        source.parts.push(Part::new(3));
        source.finish_parts(0);
        assert_eq!(source.timeline.end(), 700);
        source
            .timeline
            .push(Some(time_of(600)), &[7; 200 * CHANNELS]);
        assert_eq!(source.timeline.end(), 800);
        assert!(source.parts[..2].iter().all(|part| part.over));
        assert!(!source.parts[2].over);
    }

    #[test]
    #[ignore = "records what the PC plays, not the microphone, for 14 s and keeps none of it; \
                something must be playing, and is taken for a second Discord: \
                ECHO_TEST_PROCESS names it, or it is the loudest but Discord, or Discord"]
    fn the_programs_added_together_are_the_pcs_sound_without_the_discords() {
        enter_apartment();
        let devices: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.unwrap();
        let listed = foreground::listed();
        let running = foreground::discords(&listed);
        // exclude recorder processes since mixer reports loopback peak
        let recorders: Vec<u32> = listed
            .iter()
            .filter(|(_, _, file)| file == "echo-recorder")
            .map(|(id, _, _)| *id)
            .collect();
        let outside = Mixer::new()
            .programs(&devices, &listed, &running)
            .unwrap_or_default();
        let stand_in = std::env::var("ECHO_TEST_PROCESS")
            .ok()
            .and_then(|process| process.parse().ok())
            .or_else(|| unsafe {
                let speakers = devices.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
                playing(&speakers, |id| {
                    outside.contains(&id) && !recorders.contains(&id)
                })
            })
            .or(running.first().copied())
            .expect("nothing is playing");
        // use self pid as dummy first discord when none running
        let first = running
            .iter()
            .copied()
            .find(|id| *id != stand_in)
            .unwrap_or(std::process::id());
        let discords = vec![first, stand_in];
        println!("discord {first}, and {stand_in} as a second");
        let one = Programs {
            discords: vec![discords[0]],
            others: None,
        };
        let mut mixer = Mixer::new();
        let began = Instant::now();
        let others = mixer.programs(&devices, &listed, &discords);
        println!("the mixer took {:?}: {others:?}", began.elapsed());
        let many = Programs { discords, others };

        let origin = clock::now();
        let mut sources = [
            Source::new("pc", Tap::Pc, "", PC),
            Source::new("discord", Tap::Discord, "", DISCORD),
            Source::new("moved pc", Tap::Pc, "", PC),
            Source::new("moved discord", Tap::Discord, "", DISCORD),
            Source::new("stand-in", Tap::Process(stand_in), "", GAME),
        ];
        let mut lefts = [const { Vec::new() }; 5];
        let (mut position, mut slowest) = (0, Duration::ZERO);
        let (to, back, end) = (4 * RATE, 10 * RATE, 14 * RATE);
        let mut asked = 0;
        while position < end {
            std::thread::sleep(POLL);
            let at = Moment {
                origin,
                now: frame_at(clock::now() - origin),
                position,
            };
            let stage = i32::from(at.now >= to) + i32::from(at.now >= back);
            if stage != asked {
                asked = stage;
                sources[2].recheck = Instant::now();
                sources[3].recheck = Instant::now();
            }
            let began = Instant::now();
            for (n, source) in sources.iter_mut().enumerate() {
                let moved = stage == 1 && (n == 2 || n == 3);
                source.poll(&devices, at, if moved { &many } else { &one });
            }
            slowest = slowest.max(began.elapsed());
            while sources.iter().all(|source| source.available() >= FRAME) {
                for (source, left) in sources.iter_mut().zip(&mut lefts) {
                    let mut block = [0; BLOCK];
                    source.pop(&mut block);
                    left.extend(
                        block
                            .iter()
                            .step_by(CHANNELS)
                            .map(|&sample| f32::from(sample) / 32768.),
                    );
                }
                position += FRAME as i64;
            }
        }
        println!("the slowest step took {slowest:?}");
        let level = |part: &[f32]| {
            (part.iter().map(|x| x * x).sum::<f32>() / part.len().max(1) as f32).sqrt()
        };
        let half = RATE as usize / 2;
        let [pc, discord, moved_pc, moved_discord, alone] = &lefts;
        for n in 1..26 {
            let part = |left: &[f32]| left[n * half..(n + 1) * half + half / 2].to_vec();
            let both = |a: &[f32], b: &[f32]| -> Vec<f32> {
                part(a).iter().zip(part(b)).map(|(a, b)| a + b).collect()
            };
            let (a, b) = (both(pc, discord), both(moved_pc, moved_discord));
            let (frames, alike) = lag(&a, &b, RATE as usize / 20);
            let alone = part(alone);
            let holds = |left: &[f32]| lag(&alone, &part(left), RATE as usize / 20).1;
            println!(
                "{:>4.1} s: both levels {:.5} and moved {:.5}, {:+.1} ms apart, alike \
                 {alike:.3}; the stand-in ({:.5}) is like the moved pc {:.3} ({:.5}), the \
                 moved discord {:.3} ({:.5})",
                n as f64 / 2.,
                level(&a),
                level(&b),
                frames as f64 * 1000. / RATE as f64,
                level(&alone),
                holds(moved_pc),
                level(&part(moved_pc)),
                holds(moved_discord),
                level(&part(moved_discord)),
            );
        }
    }

    #[test]
    fn a_game_that_closed_leaves_only_its_own_track_silent() {
        let mut settings = config::Audio::default();
        let (mut sources, _, _) = sources_for(&settings, Some(42), true);
        let before: Vec<Tap> = sources.iter().map(|source| source.from).collect();
        for source in &mut sources {
            source.game_closed();
        }
        for (source, was) in sources.iter().zip(&before) {
            if source.sound == GAME {
                assert!(source.from == Tap::Gone);
            } else {
                assert!(source.from == *was, "{} moved", source.label);
            }
        }
        assert!(sources.iter().any(|source| source.sound == GAME));

        // game-only mode keeps process tap since recorder restarts on game close
        settings.pc = PcAudio::Game;
        let (mut sources, _, _) = sources_for(&settings, Some(42), true);
        for source in &mut sources {
            source.game_closed();
        }
        assert!(sources[0].from == Tap::Process(42));
    }

    #[test]
    fn without_process_loopback_only_pc_and_mic_are_recorded() {
        let mut settings = config::Audio::default();
        // windows 10 fallback: device loopback + mic only
        let (sources, said, apart) = sources_for(&settings, Some(42), false);
        assert!(!apart);
        assert_eq!(said, ["pc audio", "microphone"]);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].sound, PC);
        assert!(sources[0].from == Tap::Device(eRender));
        assert_eq!(sources[1].sound, MIC);
        assert!(sources[1].from == Tap::Device(eCapture));

        settings.pc = PcAudio::Game;
        let (sources, said, apart) = sources_for(&settings, Some(42), false);
        assert!(!apart);
        assert_eq!(said, ["pc audio", "microphone"]);
        assert_eq!(sources[0].sound, PC);
        assert!(sources[0].from == Tap::Device(eRender));

        settings.pc = PcAudio::Off;
        let (sources, said, apart) = sources_for(&settings, Some(42), false);
        assert!(!apart);
        assert_eq!(said, ["microphone"]);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].sound, MIC);

        // windows 11 with process loopback keeps all four sources
        settings.pc = PcAudio::All;
        let (sources, said, apart) = sources_for(&settings, Some(42), true);
        assert!(apart);
        assert_eq!(said, ["pc audio", "game audio", "microphone", "discord"]);
        assert_eq!(sources.len(), 4);
    }
}
