//! Sound: what the PC plays, what the microphone hears and, apart, what Discord plays,
//! kept beside the video for the length of a clip.
//!
//! One thread lays every source on a gapless timeline, from what a thread that does
//! nothing else has read of it.
//! Whenever every timeline has a block ready, each source's block is kept as it is, not
//! compressed. A file's tracks are made of those blocks when the file is
//! (`echo_core::tracks::layout`): all of them mixed first, because most players only play
//! a file's first track, then each source alone, so the viewer can mute any of them by
//! playing the others together. A clip's are made as it is saved; a session's file is
//! given its tracks block by block for as long as it is written.
//!
//! Windows' encoder holds 8.5 MB for every track it is making, used or not, which for
//! four tracks is nearly twice what the sound itself takes uncompressed. So an encoder
//! lives only while a file is being made with it.
//!
//! Memory keeps as much sound as the picture's memory does, and a little more; a longer
//! buffer keeps the older sound on the drive. A clip's tracks are made of it a
//! stretch at a time, so the sound read for them is no more for a long clip than a short
//! one; their compressed frames are held until the file is written, and grow with it.
//!
//! Discord kept apart means the PC's sound is everything but Discord while Discord runs,
//! and Discord's own stream beside it; both change together when Discord starts, ends or
//! starts again. With more than one Discord running (Discord, PTB, Canary) each has a
//! stream, added together as one sound, and as Windows will leave out only one program at
//! a time, the PC's sound is the other programs' streams added together the same way.
//!
//! A device that is missing, refused or unplugged never stops the recording. Its track
//! carries silence and the device is tried again every few seconds. A device chosen in the
//! settings that cannot be used gives way to Windows' default until it is back.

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

/// Bits a second for a track with game sound in it: the encoder's highest setting.
const FULL_BITRATE: u32 = 192_000;
/// Bits a second for a track of voices only: the microphone, Discord, or both. Speech
/// needs far less.
const VOICE_BITRATE: u32 = 96_000;

/// How often what has been read of the devices is laid down. The reading is another
/// thread's, so this has room to be late.
const POLL: Duration = Duration::from_millis(20);
/// How much sound a device is asked to hold between reads, in 100 ns units. A program's
/// sound is held for 30 ms whatever is asked.
const DEVICE_BUFFER: i64 = SECOND / 2;
/// How often a missing device is tried again, and a working one checked against the default.
const RECHECK: Duration = Duration::from_secs(2);
/// How long a program is left alone after Windows would not give its stream, or the stream
/// of one of several heard together gave out. Asking can take Windows seconds, on the
/// thread every sound is laid down by.
const REFUSED: Duration = Duration::from_secs(10);
/// The sound kept reaches this much further back than the video's, which starts on a
/// keyframe up to a keyframe interval before the clip length.
const SLACK: i64 = 3 * SECOND;
/// The samples in one block of one source: `FRAME` sample frames of every channel.
const BLOCK: usize = FRAME * CHANNELS;
/// Blocks an encoder is given before the first one a clip wants of it. A frame is made of
/// its own block and the one before, and the encoder settles how it spends its bits over
/// a few more, so a clip's first frame is made as it would be in the middle of a stream.
const RUN_UP: usize = 4;
/// How far back a session's file is given sound from when it starts, in sample frames.
/// The file starts on a picture up to a keyframe interval old and leaves out what is
/// from before it.
const BACKLOG: i64 = 2 * RATE;
/// Blocks a clip's tracks are made of at a time, read from where they are kept: 10 s.
const STRETCH: usize = 469;

pub struct Audio {
    tracks: Arc<Tracks>,
    /// Set for the engine to find: the game with a track of its own has closed.
    game_closed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    summary: String,
}

/// The sound kept for clips, source by source, and the tracks a file is given of it.
pub struct Tracks {
    /// The tracks, in the order they go in a file.
    tracks: Vec<Track>,
    /// Which sound each source is, as that sound's bit, in the order their blocks are
    /// kept in.
    sources: Vec<u8>,
    /// The microphone's level in every track that holds it, its own too.
    mic_gain: f32,
    kept: Mutex<Kept>,
    /// The blocks older than memory holds, while more is kept than that, and how far back
    /// in sample frames everything kept reaches.
    older: Option<Spill>,
    reach: i64,
    /// The blocks memory holds once the drive can no longer be written.
    alone: usize,
}

/// Where sound goes that memory does not hold: the folder on the drive, and how much of
/// the picture memory holds.
type Drive<'a> = (&'a Arc<Folder>, i64);

struct Track {
    stream: Agile<IMFMediaType>,
    /// The sounds the track holds, one bit each.
    holds: u8,
    bitrate: u32,
}

