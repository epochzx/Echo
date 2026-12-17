//! Compresses a clip's picture again so that its file is smaller. The work is ffmpeg's,
//! run as a program of its own with no window and at the lowest priority: the picture is
//! decoded and encoded again, more carefully than the recorder can afford to while a game
//! runs, every sound track is copied as it is, and each frame keeps its own time.
//!
//! Nothing of the user's is touched until what came out has been checked: it runs as long,
//! holds the same sounds and is smaller by enough to be worth it. Then it is given the
//! marks the clip carried, and one more that says it was compressed, and takes the clip's
//! place (the clip as it was goes to the Recycle Bin) or is saved beside it as a new clip.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use echo_core::library::{Library, unfinished};
use echo_core::mp4::{self, Muted, Streams};
use echo_core::tracks;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::core::PCWSTR;

use crate::trim::{self, NewClip};
use crate::{mutes, work};

/// The program that does the work: beside the viewer, or wherever this PC keeps one.
const FFMPEG: &str = "ffmpeg.exe";
/// Starts a program with no console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Runs it only when nothing else wants the processor: a game being played comes first.
const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
/// How far what came out may differ in length from the clip and still be the clip.
const SLACK: Duration = Duration::from_millis(500);
/// What came out must be smaller than the clip by at least one part in this many, or the
/// clip is kept as it is: a pass that saves next to nothing still costs a little quality.
const WORTH_IT: u64 = 10;
/// How many lines of what ffmpeg said are kept for the reason it failed.
const LINES_KEPT: usize = 3;
/// How many seconds of a clip are compressed to reckon what the whole would come to.
const WINDOWS: u64 = 6;
/// How much of the clip must be encoded (or half a shorter clip) before reckoning its
/// final size from what ffmpeg has written so far: past the opening keyframe alone.
const ESTIMATE_AFTER: Duration = Duration::from_secs(2);
/// How many bytes ffmpeg must have written before reckoning from them: past the MP4
/// header alone, once real frames have been flushed to disk.
const ESTIMATE_BYTES: u64 = 256 * 1024;

/// How far along a compression is, and, once enough has been written, about what size
/// the file will come to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// From 0 to 1.
    pub done: f32,
    /// About how many bytes the file will come to, reckoned from what has been written so
    /// far. `None` until enough of the clip has been written to judge by.
    pub estimate: Option<u64>,
}

impl Progress {
    const ZERO: Self = Self {
        done: 0.,
        estimate: None,
    };
}

/// How much of the picture is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    /// The most of the picture kept of the three: "Best quality" in the box.
    #[default]
    Same,
    /// Less of it kept, for a smaller file.
    Smaller,
    /// The least of it kept, for the smallest.
    Smallest,
}

pub const QUALITIES: [Quality; 3] = [Quality::Same, Quality::Smaller, Quality::Smallest];

impl Quality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Same => "Best quality",
            Self::Smaller => "Reduced quality (smaller)",
            Self::Smallest => "Worst quality (smallest)",
        }
    }
}

/// How a clip's picture is compressed. What comes out is compressed the same way, so a
/// clip that plays on a PC before plays on it after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picture {
    H264,
    H265,
}

/// The compression a file names by these four letters, if it is one of ours.
fn picture(named: [u8; 4]) -> Option<Picture> {
    match &named {
        b"avc1" | b"avc3" => Some(Picture::H264),
        b"hvc1" | b"hev1" => Some(Picture::H265),
        _ => None,
    }
}

/// What does the encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoder {
    /// NVIDIA's encoder on the graphics card: quick, and no work for the processor.
    Nvidia,
    /// AMD's, the same for its cards.
    Amd,
    /// Intel's, on its cards and on the graphics built into its processors.
    Intel,
    /// The processor: slower, on any PC.
    Processor,
}

/// The encoders tried, in order: the next is tried when one fails. One for a card the PC
/// does not have fails as ffmpeg starts.
const ENCODERS: [Encoder; 4] = [
    Encoder::Nvidia,
    Encoder::Amd,
    Encoder::Intel,
    Encoder::Processor,
];

#[cfg(test)]
impl Encoder {
    /// Whether it is a graphics card's.
    fn on_the_card(self) -> bool {
        self != Encoder::Processor
    }
}

/// What is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    pub quality: Quality,
    /// The compressed clip takes the clip's place; otherwise it is a new clip beside it.
    pub replace: bool,
    /// Which sounds what comes out is to say are muted, if not what the clip's file says:
    /// a clip open in the player is muted as it is there.
    pub muted: Option<Muted>,
}

/// What came of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    /// The compressed clip: the clip itself, or the new one.
    pub clip: PathBuf,
    /// Bytes before and after.
    pub was: u64,
    pub is: u64,
}

/// Why a clip was not compressed. The clip is as it was in every case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// It was stopped part of the way.
    Stopped,
    /// What came out was not smaller by enough to be worth the quality a pass costs.
    NoSmaller,
    /// There is no ffmpeg beside the viewer or on this PC's `PATH`.
    NoProgram,
    /// The clip could not be read or what came of it not written: the same with every
    /// encoder.
    File(String),
    Problem(String),
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("it was stopped"),
            Self::NoSmaller => f.write_str("it is already about as small as this would make it"),
            Self::NoProgram => f.write_str("ffmpeg.exe is not beside Echo or on this PC"),
            Self::File(problem) | Self::Problem(problem) => f.write_str(problem),
        }
    }
}

impl From<std::io::Error> for Failed {
    fn from(error: std::io::Error) -> Self {
        Self::Problem(error.to_string())
    }
}

/// Stops a compression: the one under way, and any started with it afterwards. Every copy
/// stops the same one.
#[derive(Clone, Default)]
pub struct Stop(Arc<Stopping>);

#[derive(Default)]
struct Stopping {
    asked: AtomicBool,
    /// ffmpeg, while it runs.
    running: Mutex<Option<Child>>,
}

impl Stop {
    /// Ends ffmpeg now. What it had written is removed by whoever was waiting for it.
    pub fn stop(&self) {
        self.0.asked.store(true, Ordering::Release);
        if let Some(child) = self.running().as_mut() {
            let _ = child.kill();
        }
    }