/// What the sound thread keeps and whom it gives it to.
struct Kept {
    history: History,
    /// The taps of a session's file that wants the sound, one for each track, until the
    /// sound thread starts on it at its next block.
    wanted: Option<Vec<FileTap<Bytes>>>,
    /// The encoders making a session's file its tracks, while one is being written.
    live: Option<Agile<Vec<Output>>>,
    failures: u64,
}

/// One track of a session's file being made.
struct Output {
    encoder: Aac,
    tap: FileTap<Bytes>,
}

/// The newest blocks of every source, uncompressed: enough for a clip.
struct History {
    /// The most blocks kept.
    most: usize,
    /// The slot the oldest block kept is in. Slots are used round and round.
    first: usize,
    /// The sample frame each block kept starts at, counted from the origin, oldest first.
    /// They follow on from each other but where the clock has leapt.
    positions: VecDeque<i64>,
    /// Each source's blocks: `most` slots of `BLOCK` samples.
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

    /// Keeps one block of every source, which starts at sample frame `position`, in
    /// place of the oldest once full.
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

    /// Makes room for `most` blocks, with those kept as they were. It is never made less.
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

    /// The block of `source` that is `index` blocks after the oldest kept.
    fn block(&self, source: usize, index: usize) -> &[i16] {
        let at = (self.first + index) % self.most * BLOCK;
        &self.sound[source][at..at + BLOCK]
    }

    /// The block `index` blocks after the oldest kept, every source's, as bytes: one
    /// source after another, each sample little end first.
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

    /// The blocks `blocks` blocks after the oldest kept, copied out as stretches of at
    /// most [`STRETCH`] blocks: as samples, ready to be made into tracks, with no copy
    /// as bytes on the way.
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

/// Blocks of every source, one after another: each source's sound, and the sample frame
/// each block starts at.
struct Stretch {
    positions: Vec<i64>,
    sound: Vec<Vec<i16>>,
}

impl Stretch {
    /// Its blocks `blocks`, counted from its first, copied.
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

    /// Reads `blocks` of `sources` sources, as [`History::bytes`] lays them out, from
    /// wherever each is kept.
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

/// One track's share of a clip.
pub struct TrackClip {
    pub stream: Agile<IMFMediaType>,
    pub frames: Vec<Frame<Bytes>>,
}

impl Audio {
    /// Starts recording sound on the clock that began at `origin`, keeping enough for a clip
    /// `window` long. `None` when the settings turn every source off.
    ///
    /// `game` is the process of the game being recorded, if there is one. When the settings
    /// ask for all PC audio while a game is open, the game's own sound is recorded beside
    /// it on a track of its own (left out of the default mix, which already holds it in PC
    /// audio) so the viewer can switch a clip to game-only audio. When the settings ask for
    /// the game's sound alone, that process is all that is recorded (falling back to all PC
    /// audio with no game or where Windows cannot single it out).
    ///
    /// Discord is kept apart whenever the PC's sound is recorded: left out of it, with
    /// tracks of its own, silent while it is not running. Not with a playback device named
    /// in the settings: Windows' stream of everything but one program holds what every
    /// device plays.
    ///
    /// Sound older than the picture's memory holds is kept in `drive`'s folder.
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
                // Take `engine` whole, so the closure owns the `Agile` and not its fields.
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

    /// The game whose sound is on a track of its own has closed, and the recording runs
    /// on (`Source::game_closed`).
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
    /// Keeps the sound of `sources`, each named by its sound's bit, for `window` back, and
    /// makes files their tracks (`echo_core::tracks::layout`), the microphone at
    /// `mic_gain` in each that holds it. Memory holds as much as the picture's memory and
    /// a little more, and `drive` the rest; with no drive, memory holds it all.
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
                // Every encoder at this setting says the same of its stream, so one made
                // only to ask speaks for those that make the frames.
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

    /// Each track's stream type, in the order the tracks go in a file.
    pub fn streams(&self) -> Vec<Agile<IMFMediaType>> {
        self.tracks
            .iter()
            .map(|track| track.stream.clone())
            .collect()
    }

    /// What each track holds, in the order the tracks go in a file: the sounds' bits as
    /// `echo_core::mp4::mark_sounds` writes them.
    pub fn held(&self) -> Vec<u8> {
        self.tracks.iter().map(|track| track.holds).collect()
    }

    /// Has every track's frames go to a session's file as they are made, from the sound
    /// of the last moments on, in place of any file before it. `tap` gives the tap for
    /// the track with this number, counted from 0. The file leaves out what is from
    /// before its picture starts. The sound thread starts on it at its next block, and
    /// lets go of it once the file has ended.
    pub fn tap(&self, tap: impl Fn(usize) -> FileTap<Bytes>) {
        let taps = (0..self.tracks.len()).map(tap).collect();
        self.kept.lock().unwrap().wanted = Some(taps);
    }