    /// Whether a stop was asked for.
    pub fn asked(&self) -> bool {
        self.0.asked.load(Ordering::Acquire)
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Option<Child>> {
        self.0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where ffmpeg is: beside the viewer, or else the first on this PC's `PATH`.
pub fn program() -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .map(|viewer| viewer.with_file_name(FFMPEG));
    program_among(beside, std::env::var_os("PATH").as_deref())
}

fn program_among(beside: Option<PathBuf>, path: Option<&OsStr>) -> Option<PathBuf> {
    let listed = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .map(|folder| folder.join(FFMPEG));
    beside
        .into_iter()
        .chain(listed)
        .find(|program| program.is_file())
}

/// Compresses the clip at `clip`, one of `game`'s. `progress` hears how far along it is
/// (and, once enough has been written, about what size it will come to) on the thread
/// this is called on. Nothing must hold the clip open by the time it ends if the clip is
/// to be replaced.
pub fn compress(
    clip: &Path,
    game: &str,
    library: &Library,
    asked: Asked,
    stop: &Stop,
    mut progress: impl FnMut(Progress),
) -> Result<Done, Failed> {
    let _work = work::begin();
    let program = program().ok_or(Failed::NoProgram)?;
    let holds = mp4::streams(clip).unwrap_or_default();
    let kind = holds
        .picture
        .and_then(picture)
        .ok_or_else(|| Failed::Problem("its picture is not H.264 or H.265".to_owned()))?;
    let length = mp4::duration(clip)
        .filter(|length| !length.is_zero())
        .ok_or_else(|| Failed::Problem("its file does not say how long it runs".to_owned()))?;
    let details = fs::metadata(clip)?;
    let (was, saved) = (details.len(), details.modified()?);
    // A new clip's name is held from here.
    let copy = if asked.replace {
        None
    } else {
        Some(NewClip::claim(library, game)?)
    };
    let target = copy.as_ref().map_or(clip, NewClip::path).to_owned();
    // Written under another name and renamed when whole, so the gallery never lists half
    // a clip.
    let partial = unfinished(&target);

    let made = encode(
        &program,
        clip,
        &partial,
        kind,
        &|with| level(kind, with, asked.quality),
        None,
        ceiling(kind, holds.level, rate(was, length)),
        length,
        stop,
        &mut progress,
    )
    .and_then(|()| checked(&partial, holds, length, was));
    if let Err(e) = made {
        let _ = fs::remove_file(&partial);
        return Err(e);
    }
    carry_marks(clip, &partial, asked.muted, true);
    mutes::settle_made(&partial);
    let is = fs::metadata(&partial)?.len();
    if let Some(copy) = copy {
        let clip = copy.place()?;
        return Ok(Done { clip, was, is });
    }
    if let Err(e) = trim::take_the_place_of(&partial, clip, saved) {
        // Left where it is only if the clip has already gone to the bin for it.
        if clip.exists() {
            let _ = fs::remove_file(&partial);
        }
        return Err(Failed::Problem(e.to_string()));
    }
    Ok(Done {
        clip: target,
        was,
        is,
    })
}

/// Has ffmpeg write the clip at `clip` to `into` with only `area` of its picture: left,
/// top, width and height in the picture's own pixels, each even. The picture is encoded
/// again at a level that keeps it as it is (`kept_level`), the way the recorder writes
/// it, and every sound track is copied. What comes out is checked, and given the marks
/// the clip carries (`muted` in place of the clip's own) but not the one that says it was
/// cropped, which is the caller's. `progress` hears how far along it is, from 0 to 1.
pub fn crop(
    clip: &Path,
    into: &Path,
    area: (u32, u32, u32, u32),
    muted: Muted,
    stop: &Stop,
    mut progress: impl FnMut(f32),
) -> Result<(), Failed> {
    let program = program().ok_or(Failed::NoProgram)?;
    let holds = mp4::streams(clip).unwrap_or_default();
    let kind = holds
        .picture
        .and_then(picture)
        .ok_or_else(|| Failed::Problem("its picture is not H.264 or H.265".to_owned()))?;
    let length = mp4::duration(clip)
        .filter(|length| !length.is_zero())
        .ok_or_else(|| Failed::Problem("its file does not say how long it runs".to_owned()))?;
    let was = fs::metadata(clip)?.len();
    let (left, top, width, height) = area;
    let filter = format!("crop={width}:{height}:{left}:{top}");
    let made = encode(
        &program,
        clip,
        into,
        kind,
        &|with| kept_level(kind, with),
        Some(&filter),
        ceiling(kind, holds.level, rate(was, length)),
        length,
        stop,
        &mut |step| progress(step.done),
    )
    .and_then(|()| whole(into, holds, length).map(|_| ()));
    if let Err(e) = made {
        let _ = fs::remove_file(into);
        return Err(e);
    }
    carry_marks(clip, into, Some(muted), false);
    mutes::settle_made(into);
    Ok(())
}

/// About how big the clip at `clip` would come out at `quality`: a few seconds spread
/// along it are compressed the way the whole would be, and the rest is reckoned from them.
/// `None` where that cannot be done. Nothing of the clip is changed.
pub fn estimate(clip: &Path, quality: Quality, stop: &Stop) -> Option<u64> {
    let program = program()?;
    let holds = mp4::streams(clip)?;
    let kind = holds.picture.and_then(picture)?;
    let length = mp4::duration(clip).filter(|length| !length.is_zero())?;
    let was = fs::metadata(clip).ok()?.len();
    let ceiling = ceiling(kind, holds.level, rate(was, length));
    ENCODERS.into_iter().find_map(|with| {
        let level = level(kind, with, quality);
        let picture = sample(&program, clip, kind, with, level, ceiling, length, stop).ok()?;
        // The sound is copied, so it comes to what it is now.
        Some(picture + holds.sound_bytes)
    })
}

/// The seconds of a clip of this length that each window of a sample starts at: a second
/// each, spread evenly from end to end. What a clip takes changes along it (a fight,
/// then a menu), so one stretch alone could reckon it far too large or too small.
fn windows(length: Duration) -> Vec<u64> {
    let whole = length.as_secs();
    let count = whole.min(WINDOWS);
    (0..count)
        .map(|at| (2 * at + 1) * whole / (2 * count))
        .collect()
}

/// Compresses a sample of the clip's picture with this encoder at this level, into a
/// file of its own that is then deleted, and gives the size the whole clip's picture
/// would come to at that rate.
#[allow(clippy::too_many_arguments)]
fn sample(
    program: &Path,
    clip: &Path,
    kind: Picture,
    with: Encoder,
    level: &str,
    ceiling: u64,
    length: Duration,
    stop: &Stop,
) -> Result<u64, Failed> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let windows = windows(length);
    if windows.is_empty() {
        return Err(Failed::Problem(
            "the clip is too short to sample".to_owned(),
        ));
    }
    let into = std::env::temp_dir().join(format!(
        "echo-estimate-{}-{}.mp4",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let arguments = arguments(clip, &windows, &into, kind, with, level, ceiling);
    let runs = Duration::from_secs(windows.len() as u64);
    let made = run(program, &arguments, runs, stop, &mut |_| {})
        .and_then(|()| fs::metadata(&into).map_err(Failed::from));
    let _ = fs::remove_file(&into);
    let size = made?.len();
    Ok((size as f64 * length.as_secs_f64() / runs.as_secs_f64()) as u64)
}

/// Has ffmpeg write `clip` compressed to `into`, with the first encoder that manages it,
/// at the level `level` gives for it, the picture put through `filter` if one is given.
#[allow(clippy::too_many_arguments)]
fn encode(
    program: &Path,
    clip: &Path,
    into: &Path,
    kind: Picture,
    level: &dyn Fn(Encoder) -> &'static str,
    filter: Option<&str>,
    ceiling: u64,
    length: Duration,
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<(), Failed> {
    let mut failed = Failed::Problem("no encoder was tried".to_owned());
    for with in ENCODERS {
        let arguments = arguments_with(clip, &[], into, kind, with, level(with), ceiling, filter);
        match run(program, &arguments, length, stop, progress) {
            // A PC with no such graphics card, or a driver that will not have it: the
            // next encoder is tried from the start.
            Err(Failed::Problem(problem)) => {
                eprintln!("compressing with {with:?} failed: {problem}");
                failed = Failed::Problem(problem);
                progress(Progress::ZERO);
            }
            ended => return ended,
        }
    }
    Err(failed)
}

/// How much of the clip's file there is to a second of it, in kbit.
fn rate(size: u64, length: Duration) -> u64 {
    (size as f64 * 8. / 1000. / length.as_secs_f64().max(0.001)) as u64
}

/// The most NVIDIA's encoder may spend on a second, in kbit: what the level
/// the clip's own file names allows (`mp4::Level`), so the compressed clip is no higher a
/// level and plays wherever the clip did. A clip that runs above its own level is given
/// its own rate, and one that names no level its own rate twice over.
fn ceiling(kind: Picture, said: Option<mp4::Level>, rate: u64) -> u64 {
    let Some(level) = said else {
        return (rate * 2).max(20_000);
    };
    let allowed = match kind {
        Picture::H265 => {
            let (main, high) = match level.number {
                0..=93 => (10_000, 10_000),
                94..=120 => (12_000, 30_000),
                121..=123 => (20_000, 50_000),
                124..=150 => (25_000, 100_000),
                151..=153 => (40_000, 160_000),
                _ => (60_000, 240_000),
            };
            if level.high_tier { high } else { main }
        }
        // What the Main profile is allowed, which High is allowed a quarter more than.
        Picture::H264 => match level.number {
            0..=31 => 14_000,
            32..=40 => 20_000,
            41..=42 => 50_000,
            43..=50 => 135_000,
            _ => 240_000,
        },
    };
    allowed.max(rate)
}

/// What ffmpeg is told, to write `clip` to `into` at this level of quality (`level`),
/// the graphics card's encoder spending no more than `ceiling` kbit on a second.
/// `windows` is empty for the clip itself. For a sample it is the seconds of the clip
/// each window of it starts at: their pictures are written one after another, the way
/// the clip's would be, without the sound.
fn arguments(
    clip: &Path,
    windows: &[u64],
    into: &Path,
    kind: Picture,
    with: Encoder,
    level: &str,
    ceiling: u64,
) -> Vec<OsString> {
    arguments_with(clip, windows, into, kind, with, level, ceiling, None)
}

/// As `arguments`, with the picture put through `filter` (ffmpeg's words for it) first,
/// if one is given: a crop.
#[allow(clippy::too_many_arguments)]
fn arguments_with(
    clip: &Path,
    windows: &[u64],
    into: &Path,
    kind: Picture,
    with: Encoder,
    level: &str,
    ceiling: u64,
    filter: Option<&str>,
) -> Vec<OsString> {
    let mut all = Vec::new();
    let say = |all: &mut Vec<OsString>, words: &[&str]| {
        all.extend(words.iter().map(OsString::from));
    };
    say(
        &mut all,
        &[
            "-hide_banner",
            "-nostdin",
            "-y",
            // Only what went wrong is said, and how far along it is goes to its output.
            "-loglevel",
            "error",
            "-nostats",
            "-progress",
            "pipe:1",
        ],
    );
    if windows.is_empty() {
        say(&mut all, &["-i"]);
        all.push(clip.into());
        say(
            &mut all,
            &[
                // The picture, then every sound track in the file's order, each as it is.
                "-map",
                "0:v:0",
                "-map",
                "0:a?",
                "-c:a",
                "copy",
                // Each frame's time is counted as the clip counts it.
                "-enc_time_base:v",
                "demux",
            ],
        );
        if let Some(filter) = filter {
            say(&mut all, &["-vf", filter]);
        }
    } else {
        // The clip is opened once for each window, at that second of it, and the
        // windows' pictures are joined end to end.
        let mut joined = String::new();
        for (at, from) in windows.iter().enumerate() {
            say(&mut all, &["-ss", &from.to_string(), "-t", "1", "-i"]);
            all.push(clip.into());
            joined.push_str(&format!("[{at}:v:0]"));
        }
        joined.push_str(&format!("concat=n={}:v=1:a=0[sample]", windows.len()));
        say(
            &mut all,
            &["-filter_complex", &joined, "-map", "[sample]", "-an"],
        );
    }
    say(
        &mut all,
        &[
            // Each frame keeps its own time: a clip's frames are not evenly spaced.
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            // The same picture, its colours laid out as Intel's encoder takes them.
            match with {
                Encoder::Intel => "nv12",
                _ => "yuv420p",
            },
            // A keyframe every second, as the recorder writes them: a cut starts on one,
            // and the pictures along the trim bar are each one frame's work.
            "-force_key_frames",
            "expr:gte(t,n_forced*1)",
            match with {
                Encoder::Amd | Encoder::Intel => "-forced_idr",
                Encoder::Nvidia | Encoder::Processor => "-forced-idr",
            },
            "1",
            // No frame predicted from a later one, as the recorder writes none: a cut
            // copies frames in the order they are shown, and Windows' reader times a
            // file that has such frames late.
            "-bf",
            "0",
        ],
    );
    say(&mut all, &encoder(kind, with));
    if with == Encoder::Nvidia {
        // ⚠️ With no ceiling named it keeps to one of its own, too low for a clip's busy
        // seconds, which come out crushed whatever the level. A ceiling far above the
        // clip's own level has the file say a higher level.
        // AMD's and Intel's are not named one: it would take them off a fixed quality.
        let most = format!("{ceiling}k");
        say(&mut all, &["-maxrate", &most, "-bufsize", &most]);
    }
    say(&mut all, &[level_word(with), level]);
    if with == Encoder::Amd {
        // Its level is said for keyframes and for the frames between alike.
        say(&mut all, &["-qp_p", level]);
    }
    if kind == Picture::H265 {
        // The name Windows and Apple's players know H.265 in an MP4 by.
        say(&mut all, &["-tag:v", "hvc1"]);
    }
    // The file's description goes first, so it plays from a web page before it is all there.
    say(&mut all, &["-movflags", "+faststart", "-f", "mp4"]);
    all.push(into.into());
    all
}

/// How an encoder is asked for, apart from the level of quality.
fn encoder(kind: Picture, with: Encoder) -> Vec<&'static str> {
    match (with, kind) {
        (Encoder::Processor, Picture::H265) => vec![
            "-c:v",
            "libx265",
            "-preset",
            "medium",
            "-x265-params",
            "log-level=error",
        ],
        (Encoder::Processor, Picture::H264) => vec!["-c:v", "libx264", "-preset", "medium"],
        (Encoder::Amd, _) => vec![
            "-c:v",
            match kind {
                Picture::H265 => "hevc_amf",
                Picture::H264 => "h264_amf",
            },
            // Its most careful setting, at a fixed level of quality for every frame.
            "-usage",
            "transcoding",
            "-quality",
            "quality",
            "-rc",
            "cqp",
        ],
        (Encoder::Intel, _) => vec![
            "-c:v",
            match kind {
                Picture::H265 => "hevc_qsv",
                Picture::H264 => "h264_qsv",
            },
            // Its slowest, most careful setting. A level with no rate named aims at a
            // quality, not a size.
            "-preset",
            "veryslow",
        ],
        (Encoder::Nvidia, _) => vec![
            "-c:v",
            match kind {
                Picture::H265 => "hevc_nvenc",
                Picture::H264 => "h264_nvenc",
            },
            // Its slowest, most careful setting, aiming at a quality, not a size.
            "-preset",
            "p7",
            "-tune",
            "hq",
            "-rc",
            "vbr",
            "-b:v",
            "0",
            // It looks ahead and spends more where the eye looks: what the recorder
            // goes without.
            "-rc-lookahead",
            "32",
            "-spatial-aq",
            "1",
            "-temporal-aq",
            "1",
        ],
    }
}

/// The word an encoder takes its level of quality by.
fn level_word(with: Encoder) -> &'static str {
    match with {
        Encoder::Nvidia => "-cq",
        Encoder::Amd => "-qp_i",
        Encoder::Intel => "-global_quality",
        Encoder::Processor => "-crf",
    }
}

/// The level each quality is for each encoder: lower keeps more. The H.264 ones are the
/// H.265 ones, or x264's usual equals of them. AMD's and Intel's are NVIDIA's, on scales that
/// run the same way.
fn level(kind: Picture, with: Encoder, quality: Quality) -> &'static str {
    match (with, kind, quality) {
        (Encoder::Nvidia | Encoder::Amd | Encoder::Intel, _, Quality::Same) => "30",
        (Encoder::Nvidia | Encoder::Amd | Encoder::Intel, _, Quality::Smaller) => "33",
        (Encoder::Nvidia | Encoder::Amd | Encoder::Intel, _, Quality::Smallest) => "36",
        (Encoder::Processor, Picture::H265, Quality::Same) => "26",
        (Encoder::Processor, Picture::H265, Quality::Smaller) => "29",
        (Encoder::Processor, Picture::H265, Quality::Smallest) => "32",
        (Encoder::Processor, Picture::H264, Quality::Same) => "24",
        (Encoder::Processor, Picture::H264, Quality::Smaller) => "27",
        (Encoder::Processor, Picture::H264, Quality::Smallest) => "30",
    }
}

/// The level a crop is encoded at: well above Best quality, as a crop is asked for to
/// show less, not to be smaller. The processor's are the usual equals of the graphics
/// cards'.
fn kept_level(kind: Picture, with: Encoder) -> &'static str {
    match (with, kind) {
        (Encoder::Nvidia | Encoder::Amd | Encoder::Intel, _) => "24",
        (Encoder::Processor, Picture::H265) => "21",
        (Encoder::Processor, Picture::H264) => "19",
    }
}