    /// Keeps one block of every source, which starts at sample frame `position`, and
    /// gives a session's file being written its tracks of it. The sound thread's.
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
                // The oldest in memory goes to the drive before its place is taken.
                older.push(history.bytes(0), position - self.reach);
            }
        }
        history.push(blocks, position);
        let newest = history.positions.len() - 1;
        let mut from = newest;
        if let Some(taps) = wanted.take() {
            // The file before it is let go of first, and its encoders with it.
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
                    // Under the one lock with the blocks to come, so the file misses
                    // none and gets none twice.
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
                    // Every frame of sound can start a file, so each counts as a keyframe.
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
            // The file has ended: the encoders hold 8.5 MB each for nothing.
            *live = None;
        }
    }

    /// One block of the track holding `holds`, made of each source's block: a sound
    /// alone as it is, and the microphone at its level, alone or with others, made in
    /// `mixed`.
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

    /// As [`Tracks::between_pinned`], with nothing pinned.
    #[cfg(test)]
    pub fn between(&self, start: i64, end: i64, patience: Duration) -> Vec<TrackClip> {
        self.between_pinned(&Pinned::default(), start, end, patience)
    }

    /// What of the sound a clip asked for now will want, held from now on. The buffer goes
    /// on letting go of the oldest while the clip waits to be written: behind the clips
    /// before it, and while its file is made, which on a drive that has to spin up takes
    /// seconds. Memory reaches back only `SLACK` further than a clip, so a clip that took
    /// its sound when written would lose its start. Memory's is copied out as the
    /// stretches the clip's tracks are made of, so it is copied once.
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

    /// Each track's frames from `start` up to `end`, made now of the sound `pinned` when
    /// the clip was asked for ([`Tracks::pin`]) and what has been kept since. Sound is
    /// kept a moment after the picture it belongs to, so this waits up to `patience` for
    /// it to get there.
    ///
    /// The tracks are made side by side, each on a thread that gives way to anything
    /// else wanting a processor: half a minute of four tracks is a second's work. They
    /// are given the sound a stretch at a time, read in turn from where it is kept.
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
                // A track that has failed has stopped listening, and is empty anyway.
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

    /// The blocks a clip from `start` up to `end` is made of, oldest first, with the
    /// encoder's run-up before them: those `pinned`, then those kept since. Those on the
    /// drive are where they are, in pieces of at most [`STRETCH`]; memory's are copied out
    /// as stretches of samples, so the sound thread is not kept waiting while tracks are
    /// made.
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
        // Every block in four runs, one after another: the drive's and memory's that were
        // pinned, then the drive's and memory's since. `bounds` is where each run starts,
        // counted in blocks into all of them.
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
        // What of `from..until` is in a run, counted from where that run starts.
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

    /// The frames of one track that start within `wanted`, made of the stretches of
    /// blocks it is given until there are no more. The blocks before the first one
    /// wanted are the encoder's run-up.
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
        // The encoder keeps its last frames back for sound that is not coming.
        encoder.finish(&mut keep)?;
        Ok(frames)
    }

    /// The time the sound is kept up to.
    fn reach(&self) -> i64 {
        let kept = self.kept.lock().unwrap();
        kept.history
            .positions
            .back()
            .map_or(i64::MIN, |at| time_of(at + FRAME as i64))
    }
}

/// The sound held for a clip from when it was asked for ([`Tracks::pin`]): the blocks on
/// the drive then, and memory's copied out as stretches of samples.
#[derive(Default)]
pub struct Pinned {
    held: Vec<Frame<Held>>,
    copied: Vec<Arc<Stretch>>,
}

impl Pinned {
    /// The sample frame the newest block held starts at.
    fn last(&self) -> Option<i64> {
        self.copied
            .iter()
            .rev()
            .find_map(|stretch| stretch.positions.last().copied())
            .or_else(|| self.held.last().map(|block| block.time))
    }