/// Runs ffmpeg to its end, telling `progress` how far along it says it is.
pub(crate) fn run(
    program: &Path,
    arguments: &[OsString],
    length: Duration,
    stop: &Stop,
    progress: &mut dyn FnMut(Progress),
) -> Result<(), Failed> {
    if stop.asked() {
        return Err(Failed::Stopped);
    }
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
        .spawn()
        .map_err(|e| Failed::Problem(format!("ffmpeg could not be started: {e}")))?;
    tie(&child);
    let (said, errors) = (child.stdout.take(), child.stderr.take());
    *stop.running() = Some(child);
    // Asked to stop between the look above and ffmpeg being there to stop.
    if stop.asked() {
        stop.stop();
    }
    // Read as it comes, on a thread of its own: a pipe left to fill would hold ffmpeg up.
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut errors) = errors {
            let _ = errors.read_to_end(&mut text);
        }
        String::from_utf8_lossy(&text).into_owned()
    });
    if let Some(said) = said {
        let mut reading = Reading::default();
        for line in BufReader::new(said).lines().map_while(Result::ok) {
            if let Some(step) = reading.take(&line, length) {
                progress(step);
            }
        }
    }
    let errors = errors.join().unwrap_or_default();
    let ended = stop.running().take().map(|mut child| child.wait());
    if stop.asked() {
        return Err(Failed::Stopped);
    }
    match ended {
        Some(Ok(status)) if status.success() => Ok(()),
        Some(Ok(status)) => Err(failure(&errors, &status.to_string())),
        Some(Err(e)) => Err(Failed::Problem(e.to_string())),
        None => Err(Failed::Problem("ffmpeg was lost track of".to_owned())),
    }
}