    /// How many blocks are held.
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

/// Blocks a clip's tracks are given, in turn: some on the drive, to be read, or a stretch
/// of samples already copied out of memory.
enum Piece {
    Held(Vec<Frame<Held>>),
    Copied(Arc<Stretch>),
}

/// Has the calling thread give way to any other that wants a processor: a game's above
/// all. For work that is in no hurry.
fn give_way() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

struct Engine {
    origin: i64,
    /// Those on, in this order: the PC, the microphone, Discord.
    sources: Vec<Source>,
    /// One block per source, taken from its timeline to be kept.
    blocks: Vec<[i16; BLOCK]>,
    /// The sample frame, counted from `origin`, that the next block starts at. Every
    /// source's timeline has been taken up to here.
    position: i64,
    tracks: Arc<Tracks>,
    /// Set by the recorder when the game with a track of its own has closed.
    game_closed: Arc<AtomicBool>,
    /// Discord is kept apart, and looked for.
    apart: bool,
    /// The programs found when Discord was last looked for.
    programs: Programs,
    /// Windows' volume mixer, watched while more than one Discord is running and the PC's
    /// sound is recorded.
    mixer: Option<Mixer>,
    /// When to next look for Discord.
    look_for_discord: Instant,
}

/// The programs whose sound is told apart, each by its first process.
#[derive(Default, PartialEq)]
struct Programs {
    /// Each Discord running.
    discords: Vec<u32>,
    /// With more than one Discord running, the programs that play the rest of the PC's
    /// sound. `None` when that is not asked for, or Windows will not say.
    others: Option<Vec<u32>>,
}

/// A moment the sources are read at.
#[derive(Clone, Copy)]
struct Moment {
    /// When the recording's clock began.
    origin: i64,
    /// The sample frame that is now, counted from there.
    now: i64,
    /// The sample frame every source has been taken up to.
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
            // The clock leapt: the PC slept, or this thread was held up for seconds. Sound
            // for the missing stretch would be an age of silence, so skip over it.
            self.position = now - LAG;
            for source in &mut self.sources {
                source.restart(self.position);
            }
        }
        // A program that readies a sound is looked for at once, or its first would be lost.
        let readied = self.mixer.as_ref().is_some_and(Mixer::changed);
        if self.apart && (readied || Instant::now() >= self.look_for_discord) {
            self.look_for_discord = Instant::now() + RECHECK;
            let programs = self.look(devices);
            if programs != self.programs {
                self.programs = programs;
                // The PC's sound and Discord's change together, or Discord would be in
                // both for a moment, or in neither.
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

    /// Looks for the Discords running and, with more than one, for the programs that play
    /// the rest of the PC's sound, if that is recorded.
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

/// The sound sources to record for these settings and game, and whether Discord is kept
/// apart. Without Windows' per-process loopback (Windows 10), game-only and Discord-apart
/// streams do not exist, so PC audio records the playback device cleanly beside the
/// microphone with no silent tracks or retries.
fn sources_for(
    settings: &config::Audio,
    game: Option<u32>,
    process_loopback: bool,
) -> (Vec<Source>, Vec<&'static str>, bool) {
    let apart =
        process_loopback && settings.pc != PcAudio::Off && settings.output_device.is_empty();
    // What the PC's sound is when it is not the game's alone. The playback device
    // chosen is also where a game's sound is looked for when Windows will not single
    // the game out.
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

/// Where a source's sound comes from.
#[derive(Clone, Copy, PartialEq)]
enum Tap {
    /// A device of this kind: what a playback device plays, or what a microphone hears.
    /// Which one is the source's `chosen`.
    Device(EDataFlow),
    /// What this process and the processes it started play, and nothing else.
    Process(u32),
    /// Everything the PC plays but Discord: the default playback device while Discord is
    /// not running, Windows' stream of everything but Discord while one is, and every
    /// other program's own stream while more are.
    Pc,
    /// What every Discord running plays, and silence while none is.
    Discord,
    /// Nothing: the game whose sound alone this was has closed.
    Gone,
}

/// One device being recorded, or waiting to be.
struct Source {
    label: &'static str,
    from: Tap,
    /// What a game's sound gives way to when Windows will not single the game out. `None`
    /// when all PC audio is already recorded beside it, so a failure records silence
    /// rather than duplicating the PC stream.
    instead: Option<Tap>,
    /// Which sound this is, as its bit.
    sound: u8,
    /// The device the settings name, by Windows' id for it. Empty for Windows' default.
    chosen: String,
    timeline: Timeline,
    open: Option<Heard>,
    /// The programs this source is the sound of when it is several programs' added
    /// together, in place of `open`; the timeline is silent beside them.
    parts: Vec<Part>,
    /// When to next try the device, or check it is still the one to record.
    recheck: Instant,
    /// The stream of one program, or of everything but it, that Windows would not give.
    refused: Option<Refused>,
    /// The last thing said about this source, so it is said once.
    said: String,
}

/// A stream Windows would not give, and is not asked for again for a while.
struct Refused {
    /// As [`process_stream`] names it.
    stream: String,
    why: windows::core::Error,
    until: Instant,
}

/// One of several programs heard as one source.
struct Part {
    process: u32,
    open: Option<Heard>,
    /// Its sound, from when it joined the others. `None` until then, with what is read of
    /// it waiting.
    timeline: Option<Timeline>,
    /// Windows is not asked for its stream before this.
    retry: Instant,
    /// Heard no more, and gone once what is held of it has been taken.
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

    /// Lays down what has been read of it since the last time, once it has joined.
    fn read(&mut self, origin: i64) -> Result<()> {
        match (&self.open, &mut self.timeline) {
            (Some(open), Some(timeline)) => open.read(timeline, origin),
            _ => Ok(()),
        }
    }

    /// Hears no more of it, and says where what was heard ends, if it had joined.
    fn finish(&mut self, origin: i64) -> Option<i64> {
        let _ = self.read(origin);
        self.open = None;
        self.over = true;
        self.timeline.as_ref().map(Timeline::end)
    }
}

struct Open {
    capture: IAudioCaptureClient,
    /// Kept because dropping it stops the stream.
    _client: IAudioClient,
    id: String,
}

/// A stream that is open and being read.
struct Heard {
    /// Let go of first, so the stream is read no more by the time it is stopped.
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

    /// Lays down every packet read of the stream since the last time, each where
    /// Windows' own stamp puts it. An error is the stream having given out.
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

    /// Whole frames waiting to be taken of all this source is made of.
    fn available(&self) -> usize {
        self.parts
            .iter()
            .filter(|part| !part.over)
            .filter_map(|part| part.timeline.as_ref())
            .map(Timeline::available)
            .fold(self.timeline.available(), usize::min)
    }

    /// Takes the oldest block, its parts added together. Asked for only with that much
    /// [`Self::available`].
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

    /// Forgets what is held and continues from `position`.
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

    /// The game has closed and the recording runs on. A track of the game's sound alone
    /// (All) is silence from here, its stream let go: ⚠️ a process that has ended is not
    /// asked for again, since Windows can take seconds to answer for one, on the thread
    /// every sound is read by. Any other source is as it was.
    fn game_closed(&mut self) {
        if matches!(self.from, Tap::Process(_)) && self.instead.is_none() {
            self.from = Tap::Gone;
            self.recheck = Instant::now();
        }
    }

    /// Lays down whatever has been read of the device, and keeps the timeline moving when
    /// that is nothing.
    fn poll(&mut self, devices: &IMMDeviceEnumerator, at: Moment, programs: &Programs) {
        if Instant::now() >= self.recheck {
            let next = Instant::now() + RECHECK;
            self.recheck = next;
            self.follow_device(devices, at, programs);
            // Counted from the end of it, unless it asked to be looked at again sooner: it
            // can take Windows longer than the wait to answer.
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

    /// Opens the device to record if none is open, and moves to another when that
    /// changes: the user switched Windows' default, say from speakers to a headset, or
    /// the device chosen in the settings was unplugged or plugged back in. A source of
    /// one program's sound, or of everything but Discord, moves when Discord starts, ends
    /// or starts again.
    fn follow_device(&mut self, devices: &IMMDeviceEnumerator, at: Moment, programs: &Programs) {
        let flow = match self.from {
            Tap::Device(flow) => flow,
            Tap::Process(process) => {
                if let Err(e) = self.follow_process(process, true, "the game's own sound", at) {
                    if let Some(instead) = self.instead {
                        // Better everything than nothing: the PC's sound from here on.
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
                    // With more than one, the rest of them twice in the mix is better than
                    // nothing at all.
                    match self.follow_process(discord, false, "everything but discord", at) {
                        Ok(()) => return,
                        // As is Discord twice.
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
        // Dropped first: the old stream is stopped before a new one starts.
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

    /// Opens Windows' stream of what `process` and the processes it started play
    /// (`include`), or of everything but them, unless it is open already. Says `what` it
    /// records once it is. One Windows would not give is asked for again only after
    /// [`REFUSED`]; until then the answer is the one it gave.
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
        // The stream recorded until now is kept until the new one is open, so one that
        // will not open leaves no gap.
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

    /// Has this source be the sound of each of the programs `wanted`, added together,
    /// each with what it started. One stream is opened a call, since Windows can be slow
    /// to give one, and the next call comes at once while there are more to open. What was
    /// recorded until now is kept until the last is open, and the programs take over
    /// where it ends, so nothing is heard twice; a program that joins others is heard from
    /// its first moment. `false` with nothing changed if Windows gives none of them.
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

    /// Hears no more of the programs this source was the sound of. What takes over from
    /// them starts where they end.
    fn finish_parts(&mut self, origin: i64) {
        // One that had not joined yet is let go of, but one Windows would not give is
        // remembered, so that it is not asked for again too soon.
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

    /// Lays down what has been read of the stream since the last time.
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
    /// Told when Windows has the stream ready. Windows holds on to it until then, however
    /// long that takes, so what it was asked with is kept here: the wait for it may be
    /// over first.
    #[implement(IActivateAudioInterfaceCompletionHandler)]
    struct Ready {
        tell: Mutex<Sender<()>>,
        _asked: Asked,
    }
    struct Asked {
        _wanted: Box<AUDIOCLIENT_ACTIVATION_PARAMS>,
        _block: Box<Block>,
    }
    // Only ever read once made, and the pointer in the block is to what is beside it.
    unsafe impl Send for Asked {}
    unsafe impl Sync for Asked {}
    impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
        fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
            let _ = self.tell.lock().unwrap().send(());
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
    use windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_SILENT;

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
    /// `speakers` this moment, of those `wanted`, by process id; `None` if all are quiet.
    /// Asked of the mixer: the program is never opened.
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

    /// Noise that is the same every run, so that every frame made of it is as big as its
    /// bitrate lets it be.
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

    /// Keeps `blocks` more blocks of noise in every source, following on from `position`.
    fn feed(tracks: &Tracks, noise: &mut Noise, position: &mut i64, blocks: usize) {
        for _ in 0..blocks {
            let sound: Vec<[i16; BLOCK]> = tracks.sources.iter().map(|_| noise.block()).collect();
            tracks.keep(&sound, *position);
            *position += FRAME as i64;
        }
    }

    /// Taps for a file of `tracks` that note the time of every frame they are shown, by
    /// track, and want more for as long as `open` says so.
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

    /// The times of the frames made of blocks `from` up to `until`.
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
        // The default mix has PC + Mic (at 50%) + Discord, without adding GAME on top of PC.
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

        // From the middle of what is kept, where the encoders have a run-up, to before
        // its end, and the frames the encoders keep back are had of them too.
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
        // From the first block kept, where there is none to run up on, to the last.
        for track in span(0, 500) {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(0..200));
        }
        // Only the newest are kept: 10 s is 469 blocks.
        feed(&tracks, &mut noise, &mut position, 400);
        for track in span(0, 1000) {
            let made: Vec<i64> = track.frames.iter().map(|frame| frame.time).collect();
            assert_eq!(made, times(600 - 469..600));
        }
    }

    #[test]
    fn a_clip_written_late_from_memory_still_has_the_start_of_its_sound() {
        crate::com::start_media_foundation();
        // 10 s is 469 blocks, all in memory.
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

        // Written once memory has let go of its start, as one whose file waited on a
        // drive spinning up would be: the same sound, and to its end after the key.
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
        // 50 s, of which memory holds 33.
        let drive = Some((&folder, MEMORY));
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 50 * SECOND, drive).unwrap();
        drop(folder);
        // Every sample says which block and which source it is of.
        let said = |block: i64, source: usize| block as i16 + 5000 * source as i16;
        for block in 0..3000 {
            let sound: Vec<[i16; BLOCK]> =
                (0..2).map(|source| [said(block, source); BLOCK]).collect();
            tracks.keep(&sound, block * FRAME as i64);
        }
        std::thread::sleep(Duration::from_millis(500));

        let pieces = tracks.blocks(&Pinned::default(), i64::MIN, i64::MAX);
        // From the newest block a full 50 s (2343.75 blocks) back, to the last.
        let first = 3000 - 2345;
        assert!(
            matches!(&pieces[0], Piece::Held(blocks) if matches!(blocks[0].payload, Held::Disk(_))),
            "the oldest is on the drive"
        );
        assert!(
            matches!(pieces.last(), Some(Piece::Copied(_))),
            "the newest are copied out of memory"
        );
        // Those held read back, then those copied, follow on as one.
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

        // Its tracks have a frame for every block, across the stretches they are made of.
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

        // A clip asked for now and written only once the buffer has moved on past all of
        // it, as one waiting behind a long one's save would be: what it pinned is whole.
        let pinned = tracks.pin();
        let feed_on = |blocks: std::ops::Range<i64>| {
            for block in blocks {
                let sound: Vec<[i16; BLOCK]> = (0..2)
                    .map(|source| [said(block % 3000, source); BLOCK])
                    .collect();
                tracks.keep(&sound, block * FRAME as i64);
            }
        };
        // One that ends after it was asked for has its last moments, kept since.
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

    /// The sample frames of the blocks a clip of everything kept would be made of.
    fn kept(tracks: &Tracks) -> Vec<i64> {
        let pieces = tracks.blocks(&Pinned::default(), i64::MIN, i64::MAX);
        read(pieces, tracks.sources.len())
            .iter()
            .flat_map(|stretch| stretch.positions.iter().copied())
            .collect()
    }

    /// The stretches `pieces` of `sources` sources are, those on the drive read back.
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
        // 13 s, of which memory holds the 3 that sound reaches further back than pictures.
        let drive = Some((&folder, 0));
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND + SLACK, drive).unwrap();
        drop(folder);
        let (mut noise, mut position) = (Noise(7), 0);
        feed(&tracks, &mut noise, &mut position, 1000);
        assert_eq!(tracks.kept.lock().unwrap().history.positions.len(), 141);
        // From the newest block a full 13 s (609.375 blocks) back, to the last.
        let wanted: Vec<i64> = (1000 - 611..1000)
            .map(|block| block * FRAME as i64)
            .collect();
        assert_eq!(kept(&tracks), wanted);

        // As with sound in memory: from 2 s before, 93.75 blocks, but for the last two.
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
        // The folder taken away under it: no file can be made.
        std::fs::remove_dir_all(library.join(crate::spill::FOLDER)).unwrap();
        let drive = Some((&folder, 0));
        let tracks = Tracks::new(vec![GAME, MIC], 0.5, 10 * SECOND + SLACK, drive).unwrap();
        drop(folder);
        // Every sample says which block it is of.
        let feed_on = |blocks: std::ops::Range<i64>| {
            for block in blocks {
                tracks.keep(&[[block as i16; BLOCK]; 2], block * FRAME as i64);
            }
        };
        // Memory holds 141 blocks, so the last of these has the first handed to the drive.
        // Any more could come before or after the drive is found to have given out.
        feed_on(0..142);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !tracks.older.as_ref().unwrap().gave_out() {
            assert!(Instant::now() < deadline, "the drive never gave out");
            std::thread::sleep(Duration::from_millis(5));
        }
        // What memory held is the oldest there is, and nothing since is lost.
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
        // From 2 s before the block it started on, block 300, which is 93.75 blocks: so
        // from block 207. The encoders keep their last two frames until more sound comes.
        for track in seen.lock().unwrap().iter() {
            assert_eq!(*track, times(207..398));
        }
        assert_eq!(seen.lock().unwrap().len(), 3);

        // A second file takes the first one's place, and starts from its own last moments.
        let again = Arc::new(Mutex::new(Vec::new()));
        tracks.tap(noting(&again, &open));
        feed(&tracks, &mut noise, &mut position, 10);
        assert_eq!(seen.lock().unwrap()[0], times(207..398));
        assert_eq!(again.lock().unwrap()[0], times(307..408));

        // A file that has ended is let go of, and its encoders with it.
        open.store(false, Ordering::Release);
        feed(&tracks, &mut noise, &mut position, 1);
        assert!(tracks.kept.lock().unwrap().live.is_none());
        feed(&tracks, &mut noise, &mut position, 10);
        assert_eq!(again.lock().unwrap()[0], times(307..409));
    }

    /// What a clip's sound costs to keep, and to make tracks of: the three sources and
    /// four tracks of the settings as they ship, given noise for twice the time kept.
    /// No device is read and nothing is played.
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

        // A clip of the last half minute and a second more, as the key would save: its
        // sound pinned on the key's thread, under the sound thread's lock, then made.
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
        // The most held at once so far, which was while the clip's tracks were made.
        let (saved, most) = (private(), crate::memory::peak());

        // A session's file being written, and then ended.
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

    /// What a long clip's sound costs: the three sources and four tracks of the settings
    /// as they ship, `ECHO_TEST_MINUTES` of noise kept (10 otherwise), the older part on
    /// the drive of `ECHO_TEST_FOLDER` (the temporary folder's otherwise), and a clip made
    /// of all of it. No device is read and nothing is played.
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

    /// The whole of it against the PC's own sound: what is playing is kept for a few
    /// seconds, a clip's tracks are made of the middle of it and a session's file is
    /// given its tracks, each with a frame for every block and none twice. Nothing is
    /// written anywhere and nothing is listened to.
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
        // A clip of the second before last, asked for as its picture would end: the
        // sound of its last moment is still on its way.
        let end = clock::now() - origin;
        let clip = tracks.between(end - SECOND, end, Duration::from_millis(600));
        std::thread::sleep(Duration::from_secs(1));
        open.store(false, Ordering::Release);
        audio.stop();

        // The PC's sound with Discord kept apart: the two mixed, then each alone.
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
            // A second is 46.9 blocks.
            assert!((46..=47).contains(&times.len()), "{} frames", times.len());
            assert!(follow_on(&times));
            assert!(times[0] >= end - SECOND && *times.last().unwrap() < end);
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        for times in seen.iter() {
            println!("a file's track: {} frames", times.len());
            // From 2 s before it was asked for until it ended, 1 s to 1.6 s after by how
            // long the clip waited for its sound, less the two frames the encoder holds.
            assert!((135..=172).contains(&times.len()), "{} frames", times.len());
            assert!(follow_on(times));
        }
    }

    /// Writes a clip of three seconds of silence with a click in each source's sound, for
    /// measuring where a decoder puts them in each track:
    /// `ffmpeg -i <file> -map 0:a:<track> -f s16le -` and find the loudest sample. The
    /// file's path is printed, and where each click belongs.
    #[test]
    #[ignore = "writes a file for ffmpeg to measure where a clip's sound lands"]
    fn clicks_are_where_they_were_in_the_tracks_that_hold_them() {
        // Sample frames from the origin: one in the clip's first block but one, one late.
        const START: i64 = 40 * FRAME as i64;
        const PC_CLICK: i64 = START + 1500;
        const MIC_CLICK: i64 = START + 100_000;
        // In the clip's last block, whose frame the encoder gives only when asked to finish.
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
        // The last run's is not written over: it goes, or this one would be " (2)".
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

    #[test]
    #[ignore = "records what the PC plays for 8 s and keeps none of it; something must be \
                playing"]
    fn a_sound_thread_held_up_loses_none_of_a_programs_sound() {
        enter_apartment();
        let origin = clock::now();
        // Everything but this test, as the recorder asks for everything but Discord:
        // Windows keeps 30 ms of it, and read straight from Windows every 150 ms a fifth
        // of it is all that is had.
        let heard = Heard::new(unsafe { open_process(std::process::id(), false) }.unwrap());
        let mut ended = None;
        for wait in [150, 400] {
            let began = Instant::now();
            let (mut frames, mut skips, mut lost) = (0, 0, 0);
            while began.elapsed() < Duration::from_secs(4) {
                // The sound thread, kept from its work for this long.
                std::thread::sleep(Duration::from_millis(wait));
                while let Some(packet) = heard.packets.next() {
                    let packet = packet.unwrap();
                    let count = (packet.samples.len() / CHANNELS) as i64;
                    frames += count;
                    let Some(time) = placed(packet.flags, packet.stamp, origin) else {
                        continue;
                    };
                    let start = frame_at(time);
                    // Over 5 ms past where the last packet ended: sound is missing.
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

    /// A part that has joined and holds `frames` frames of `value`.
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
        // No process has this id, and this is Windows' answer to no one else.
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
        // One whose stream is open and waiting holds nothing up.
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
        // Over the top on the way to a sum that is not: the last brings it back.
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
        // It holds nothing up, however little is left of it.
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
        // Refused, and so remembered: it is not asked for again too soon.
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
        // Not a recorder: the mixer shows one as loud as what it records.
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
        // This test, which plays nothing, is the first if no other Discord is running.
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
        // The PC and Discord by one stream each, the same two moved to several and back,
        // and the second Discord's stand-in alone.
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

        // The game's sound alone in place of the PC's is not a track beside it: that
        // recording starts over for the PC's sound, and nothing is let go here.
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
        // Windows 10 with All + Mic + a game open: clean PC device loopback + mic only,
        // no silent game-only or Discord tracks.
        let (sources, said, apart) = sources_for(&settings, Some(42), false);
        assert!(!apart);
        assert_eq!(said, ["pc audio", "microphone"]);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].sound, PC);
        assert!(sources[0].from == Tap::Device(eRender));
        assert_eq!(sources[1].sound, MIC);
        assert!(sources[1].from == Tap::Device(eCapture));

        // Even if the file says Game Only on Windows 10, it records clean PC audio + mic.
        settings.pc = PcAudio::Game;
        let (sources, said, apart) = sources_for(&settings, Some(42), false);
        assert!(!apart);
        assert_eq!(said, ["pc audio", "microphone"]);
        assert_eq!(sources[0].sound, PC);
        assert!(sources[0].from == Tap::Device(eRender));

        // With PC audio off, only the microphone is recorded.
        settings.pc = PcAudio::Off;
        let (sources, said, apart) = sources_for(&settings, Some(42), false);
        assert!(!apart);
        assert_eq!(said, ["microphone"]);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].sound, MIC);

        // Windows 11 with All + Mic + a game open still keeps all four sources.
        settings.pc = PcAudio::All;
        let (sources, said, apart) = sources_for(&settings, Some(42), true);
        assert!(apart);
        assert_eq!(said, ["pc audio", "game audio", "microphone", "discord"]);
        assert_eq!(sources.len(), 4);
    }
}