/// Whether ffmpeg failed over a file, which another encoder would not change, or for
/// anything else it may have said: that is taken to be the encoder's.
fn failure(errors: &str, ended: &str) -> Failed {
    if errors
        .lines()
        .any(|line| line.trim_end().ends_with("No space left on device"))
    {
        return Failed::File("the drive is full".to_owned());
    }
    let reason = reason(errors, ended);
    if errors
        .lines()
        .any(|line| line.starts_with("Error opening input file"))
    {
        return Failed::File(reason);
    }
    Failed::Problem(reason)
}

/// Why ffmpeg failed, from what it said: its last few lines, or how it ended if it said
/// nothing.
fn reason(errors: &str, ended: &str) -> String {
    let lines: Vec<&str> = errors
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return format!("ffmpeg failed ({ended})");
    }
    lines[lines.len().saturating_sub(LINES_KEPT)..].join(" ")
}

/// Collects one block of ffmpeg's `-progress` lines (ending in `progress=...`) into how
/// far along the work is and, once enough is written, what size the file will come to.
#[derive(Default)]
struct Reading {
    written_us: Option<f64>,
    bytes: Option<u64>,
}

impl Reading {
    fn take(&mut self, line: &str, length: Duration) -> Option<Progress> {
        if let Some(value) = line.strip_prefix("total_size=") {
            self.bytes = value.trim().parse().ok();
        } else if let Some(value) = line.strip_prefix("out_time_us=") {
            self.written_us = value.trim().parse().ok();
        } else if line.starts_with("progress=") {
            let written_us = self.written_us.take();
            let bytes = self.bytes.take();
            return progress_of(written_us?, bytes, length);
        }
        None
    }
}

/// How far along a block of ffmpeg's progress says it is, from 0 to 1, and about what
/// size the file will come to once enough of a clip of `length` has been written.
fn progress_of(written_us: f64, bytes: Option<u64>, length: Duration) -> Option<Progress> {
    if length.is_zero() || !written_us.is_finite() {
        return None;
    }
    let total = length.as_secs_f64();
    let written = written_us / 1e6;
    let share = (written / total).clamp(0., 1.);
    let enough_time = ESTIMATE_AFTER.as_secs_f64().min(total * 0.5);
    let estimate = bytes
        .filter(|bytes| *bytes >= ESTIMATE_BYTES)
        .filter(|_| written >= enough_time && share > 0.)
        .map(|bytes| (bytes as f64 / share) as u64);
    Some(Progress {
        done: share as f32,
        estimate,
    })
}

/// Has Windows end ffmpeg when the viewer ends, however it ends: every ffmpeg started
/// here is put in one job, which Windows closes with the viewer.
fn tie(child: &Child) {
    static JOB: OnceLock<isize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
            return 0;
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        );
        if set.is_err() {
            let _ = CloseHandle(job);
            return 0;
        }
        job.0 as isize
    });
    if job != 0 {
        unsafe {
            let _ = AssignProcessToJobObject(HANDLE(job as _), HANDLE(child.as_raw_handle() as _));
        }
    }
}

/// Checks what ffmpeg wrote against the clip it was made from: the same sounds, the same
/// length, and smaller by enough. Returns its size.
fn checked(made: &Path, holds: Streams, length: Duration, was: u64) -> Result<u64, Failed> {
    let is = whole(made, holds, length)?;
    if !worth_it(was, is) {
        return Err(Failed::NoSmaller);
    }
    Ok(is)
}

/// Checks what ffmpeg wrote is the whole clip it was made from: a picture, the same
/// sounds, the same length. Returns its size.
pub(crate) fn whole(made: &Path, holds: Streams, length: Duration) -> Result<u64, Failed> {
    let wrong = |what: &str| Failed::Problem(format!("what was written {what}"));
    let written = mp4::streams(made).ok_or_else(|| wrong("is not a clip"))?;
    if written.picture.is_none() {
        return Err(wrong("has no picture"));
    }
    if written.sounds != holds.sounds {
        return Err(wrong("does not have every sound track"));
    }
    let runs = mp4::duration(made).ok_or_else(|| wrong("does not say how long it runs"))?;
    if runs.abs_diff(length) > SLACK {
        return Err(wrong("is not as long as the clip"));
    }
    Ok(fs::metadata(made)?.len())
}

/// Whether a clip of `is` bytes is enough smaller than one of `was` to take its place.
pub fn worth_it(was: u64, is: u64) -> bool {
    is <= was - was / WORTH_IT
}

/// Gives what was written the marks the clip carries, and the one that says it was
/// compressed if `compressed`. It is whole and plays without any of them, so a failure
/// here is not a failed compression.
pub(crate) fn carry_marks(clip: &Path, made: &Path, muted: Option<Muted>, compressed: bool) {
    // Read now, not when the work began: the player may have written a mute meanwhile.
    let about = mp4::about(clip);
    tracks::settle(made);
    if about.trimmed
        && let Err(e) = mp4::mark_trimmed(made)
    {
        eprintln!("the compressed clip is not marked as trimmed: {e}");
    }
    if let Err(e) = mp4::mark_bookmarks(made, &mp4::bookmarks(clip)) {
        eprintln!("the compressed recording does not have its bookmarks: {e}");
    }
    // Every sound track is copied as it is, in the same order.
    if let Some(held) = mp4::sounds(clip)
        && let Err(e) = mp4::mark_sounds(made, &held)
    {
        eprintln!("the compressed clip does not say what its sound tracks hold: {e}");
    }
    let muted = muted.unwrap_or(about.muted);
    if muted.any()
        && let Err(e) = mp4::mark_muted(made, muted)
    {
        eprintln!("the compressed clip does not say what is muted in it: {e}");
    }
    if (compressed || about.compressed)
        && let Err(e) = mp4::mark_compressed(made)
    {
        eprintln!("the compressed clip is not marked as compressed: {e}");
    }
    if about.cropped
        && let Err(e) = mp4::mark_cropped(made)
    {
        eprintln!("the compressed clip is not marked as cropped: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failure_over_a_file_is_the_same_with_every_encoder() {
        let ended = "exit code: 1";
        assert_eq!(
            failure(
                "[out#0/mp4 @ 01] Error muxing a packet: No space left on device\r\n\
                 [out#0/mp4 @ 01] Error writing trailer\r\n",
                ended
            ),
            Failed::File("the drive is full".to_owned())
        );
        assert!(matches!(
            failure(
                "[in#0 @ 01] Error opening input: Invalid data found when processing input\n\
                 Error opening input file D:/Clips/Echo 1.mp4.\n\
                 Error opening input files: Invalid data found when processing input\n",
                ended
            ),
            Failed::File(_)
        ));
        // A card that has no such encoder, and anything not known.
        for errors in [
            "[hevc_nvenc @ 01] Cannot load nvcuda.dll\n\
             Error while opening encoder - maybe incorrect parameters\n",
            "[hevc_nvenc @ 01] OpenEncodeSessionEx failed: out of memory (10)\n",
            "",
        ] {
            assert!(matches!(failure(errors, ended), Failed::Problem(_)));
        }
    }

    #[test]
    fn a_clip_is_compressed_the_way_it_already_is() {
        assert_eq!(picture(*b"hvc1"), Some(Picture::H265));
        assert_eq!(picture(*b"hev1"), Some(Picture::H265));
        assert_eq!(picture(*b"avc1"), Some(Picture::H264));
        assert_eq!(picture(*b"av01"), None);
        assert_eq!(picture(*b"mp4a"), None);
    }

    fn told(kind: Picture, with: Encoder, quality: Quality) -> Vec<String> {
        arguments(
            Path::new(r"D:\Clips\a clip.mp4"),
            &[],
            Path::new(r"D:\Clips\a clip.mp4.partial"),
            kind,
            with,
            level(kind, with, quality),
            100_000,
        )
        .into_iter()
        .map(|word| word.to_string_lossy().into_owned())
        .collect()
    }

    /// The word after `word`, where ffmpeg is told it.
    fn after<'a>(told: &'a [String], word: &str) -> Option<&'a str> {
        let at = told.iter().position(|said| said == word)?;
        told.get(at + 1).map(String::as_str)
    }

    #[test]
    fn ffmpeg_is_told_to_keep_everything_but_the_pictures_size() {
        for kind in [Picture::H264, Picture::H265] {
            for with in ENCODERS {
                for quality in QUALITIES {
                    let told = told(kind, with, quality);
                    // The clip in, the partial out, with spaces in their names whole.
                    assert_eq!(after(&told, "-i"), Some(r"D:\Clips\a clip.mp4"));
                    assert_eq!(
                        told.last().map(String::as_str),
                        Some(r"D:\Clips\a clip.mp4.partial")
                    );
                    // A name ffmpeg cannot tell the kind of file from.
                    assert_eq!(after(&told, "-f"), Some("mp4"));
                    assert_eq!(after(&told, "-c:a"), Some("copy"));
                    assert_eq!(after(&told, "-fps_mode"), Some("passthrough"));
                    // No encoder is left to its own way with frames out of order.
                    assert_eq!(after(&told, "-bf"), Some("0"));
                    assert_eq!(told.iter().filter(|word| *word == "-bf").count(), 1);
                    assert!(told.iter().any(|word| word == "0:a?"));
                    assert!(told.iter().any(|word| word == "-nostdin"));
                    assert_eq!(
                        after(&told, "-tag:v").is_some(),
                        kind == Picture::H265,
                        "{told:?}"
                    );
                    let encoder = after(&told, "-c:v").unwrap();
                    let maker = match with {
                        Encoder::Nvidia => "nvenc",
                        Encoder::Amd => "amf",
                        Encoder::Intel => "qsv",
                        Encoder::Processor => "lib",
                    };
                    assert!(encoder.contains(maker), "{encoder} for {with:?}");
                    // Each takes its keyframes whole by its own name for it, and the
                    // picture laid out as it can take it.
                    let whole = match with {
                        Encoder::Amd | Encoder::Intel => "-forced_idr",
                        _ => "-forced-idr",
                    };
                    assert_eq!(after(&told, whole), Some("1"));
                    let layout = if with == Encoder::Intel {
                        "nv12"
                    } else {
                        "yuv420p"
                    };
                    assert_eq!(after(&told, "-pix_fmt"), Some(layout));
                    // AMD's is told its level for the frames between keyframes too.
                    let between = (with == Encoder::Amd).then(|| after(&told, "-qp_i").unwrap());
                    assert_eq!(after(&told, "-qp_p"), between);
                    // NVIDIA's encoder is named a ceiling, or keeps a low one.
                    let most = (with == Encoder::Nvidia).then_some("100000k");
                    assert_eq!(after(&told, "-maxrate"), most);
                    assert_eq!(after(&told, "-bufsize"), most);
                    assert_eq!(
                        encoder.contains("264"),
                        kind == Picture::H264,
                        "{encoder} for {kind:?}"
                    );
                    assert!(after(&told, level_word(with)).is_some());
                }
            }
        }
    }

    #[test]
    fn the_ceiling_is_what_the_clips_own_level_allows() {
        let level = |number, high_tier| Some(mp4::Level { number, high_tier });
        // A 1440p clip of the recorder's: H.265 level 5.0, high tier, 50 Mbit/s.
        assert_eq!(ceiling(Picture::H265, level(150, true), 50_000), 100_000);
        assert_eq!(ceiling(Picture::H265, level(150, false), 20_000), 25_000);
        assert_eq!(ceiling(Picture::H265, level(123, true), 30_000), 50_000);
        assert_eq!(ceiling(Picture::H265, level(186, true), 90_000), 240_000);
        assert_eq!(ceiling(Picture::H264, level(42, false), 30_000), 50_000);
        assert_eq!(ceiling(Picture::H264, level(51, false), 50_000), 240_000);
        // A clip that runs above what its level allows is not held under its own rate.
        assert_eq!(ceiling(Picture::H265, level(120, false), 50_000), 50_000);
        // One that names no level is given room above its own rate.
        assert_eq!(ceiling(Picture::H265, None, 50_000), 100_000);
        assert_eq!(ceiling(Picture::H264, None, 2_000), 20_000);
        // 50 MB over 8 s is 50 Mbit/s; a clip of no length divides nothing by nothing.
        assert_eq!(rate(50_000_000, Duration::from_secs(8)), 50_000);
        assert!(rate(1, Duration::ZERO) > 0);
    }

    #[test]
    fn a_sample_is_seconds_spread_from_one_end_of_a_clip_to_the_other() {
        assert_eq!(windows(Duration::from_secs(31)), [2, 7, 12, 18, 23, 28]);
        assert_eq!(
            windows(Duration::from_millis(118_350)),
            [9, 29, 49, 68, 88, 108]
        );
        // A short clip is sampled a second at a time, each second once, and every
        // window ends inside the clip.
        assert_eq!(windows(Duration::from_millis(3_400)), [0, 1, 2]);
        assert_eq!(windows(Duration::from_secs(6)), [0, 1, 2, 3, 4, 5]);
        assert_eq!(windows(Duration::from_millis(900)), [0u64; 0]);
        for seconds in 1..200 {
            let windows = windows(Duration::from_secs(seconds));
            assert!(windows.is_sorted_by(|a, b| a < b), "{seconds}: {windows:?}");
            assert!(windows.iter().all(|from| *from < seconds));
        }
    }

    #[test]
    fn a_sample_is_the_pictures_of_its_windows_end_to_end_without_the_sound() {
        let told: Vec<String> = arguments(
            Path::new(r"D:\Clips\a clip.mp4"),
            &[2, 7],
            Path::new(r"C:\Temp\sample.mp4"),
            Picture::H265,
            Encoder::Nvidia,
            "24",
            100_000,
        )
        .into_iter()
        .map(|word| word.to_string_lossy().into_owned())
        .collect();
        let at = |word: &str| told.iter().position(|said| said == word).unwrap();
        // The clip is opened at each window's second, for a second.
        assert_eq!(
            told[at("-ss")..at("-ss") + 5],
            ["-ss", "2", "-t", "1", "-i"]
        );
        assert_eq!(told.iter().filter(|word| *word == "-i").count(), 2);
        assert_eq!(
            after(&told, "-filter_complex"),
            Some("[0:v:0][1:v:0]concat=n=2:v=1:a=0[sample]")
        );
        assert_eq!(after(&told, "-map"), Some("[sample]"));
        assert!(told.iter().any(|word| word == "-an"));
        assert!(!told.iter().any(|word| word == "copy" || word == "demux"));
        // Compressed the way the clip would be.
        assert_eq!(after(&told, "-cq"), Some("24"));
        assert_eq!(after(&told, "-bf"), Some("0"));
        assert_eq!(after(&told, "-maxrate"), Some("100000k"));
    }

    #[test]
    fn a_better_quality_is_a_lower_level() {
        let number = |kind, with, quality| level(kind, with, quality).parse::<u32>().unwrap();
        for kind in [Picture::H264, Picture::H265] {
            for with in ENCODERS {
                assert!(number(kind, with, Quality::Same) < number(kind, with, Quality::Smaller));
                assert!(
                    number(kind, with, Quality::Smaller) < number(kind, with, Quality::Smallest)
                );
            }
        }
    }

    fn read_block(lines: &[&str], length: Duration) -> Option<Progress> {
        let mut reading = Reading::default();
        lines
            .iter()
            .filter_map(|line| reading.take(line, length))
            .last()
    }

    #[test]
    fn progress_is_how_much_of_the_clip_is_written() {
        let length = Duration::from_secs(30);
        let done =
            |line: &str, length| read_block(&[line, "progress=continue"], length).map(|p| p.done);
        assert_eq!(done("out_time_us=15000000", length), Some(0.5));
        assert_eq!(done("out_time_us=0", length), Some(0.));
        // Past the end, and before anything is written, stay in the bar.
        assert_eq!(done("out_time_us=31000000", length), Some(1.));
        assert_eq!(done("out_time_us=-33333", length), Some(0.));
        assert_eq!(done("out_time_us=N/A", length), None);
        assert_eq!(done("out_time=00:00:15.000000", length), None);
        assert_eq!(done("progress=continue", length), None);
        assert_eq!(done("out_time_us=15000000", Duration::ZERO), None);
    }

    #[test]
    fn live_estimate_waits_for_real_bytes_and_two_seconds_then_scales_the_size() {
        let length = Duration::from_secs(30);
        // Header alone before ffmpeg flushes a write buffer: never reckoned from.
        assert_eq!(
            read_block(
                &["total_size=48", "out_time_us=4000000", "progress=continue"],
                length
            ),
            Some(Progress {
                done: 4. / 30.,
                estimate: None,
            })
        );
        // Too early in the clip (under 2 s): waits past the opening keyframe.
        assert_eq!(
            read_block(
                &[
                    "total_size=1048576",
                    "out_time_us=1000000",
                    "progress=continue"
                ],
                length
            ),
            Some(Progress {
                done: 1. / 30.,
                estimate: None,
            })
        );
        // Past 2 s and 256 KiB flushed: scales to the full length.
        assert_eq!(
            read_block(
                &[
                    "total_size=5000000",
                    "out_time_us=3000000",
                    "progress=continue"
                ],
                length
            ),
            Some(Progress {
                done: 0.1,
                estimate: Some(50_000_000),
            })
        );
        // A short clip (3 s) reckons once half of it is written.
        assert_eq!(
            read_block(
                &[
                    "total_size=500000",
                    "out_time_us=1500000",
                    "progress=continue"
                ],
                Duration::from_secs(3)
            ),
            Some(Progress {
                done: 0.5,
                estimate: Some(1_000_000),
            })
        );
        // Past the clip's nominal length clamps to the written size rather than shrinking.
        assert_eq!(
            read_block(
                &[
                    "total_size=40000000",
                    "out_time_us=31000000",
                    "progress=end"
                ],
                length
            ),
            Some(Progress {
                done: 1.,
                estimate: Some(40_000_000),
            })
        );
        // A stale size from a block with no time does not carry into the next block.
        let mut reading = Reading::default();
        assert_eq!(reading.take("total_size=5000000", length), None);
        assert_eq!(reading.take("out_time_us=N/A", length), None);
        assert_eq!(reading.take("progress=continue", length), None);
        assert_eq!(reading.take("out_time_us=3000000", length), None);
        assert_eq!(
            reading.take("progress=continue", length),
            Some(Progress {
                done: 0.1,
                estimate: None,
            })
        );
    }

    #[test]
    fn a_failure_is_told_in_ffmpegs_last_words() {
        assert_eq!(reason("", "exit code: 1"), "ffmpeg failed (exit code: 1)");
        assert_eq!(
            reason("\r\n  \r\n", "exit code: 1"),
            "ffmpeg failed (exit code: 1)"
        );
        assert_eq!(reason("one\r\ntwo\r\n", "exit code: 1"), "one two");
        assert_eq!(
            reason("one\ntwo\nthree\nfour\n", "exit code: 1"),
            "two three four"
        );
    }

    #[test]
    fn only_a_clip_a_tenth_smaller_takes_the_clips_place() {
        assert!(worth_it(1000, 900));
        assert!(worth_it(1000, 200));
        assert!(!worth_it(1000, 901));
        assert!(!worth_it(1000, 1000));
        assert!(!worth_it(1000, 1200));
    }

    #[test]
    fn ffmpeg_beside_the_viewer_comes_before_one_on_the_path() {
        let scratch = std::env::temp_dir().join(format!("echo-ffmpeg-test-{}", std::process::id()));
        let (beside, first, second) = (
            scratch.join("app"),
            scratch.join("one"),
            scratch.join("two"),
        );
        for folder in [&beside, &first, &second] {
            fs::create_dir_all(folder).unwrap();
        }
        let path = std::env::join_paths([&first, &second]).unwrap();
        let ours = beside.join(FFMPEG);
        // None anywhere.
        assert_eq!(program_among(Some(ours.clone()), Some(&path)), None);
        assert_eq!(program_among(None, None), None);
        // The first folder of the path that has one.
        fs::write(second.join(FFMPEG), b"").unwrap();
        assert_eq!(
            program_among(Some(ours.clone()), Some(&path)),
            Some(second.join(FFMPEG))
        );
        fs::write(first.join(FFMPEG), b"").unwrap();
        assert_eq!(
            program_among(Some(ours.clone()), Some(&path)),
            Some(first.join(FFMPEG))
        );
        // The one beside the viewer before either.
        fs::write(&ours, b"").unwrap();
        assert_eq!(program_among(Some(ours.clone()), Some(&path)), Some(ours));
        fs::remove_dir_all(&scratch).unwrap();
    }

    /// Has ffmpeg make a silent test pattern the way the recorder writes a clip: a
    /// keyframe a second and no frame predicted from a later one, a frame missing in
    /// every seven, and three sound tracks. Noise keeps it from compressing to nothing.
    fn pattern(program: &Path, kind: Picture, into: &Path) {
        let picture: &[&str] = match kind {
            Picture::H265 => &[
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-x265-params",
                "qp=14:bframes=0:keyint=60:min-keyint=60:log-level=error",
                "-tag:v",
                "hvc1",
            ],
            Picture::H264 => &[
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-qp",
                "14",
                "-bf",
                "0",
                "-g",
                "60",
            ],
        };
        let silence = ["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"];
        let made = Command::new(program)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=s=1280x720:r=60:d=8,noise=alls=10:allf=t,select='not(eq(mod(n\\,7)\\,3))'")
            .args(silence)
            .args(silence)
            .args(silence)
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:a", "-t", "8"])
            .args(["-fps_mode", "passthrough", "-pix_fmt", "yuv420p"])
            .args(picture)
            .args(["-c:a", "aac", "-b:a", "96k", "-video_track_timescale", "60000"])
            .args(["-f", "mp4"])
            .arg(into)
            // As the compression itself runs: out of sight, and behind a game.
            .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
            .status()
            .unwrap();
        assert!(made.success(), "ffmpeg did not make the pattern");
    }

    /// Crops a pattern as a new clip, then over itself cut down too, and checks the size
    /// of the picture and what is kept each time:
    /// `cargo test -p echo-viewer crops_a_pattern -- --ignored --nocapture`. With
    /// `ECHO_TEST_FOLDER=<empty folder>` everything written is left there. ⚠️ Leaves the
    /// pattern in the Recycle Bin.
    #[test]
    #[ignore = "needs ffmpeg, and leaves a test pattern in the Recycle Bin"]
    fn crops_a_pattern_and_keeps_what_the_clip_carried() {
        use crate::crop::{self, Area};
        use echo_core::library::ClipTime;

        let program = program().expect("ffmpeg on the PATH");
        let kept = std::env::var_os("ECHO_TEST_FOLDER").map(PathBuf::from);
        let folder = kept.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!("echo-crop-test-{}", std::process::id()))
        });
        let library = Library::new(&folder);
        let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let at = ClipTime {
            year: 2026,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
        };
        let clip = library.clip_path("Pattern", &at);
        fs::create_dir_all(clip.parent().unwrap()).unwrap();
        pattern(&program, Picture::H265, &clip);
        tracks::play_first_sound_track_only(&clip).unwrap();
        mp4::mark_sounds(&clip, &tracks::layout(tracks::PC | tracks::MIC)).unwrap();
        fs::File::options()
            .write(true)
            .open(&clip)
            .and_then(|file| file.set_modified(then))
            .unwrap();
        assert_eq!(mp4::streams(&clip).unwrap().size, Some((1280, 720)));
        let no_mic = Muted {
            mic: true,
            ..Muted::default()
        };
        let area = Area {
            left: 200,
            top: 100,
            width: 640,
            height: 360,
        };

        // As a new clip, the whole length.
        let mut heard = Vec::new();
        let began = std::time::Instant::now();
        let copy = crop::save(
            &clip,
            &library,
            "Pattern",
            crop::Asked {
                area,
                part: None,
                muted: no_mic,
                over: false,
            },
            &Stop::default(),
            |done| heard.push(done),
        )
        .unwrap();
        println!("cropped as a new clip in {:?}", began.elapsed());
        assert_ne!(copy, clip);
        assert!(heard.last().is_some_and(|done| *done > 0.9));
        let holds = mp4::streams(&copy).unwrap();
        assert_eq!(holds.size, Some((640, 360)));
        assert_eq!(holds.sounds, 3);
        let about = mp4::about(&copy);
        assert!(about.cropped && !about.trimmed && !about.compressed);
        assert_eq!(about.muted, no_mic);
        assert!(about.duration.unwrap().abs_diff(Duration::from_secs(8)) < SLACK);
        // The same sounds, with the one that leaves the microphone out first: other players
        // play that one.
        assert_eq!(
            mp4::sounds(&copy),
            Some(vec![tracks::PC, tracks::PC | tracks::MIC, tracks::MIC])
        );

        // Over itself, cut down to 2 s to 6 s too.
        let over = crop::save(
            &clip,
            &library,
            "Pattern",
            crop::Asked {
                area,
                part: Some((Duration::from_secs(2), Duration::from_secs(6))),
                muted: Muted::default(),
                over: true,
            },
            &Stop::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(over, clip);
        assert_eq!(mp4::streams(&clip).unwrap().size, Some((640, 360)));
        let about = mp4::about(&clip);
        assert!(about.cropped && about.trimmed && !about.muted.any());
        // The cut starts on the keyframe at or before 2 s: this pattern's come every 60
        // frames, a frame in seven missing, so 1.17 s apart.
        let runs = about.duration.unwrap();
        assert!(runs >= Duration::from_secs(4) && runs < Duration::from_millis(5300));
        assert_eq!(fs::metadata(&clip).unwrap().modified().unwrap(), then);
        // Nothing left beside it but the two clips.
        let left: Vec<_> = fs::read_dir(clip.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        if kept.is_none() {
            fs::remove_dir_all(&folder).unwrap();
        }
    }

    /// Compresses a pattern with each encoder, then as a new clip, then over itself, and
    /// checks what is kept each time:
    /// `cargo test -p echo-viewer compresses_a_pattern -- --ignored --nocapture`.
    /// With `ECHO_TEST_FOLDER=<empty folder>` everything written is left there, to be
    /// measured with ffprobe. ⚠️ Leaves the patterns in the Recycle Bin, and loads the
    /// processor and the graphics card for a few seconds.
    #[test]
    #[ignore = "needs ffmpeg, and leaves test patterns in the Recycle Bin"]
    fn compresses_a_pattern_and_keeps_what_the_clip_carried() {
        use echo_core::library::ClipTime;
        use echo_core::mp4::Bookmark;

        let program = program().expect("ffmpeg on the PATH");
        let kept = std::env::var_os("ECHO_TEST_FOLDER").map(PathBuf::from);
        let folder = kept.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!("echo-compress-test-{}", std::process::id()))
        });
        let library = Library::new(&folder);
        let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let marks = [Bookmark {
            start: Duration::from_secs(2),
            pressed: Duration::from_secs(5),
        }];
        for (kind, second) in [(Picture::H265, 1), (Picture::H264, 2)] {
            let at = ClipTime {
                year: 2026,
                month: 1,
                day: 2,
                hour: 3,
                minute: 4,
                second,
            };
            let clip = library.clip_path("Pattern", &at);
            fs::create_dir_all(clip.parent().unwrap()).unwrap();
            pattern(&program, kind, &clip);
            tracks::play_first_sound_track_only(&clip).unwrap();
            mp4::mark_trimmed(&clip).unwrap();
            mp4::mark_bookmarks(&clip, &marks).unwrap();
            let no_mic = Muted {
                mic: true,
                ..Muted::default()
            };
            mp4::mark_muted(&clip, no_mic).unwrap();
            fs::File::options()
                .write(true)
                .open(&clip)
                .and_then(|file| file.set_modified(then))
                .unwrap();
            let holds = mp4::streams(&clip).unwrap();
            let length = mp4::duration(&clip).unwrap();
            let was = fs::metadata(&clip).unwrap().len();
            assert_eq!(holds.sounds, 3);
            assert_eq!(holds.picture.and_then(picture), Some(kind));

            // Each encoder by itself, at each quality: smaller the lower the quality. One
            // for a card this PC does not have fails at once, writing nothing, which is
            // what hands over to the next; the processor's and one card's have to work.
            let mut cards = 0;
            'encoders: for with in ENCODERS {
                let mut sizes = Vec::new();
                for quality in QUALITIES {
                    let into = folder.join(format!("{kind:?}-{with:?}-{quality:?}.mp4"));
                    let mut heard = Vec::new();
                    let began = std::time::Instant::now();
                    let ran = run(
                        &program,
                        &arguments(
                            &clip,
                            &[],
                            &into,
                            kind,
                            with,
                            level(kind, with, quality),
                            ceiling(kind, holds.level, rate(was, length)),
                        ),
                        length,
                        &Stop::default(),
                        &mut |step| heard.push(step.done),
                    );
                    match ran {
                        Err(Failed::Problem(problem)) if with.on_the_card() => {
                            println!(
                                "{kind:?} {with:?}: not on this PC, failed in {:.2} s: {problem}",
                                began.elapsed().as_secs_f64()
                            );
                            assert!(began.elapsed() < Duration::from_secs(10));
                            // ffmpeg leaves the file it opened empty; the next encoder
                            // writes over it.
                            let left = fs::metadata(&into).map_or(0, |file| file.len());
                            assert_eq!(left, 0, "{with:?} wrote into {}", into.display());
                            let _ = fs::remove_file(&into);
                            continue 'encoders;
                        }
                        ran => ran.unwrap_or_else(|e| panic!("{kind:?} {with:?} {quality:?}: {e}")),
                    }
                    let is = checked(&into, holds, length, was).unwrap();
                    assert!(heard.is_sorted(), "{heard:?}");
                    assert!(heard.last().is_some_and(|&last| last > 0.9), "{heard:?}");
                    sizes.push(is);
                }
                println!("{kind:?} {with:?}: {was} bytes to {sizes:?}");
                assert!(sizes.is_sorted_by(|a, b| a >= b), "{sizes:?}");
                cards += usize::from(with.on_the_card());
            }
            assert!(cards > 0, "no graphics card's encoder worked");

            // As a new clip: the pattern stays, and the copy carries what it carried.
            let asked = Asked {
                quality: Quality::Same,
                replace: false,
                muted: None,
            };
            let copy =
                compress(&clip, "Pattern", &library, asked, &Stop::default(), |_| {}).unwrap();
            assert_ne!(copy.clip, clip);
            assert_eq!(copy.clip.parent(), clip.parent());
            assert_eq!(copy.was, was);
            assert_eq!(copy.is, fs::metadata(&copy.clip).unwrap().len());
            assert!(copy.is < was);
            let said = mp4::about(&copy.clip);
            assert!(said.compressed && said.trimmed);
            assert_eq!(said.muted, no_mic);
            assert_eq!(mp4::bookmarks(&copy.clip), marks);
            // The level is not compared: a pattern runs far above the one it names.
            let written = mp4::streams(&copy.clip).unwrap();
            assert_eq!(
                (written.picture, written.sounds),
                (holds.picture, holds.sounds)
            );
            assert!(!copy.clip.with_extension("mp4.partial").exists());
            assert!(!mp4::about(&clip).compressed);
            assert_eq!(fs::metadata(&clip).unwrap().len(), was);

            // Stopped before it starts, nothing is written and the pattern stays.
            let stop = Stop::default();
            stop.stop();
            let over = Asked {
                quality: Quality::Smaller,
                replace: true,
                muted: Some(Muted {
                    game: true,
                    ..Muted::default()
                }),
            };
            assert_eq!(
                compress(&clip, "Pattern", &library, over, &stop, |_| {}),
                Err(Failed::Stopped)
            );
            assert!(!clip.with_extension("mp4.partial").exists());
            assert_eq!(fs::metadata(&clip).unwrap().len(), was);

            // Over itself: its name and its date, muted as it was asked to be.
            let done =
                compress(&clip, "Pattern", &library, over, &Stop::default(), |_| {}).unwrap();
            assert_eq!(done.clip, clip);
            assert!(done.is < was);
            let details = fs::metadata(&clip).unwrap();
            // With where its original is in the Recycle Bin added since.
            assert!((done.is..done.is + 1024).contains(&details.len()));
            assert_eq!(details.modified().unwrap(), then);
            let said = mp4::about(&clip);
            assert!(said.compressed && said.trimmed);
            assert_eq!((said.muted.game, said.muted.mic), (true, false));
            assert_eq!(mp4::bookmarks(&clip), marks);
            assert!(!clip.with_extension("mp4.partial").exists());
            println!(
                "{kind:?}: a copy of {} bytes, and over itself {} bytes",
                copy.is, done.is
            );
        }
        if kept.is_none() {
            fs::remove_dir_all(&folder).unwrap();
        }
    }

    /// The scores ffmpeg's `libvmaf` gave each frame it looked at, lowest first, from the
    /// note it writes: 100 is a frame that cannot be told from the clip's own.
    fn scores(note: &str) -> Vec<f64> {
        let mut scores: Vec<f64> = note
            .split("\"vmaf\":")
            .skip(1)
            .filter_map(|after| {
                let after = after.trim_start();
                let ends = after
                    .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                    .unwrap_or(after.len());
                after[..ends].parse().ok()
            })
            .collect();
        scores.sort_by(f64::total_cmp);
        scores
    }

    #[test]
    fn a_frames_score_is_read_from_the_note_and_the_summary_is_not() {
        let note = r#"{"frames": [
            {"frameNum": 0, "metrics": {"integer_motion": 0.0, "vmaf": 97.5}},
            {"frameNum": 3, "metrics": {"vmaf": 91.25}}],
            "pooled_metrics": {"vmaf": {"min": 91.25, "mean": 94.375}}}"#;
        assert_eq!(scores(note), [91.25, 97.5]);
        assert!(scores("{}").is_empty());
    }

    /// Says what the box would reckon a real clip comes to at each quality, as a share of
    /// its size, and how long the reckoning takes. Numbers only; nothing of the clip is
    /// kept. `ECHO_TEST_CLIP=<a clip>`, then
    /// `cargo test -p echo-viewer reckons_what_a_real_clip -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ffmpeg and a real clip"]
    fn reckons_what_a_real_clip_would_come_to() {
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        let was = fs::metadata(&clip).unwrap().len();
        for quality in QUALITIES {
            let began = std::time::Instant::now();
            let reckoned = estimate(&clip, quality, &Stop::default()).expect("an estimate");
            println!(
                "{quality:?}: {:.3} of the size, reckoned in {:.1} s",
                reckoned as f64 / was as f64,
                began.elapsed().as_secs_f64()
            );
        }
        // Stopped, nothing is reckoned and nothing is left behind.
        let stopped = Stop::default();
        stopped.stop();
        assert_eq!(estimate(&clip, Quality::Same, &stopped), None);
    }

    /// Measures what each level keeps of a real clip and what it costs, to choose `level`
    /// from. The clip is only ever measured: nothing of it is shown or played, and what
    /// is written of it is deleted as soon as it is scored.
    /// `ECHO_TEST_CLIP=<a clip>`, `ECHO_TEST_FOLDER=<a scratch folder>`, then
    /// `cargo test -p echo-viewer measures_the_levels -- --ignored --nocapture`.
    /// ⚠️ Loads the processor and the graphics card for minutes: not during a game. It
    /// needs an ffmpeg that has `libvmaf`.
    #[test]
    #[ignore = "needs ffmpeg with libvmaf and a real clip, and takes minutes"]
    fn measures_the_levels_on_a_real_clip() {
        let program = program().expect("ffmpeg on the PATH");
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        let folder = PathBuf::from(std::env::var_os("ECHO_TEST_FOLDER").expect("ECHO_TEST_FOLDER"));
        fs::create_dir_all(&folder).unwrap();
        let holds = mp4::streams(&clip).expect("a clip");
        let kind = holds.picture.and_then(picture).expect("H.264 or H.265");
        let length = mp4::duration(&clip).unwrap();
        let was = fs::metadata(&clip).unwrap().len();
        let ceiling = ceiling(kind, holds.level, rate(was, length));
        println!(
            "{kind:?} {:?}, {:.1} s, {was} bytes, {} kbit/s, a ceiling of {ceiling}",
            holds.level,
            length.as_secs_f64(),
            rate(was, length)
        );
        // Frame for frame against the clip, both counted from their first frame. The
        // note is named without its folder: a filter cannot be told `C:`.
        let score = |made: &Path| {
            let scored = Command::new(&program)
                .current_dir(&folder)
                .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-i"])
                .arg(made)
                .arg("-i")
                .arg(&clip)
                .args([
                    "-lavfi",
                    "[0:v]setpts=PTS-STARTPTS[made];[1:v]setpts=PTS-STARTPTS[clip];\
                     [made][clip]libvmaf=n_threads=12:n_subsample=3:log_fmt=json:\
                     log_path=scores.json",
                    "-an",
                    "-f",
                    "null",
                    "-",
                ])
                .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
                .status()
                .unwrap();
            assert!(scored.success(), "ffmpeg did not score {}", made.display());
            let note = folder.join("scores.json");
            let scores = scores(&fs::read_to_string(&note).unwrap());
            fs::remove_file(&note).unwrap();
            assert!(!scores.is_empty(), "no frame was scored");
            let mean = scores.iter().sum::<f64>() / scores.len() as f64;
            format!(
                "vmaf mean {mean:.2}, lowest 5% {:.2}, lowest 1% {:.2}, lowest {:.2}, {} frames",
                scores[scores.len() / 20],
                scores[scores.len() / 100],
                scores[0],
                scores.len()
            )
        };
        // The top of the scale: a picture is not given 100 even against itself.
        println!("the clip against itself: {}", score(&clip));
        let sweeps: [(Encoder, &[&str]); 2] = [
            (Encoder::Nvidia, &["22", "24", "26", "28", "30", "33"]),
            (Encoder::Processor, &["18", "20", "22", "24", "26", "29"]),
        ];
        for (with, levels) in sweeps {
            for level in levels {
                let into = folder.join("measured.mp4");
                let began = std::time::Instant::now();
                run(
                    &program,
                    &arguments(&clip, &[], &into, kind, with, level, ceiling),
                    length,
                    &Stop::default(),
                    &mut |_| {},
                )
                .unwrap_or_else(|e| panic!("{with:?} {level}: {e}"));
                let took = began.elapsed();
                let is = fs::metadata(&into).unwrap().len();
                let said = mp4::streams(&into).and_then(|made| made.level);
                // What the box would have reckoned beforehand, beside what it came to.
                let reckoned = sample(
                    &program,
                    &clip,
                    kind,
                    with,
                    level,
                    ceiling,
                    length,
                    &Stop::default(),
                )
                .unwrap()
                    + holds.sound_bytes;
                println!(
                    "{with:?} {level}: {:.3} of the size (reckoned {:.3}), {:.0} s, {}, {said:?}",
                    is as f64 / was as f64,
                    reckoned as f64 / was as f64,
                    took.as_secs_f64(),
                    score(&into)
                );
                fs::remove_file(&into).unwrap();
            }
        }
    }
}
