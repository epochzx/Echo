//! Has a clip with sounds muted play without them everywhere, not only here. Other
//! players, and the sites clips are sent to, play a file's first sound track, so that is
//! made the one holding exactly what is left (`echo_core::tracks::lead`), in place and in
//! a moment. A clip with no such track (one sound muted of three) is written again with
//! one more: the sounds left, mixed from the tracks that hold each alone, or silence. Its
//! picture and its other tracks are copied as they are, and nothing takes the clip's place
//! until what was written has been checked.
//!
//! ⚠️ What is muted stays in the file, on a track of its own, so that it can be heard
//! again here. A player that lets its user pick the sound track can still play it.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use echo_core::mp4::{self, Muted, Streams};
use echo_core::tracks::{self, Lead};

use crate::compress::{self, Stop};
use crate::sharing::{self, SHARING_VIOLATION};
use crate::trim::Problem;
use crate::work;

/// Room left on the drive after a clip is written again: the recorder may be writing too.
const ROOM_LEFT: u64 = 2 * 1024 * 1024 * 1024;
/// The largest clip written again as the window closes, which waits for it, or while it
/// plays, off the same drive. A larger one is left for once the player has let go of it,
/// or for the next time the viewer opens.
const PROMPT_LIMIT: u64 = 1024 * 1024 * 1024;
/// How long after a mute a clip being played is written again for it, so that a sound
/// muted straight after another is written with it.
const SETTLES: Duration = Duration::from_millis(400);
/// How many times a file just written is tried while something has it open, and how far
/// apart.
const TRIES: u32 = 10;
const WAIT: Duration = Duration::from_millis(50);

/// What came of it, when nothing went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// Other players play what is heard here.
    Done,
    /// Something has the clip open, or changed it meanwhile: it is as it was, to be tried
    /// again.
    Held,
    /// It cannot be: the clip does not say what its sound tracks hold.
    Never,
    /// Not while it plays: it is for once the player has let go of it.
    Later,
}

/// A clip open in the player, kept from being deleted, moved or replaced by anything but
/// a mute of its own. Let go of when dropped, and by [`Kept::let_go`].
#[derive(Clone)]
pub struct Kept(Arc<Mutex<Option<File>>>);

impl Kept {
    pub fn new(clip: &Path) -> io::Result<Self> {
        Ok(Self(Arc::new(Mutex::new(Some(sharing::keep(clip)?)))))
    }

    /// Lets go of the file, once a change being made to it at this moment is.
    pub fn let_go(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Leave to write what is muted into a clip while it plays, until it is taken back:
/// something else is to read or write the clip, or another sound was muted.
#[derive(Clone)]
pub struct Leave {
    kept: Kept,
    stop: Stop,
}

impl Leave {
    pub fn new(kept: &Kept) -> Self {
        Self {
            kept: kept.clone(),
            stop: Stop::default(),
        }
    }

    /// Nothing is changed in the clip under this from here on. Waits out a change being
    /// made at this moment, which is a few milliseconds' work.
    pub fn take_back(&self) {
        self.stop.stop();
        drop(self.kept.0.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn taken_back(&self) -> bool {
        self.stop.asked()
    }

    /// Makes one change to the clip, or none if leave was taken back.
    fn change<T>(&self, change: impl FnOnce(&mut Option<File>) -> T) -> Option<T> {
        let _work = work::begin();
        let mut kept = self.kept.0.lock().unwrap_or_else(|e| e.into_inner());
        (!self.taken_back() && kept.is_some()).then(|| change(&mut kept))
    }
}

/// Writes into a clip being played which of its sounds are muted, and has other players
/// play it without them, as [`settle`] does. The player goes on playing it as it opened
/// it, whatever its tracks' places in the file are from here on. Off the window's thread.
pub fn settle_played(clip: &Path, muted: Muted, leave: &Leave) -> Result<Settled, Problem> {
    let led = leave.change(|_| {
        mp4::mark_muted(clip, muted)?;
        tracks::lead_while_played(clip)
    });
    let sounds = match led {
        None => return Ok(Settled::Later),
        Some(Ok(Lead::First)) => return Ok(Settled::Done),
        Some(Ok(Lead::Unknown)) => return Ok(Settled::Never),
        Some(Ok(Lead::Missing(sounds))) => sounds,
        Some(Err(e)) if e.raw_os_error() == Some(SHARING_VIOLATION) => return Ok(Settled::Held),
        Some(Err(e)) => return Err(e.into()),
    };
    if fs::metadata(clip)?.len() > PROMPT_LIMIT {
        return Ok(Settled::Later);
    }
    std::thread::sleep(SETTLES);
    if leave.taken_back() {
        return Ok(Settled::Later);
    }
    match add_first(clip, &sounds, Some(leave)) {
        Err(_) if leave.taken_back() => Ok(Settled::Later),
        added => added,
    }
}

/// Has the first sound track of `clip` hold what is heard of it with its mutes. Off the
/// window's thread: a clip that needs a track it has not got is read and written whole.
pub fn settle(clip: &Path) -> Result<Settled, Problem> {
    if held_open(clip) {
        return Ok(Settled::Held);
    }
    // Only what is changed in the clip itself is not to be cut off. Writing it again leaves
    // the clip as it is until what was written takes its place, in one step, and is begun
    // anew if it never did.
    let led = {
        let _work = work::begin();
        tracks::lead(clip)
    };
    match led {
        Ok(Lead::First) => Ok(Settled::Done),
        Ok(Lead::Unknown) => Ok(Settled::Never),
        Ok(Lead::Missing(sounds)) => add_first(clip, &sounds, None),
        Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => Ok(Settled::Held),
        Err(e) => Err(e.into()),
    }
}

/// As [`settle`], of a file just written that nothing else knows of yet. It is whole and
/// plays either way, so a failure is said and is not a failure of whatever wrote it.
pub fn settle_made(made: &Path) {
    if !mp4::about(made).out_of_place {
        return;
    }
    // A virus scanner, say, may have a file just written open for a moment.
    for _ in 0..TRIES {
        match settle(made) {
            Ok(Settled::Held) => std::thread::sleep(WAIT),
            Ok(_) => return,
            Err(e) => {
                eprintln!("other players play what is muted in the clip: {e}");
                return;
            }
        }
    }
    eprintln!("other players play what is muted in the clip: something has it open");
}

/// As [`settle_made`], of a clip let go of as the window closes, unless it is so large
/// that the window's going would wait on it.
pub fn settle_on_closing(clip: &Path) {
    if fs::metadata(clip).is_ok_and(|file| file.len() <= PROMPT_LIMIT) {
        settle_made(clip);
    }
}

/// Whether something has the file open.
fn held_open(file: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    // Opened sharing nothing, which Windows refuses while any other has it open.
    fs::File::options()
        .read(true)
        .share_mode(0)
        .open(file)
        .is_err_and(|e| e.raw_os_error() == Some(SHARING_VIOLATION))
}

/// What of a clip must be as it was for what was made of it to take its place: its
/// length, its date, what is muted in it and what its tracks hold.
type State = (u64, std::time::SystemTime, u8, Option<Vec<u8>>);

fn state(clip: &Path) -> Option<State> {
    let file = fs::metadata(clip).ok()?;
    let muted = mp4::about(clip).muted.byte();
    Some((file.len(), file.modified().ok()?, muted, mp4::sounds(clip)))
}

/// Writes `clip` again with one more sound track before its others: `sounds` of them
/// together, or silence for none. `played` is the leave to, of a clip the player has open.
fn add_first(clip: &Path, sounds: &[usize], played: Option<&Leave>) -> Result<Settled, Problem> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let program = compress::program().ok_or("ffmpeg, which mixes the sounds, was not found")?;
    let before = state(clip).ok_or("the clip could not be read")?;
    let holds = mp4::streams(clip).ok_or("the clip does not say what it holds")?;
    let held = tracks::held(holds.sounds, mp4::sounds(clip))
        .ok_or("the clip does not say what its sound tracks hold")?;
    let length = mp4::duration(clip).ok_or("the clip does not say how long it runs")?;
    if let Some(drive) = clip.parent().and_then(echo_core::library::drive)
        && drive.free < before.0 + ROOM_LEFT
    {
        return Err("there is not enough room on the drive to write the clip again".into());
    }

    let number = COUNT.fetch_add(1, Ordering::Relaxed);
    let partial = clip.with_extension(format!("{number}.sound.partial"));
    let made = compress::run(
        &program,
        &arguments(clip, &partial, &holds, sounds, length),
        length,
        &played.map_or_else(Stop::default, |leave| leave.stop.clone()),
        &mut |_| {},
    )
    .map_err(|e| e.to_string().into())
    .and_then(|()| finish(clip, &partial, holds, &held, sounds, length))
    .and_then(|()| {
        if let Some(leave) = played {
            return swap_played(clip, &partial, &before, leave);
        }
        // Opened, muted otherwise or written over while this was made: it is not of the
        // clip as it now is.
        if held_open(clip) || state(clip).as_ref() != Some(&before) {
            return Ok(Settled::Held);
        }
        fs::File::options()
            .write(true)
            .open(&partial)?
            .set_modified(before.1)?;
        match fs::rename(&partial, clip) {
            Ok(()) => Ok(Settled::Done),
            // Opened in the last moment.
            Err(_) if held_open(clip) => Ok(Settled::Held),
            Err(e) => Err(e.into()),
        }
    });
    if !matches!(made, Ok(Settled::Done)) {
        let _ = fs::remove_file(&partial);
    }
    made
}

/// Puts what was written in the place of a clip being played, which the player goes on
/// reading as it was, and keeps the new file as it kept the old. Not if the clip is no
/// longer as it was `before`, or something else has it open in a way that does not allow
/// it: that is then for once the player has let go.
fn swap_played(
    clip: &Path,
    made: &Path,
    before: &State,
    leave: &Leave,
) -> Result<Settled, Problem> {
    File::options()
        .write(true)
        .open(made)?
        .set_modified(before.1)?;
    let swapped = leave.change(|kept| {
        if state(clip).as_ref() != Some(before) {
            return false;
        }
        *kept = None;
        let swapped = fs::rename(made, clip).is_ok();
        *kept = sharing::keep(clip).ok();
        swapped
    });
    Ok(if swapped == Some(true) {
        Settled::Done
    } else {
        Settled::Later
    })
}

/// Checks what was written is the clip with one more sound track, and gives it what the
/// clip's file says of it.
fn finish(
    clip: &Path,
    made: &Path,
    holds: Streams,
    held: &[u8],
    sounds: &[usize],
    length: Duration,
) -> Result<(), Problem> {
    let more = Streams {
        sounds: holds.sounds + 1,
        ..holds
    };
    compress::whole(made, more, length).map_err(|e| e.to_string())?;
    let written = mp4::streams(made).ok_or("what was written is not a clip")?;
    // Every frame was copied, so they come to the same to the byte.
    if written.picture_bytes != holds.picture_bytes || written.sound_bytes <= holds.sound_bytes {
        return Err("what was written does not hold all of the clip".into());
    }
    compress::carry_marks(clip, made, None, false);
    if let Some(original) = mp4::original(clip) {
        mp4::mark_original(made, &original)?;
    }
    let first = sounds.iter().fold(0, |all, sound| all | held[*sound]);
    let held: Vec<u8> = std::iter::once(first).chain(held.iter().copied()).collect();
    mp4::mark_sounds(made, &held)?;
    tracks::play_first(made)?;
    Ok(())
}

/// What ffmpeg is told.
fn arguments(
    clip: &Path,
    into: &Path,
    holds: &Streams,
    sounds: &[usize],
    length: Duration,
) -> Vec<OsString> {
    let filter = if sounds.is_empty() {
        format!(
            "anullsrc=r=48000:cl=stereo,atrim=duration={:.3}[first]",
            length.as_secs_f64()
        )
    } else {
        let inputs: String = sounds
            .iter()
            .map(|sound| format!("[0:a:{sound}]"))
            .collect();
        // `normalize=0`: summed as they are, not each turned down by how many there are,
        // which is how the player plays them together.
        format!(
            "{inputs}amix=inputs={}:normalize=0:duration=longest[first]",
            sounds.len()
        )
    };
    let mut all: Vec<OsString> = [
        "-hide_banner",
        "-nostdin",
        "-y",
        "-loglevel",
        "error",
        "-nostats",
        "-progress",
        "pipe:1",
        // A clip's sound starts a few milliseconds in, which Windows' writer says in a way
        // ffmpeg drops when it copies a track, each coming out that early. Going by when
        // a frame is shown alone keeps it; no frame of a clip's is decoded out of turn.
        "-fflags",
        "+igndts",
        "-i",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    all.push(clip.into());
    all.push("-filter_complex".into());
    all.push(filter.into());
    all.extend(
        [
            "-map",
            "0:v:0",
            "-map",
            "[first]",
            "-map",
            "0:a",
            "-c",
            "copy",
            "-c:a:0",
            "aac",
            "-b:a:0",
            "192k",
            "-ar:a:0",
            "48000",
            "-ac:a:0",
            "2",
            // Counted finely enough to say to the sample where each track starts.
            "-movie_timescale",
            "48000",
        ]
        .iter()
        .map(OsString::from),
    );
    if holds.picture == Some(*b"hvc1") {
        // ffmpeg's own name for H.265 is one Windows' and Apple's players do not know.
        all.extend(["-tag:v", "hvc1"].iter().map(OsString::from));
    }
    all.extend(["-f", "mp4"].iter().map(OsString::from));
    all.push(PathBuf::from(into).into());
    all
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use echo_core::mp4::{Bookmark, Muted, Original};
    use echo_core::tracks::{DISCORD, GAME, MIC, PC};

    use super::*;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn ffmpeg() -> Command {
        let mut program = Command::new(compress::program().expect("ffmpeg"));
        program
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .creation_flags(CREATE_NO_WINDOW);
        program
    }

    /// A clip of 4 s whose sounds are a tone each (PC 400 Hz, the game 600, the microphone
    /// 800, Discord 1000) in the tracks `held`, marked as the recorder marks one.
    fn pattern(into: &Path, held: &[u8], codec: &[&str]) {
        let tone = |sound: u8| match sound {
            PC => 400,
            GAME => 600,
            MIC => 800,
            _ => 1000,
        };
        let mut made = ffmpeg();
        made.args(["-f", "lavfi", "-i", "testsrc2=s=640x360:r=60:d=4"]);
        for track in held {
            let tones: Vec<String> = [PC, GAME, MIC, DISCORD]
                .into_iter()
                .filter(|sound| track & sound != 0)
                .map(|sound| format!("0.1*sin(2*PI*{}*t)", tone(sound)))
                .collect();
            let all = tones.join("+");
            made.args(["-f", "lavfi", "-i"])
                .arg(format!("aevalsrc={all}|{all}:s=48000:d=4"));
        }
        made.args(["-map", "0:v"]);
        for track in 1..=held.len() {
            made.args(["-map", &format!("{track}:a")]);
        }
        let made = made
            .args(codec)
            .args(["-g", "60", "-bf", "0", "-pix_fmt", "yuv420p"])
            .args(["-c:a", "aac", "-b:a", "96k", "-f", "mp4"])
            .arg(into)
            .status()
            .unwrap();
        assert!(made.success());
        tracks::settle(into);
        mp4::mark_sounds(into, held).unwrap();
    }

    /// Which sounds are in the sound track ffmpeg calls `track`, by their tones' heights.
    fn tones(file: &Path, track: &str) -> u8 {
        let made = ffmpeg()
            .arg("-i")
            .arg(file)
            .args(["-map", track, "-ac", "1", "-ar", "48000"])
            .args(["-f", "f32le", "-"])
            .output()
            .unwrap();
        let samples: Vec<f32> = made
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        assert!(samples.len() > 180_000, "{} samples", samples.len());
        let middle = &samples[48_000..96_000];
        let height = |tone: f32| {
            let step = 2. * (std::f32::consts::TAU * tone / 48_000.).cos();
            let (mut a, mut b) = (0f32, 0f32);
            for x in middle {
                (a, b) = (x + step * a - b, a);
            }
            2. * (a * a + b * b - step * a * b).max(0.).sqrt() / middle.len() as f32
        };
        [(PC, 400.), (GAME, 600.), (MIC, 800.), (DISCORD, 1000.)]
            .into_iter()
            .filter(|(_, tone)| {
                let height = height(*tone);
                // Each in at its own height, or out.
                assert!(!(0.005..0.09).contains(&height), "{tone} Hz at {height}");
                height > 0.05
            })
            .fold(0, |all, (sound, _)| all | sound)
    }

    /// The picture's frames, by their times and checksums.
    fn frames(file: &Path) -> Vec<u8> {
        ffmpeg()
            .arg("-i")
            .arg(file)
            .args(["-map", "0:v", "-f", "framemd5", "-"])
            .output()
            .unwrap()
            .stdout
    }

    /// The first sound track of a clip muted every way there is holds the sounds left and
    /// no other, for ffmpeg's pick of a track as for its first, and the clip is otherwise
    /// as it was: `cargo test -p echo-viewer plays_without -- --ignored --nocapture`.
    /// Silent: nothing is played. `ECHO_TEST_FOLDER=<empty folder>` keeps the clips.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn a_muted_clip_plays_without_what_is_muted_everywhere() {
        let kept = std::env::var_os("ECHO_TEST_FOLDER").map(PathBuf::from);
        let folder = kept
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("echo-mutes-test"));
        fs::create_dir_all(&folder).unwrap();
        let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let h264: &[&str] = &["-c:v", "libx264", "-preset", "ultrafast"];
        let h265: &[&str] = &[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-x265-params",
            "log-level=error",
            "-tag:v",
            "hvc1",
        ];
        for (name, sounds, codec) in [
            ("four", PC | MIC | DISCORD, h265),
            ("five", PC | GAME | MIC | DISCORD, h264),
            ("three", PC | MIC, h264),
        ] {
            let clip = folder.join(format!("{name}.mp4"));
            pattern(&clip, &tracks::layout(sounds), codec);
            let bookmark = Bookmark {
                start: Duration::from_secs(1),
                pressed: Duration::from_secs(2),
            };
            let original = Original {
                deleted: 7,
                size: 8,
                record: PathBuf::from(r"D:\$Recycle.Bin\$IAB12CD.mp4"),
            };
            mp4::mark_trimmed(&clip).unwrap();
            mp4::mark_bookmarks(&clip, &[bookmark]).unwrap();
            mp4::mark_original(&clip, &original).unwrap();
            fs::File::options()
                .write(true)
                .open(&clip)
                .and_then(|file| file.set_modified(then))
                .unwrap();
            let (picture, holds) = (frames(&clip), mp4::streams(&clip).unwrap());
            // Every way of muting it, then nothing muted again.
            for byte in (0..16u8).filter(|byte| byte & !sounds == 0).chain([0]) {
                let muted = Muted::from_byte(byte);
                mp4::mark_muted(&clip, muted).unwrap();
                let wanted = tracks::wanted(sounds, muted.byte());
                assert_eq!(settle(&clip).unwrap(), Settled::Done);
                let now = mp4::sounds(&clip).unwrap();
                println!("{name}, muted {byte:04b}: left {wanted:04b}, tracks {now:?}");
                assert_eq!(now[0], wanted);
                assert_eq!(tones(&clip, "0:a:0"), wanted);
                // The other tracks hold what the clip says they do.
                for (track, holds) in now.iter().enumerate() {
                    assert_eq!(tones(&clip, &format!("0:a:{track}")), *holds);
                }
                let about = mp4::about(&clip);
                assert!(!about.out_of_place && about.trimmed && !about.compressed);
                assert_eq!(about.muted, muted);
                assert_eq!(mp4::bookmarks(&clip), [bookmark]);
                assert_eq!(mp4::original(&clip), Some(original.clone()));
                assert_eq!(fs::metadata(&clip).unwrap().modified().unwrap(), then);
                let written = mp4::streams(&clip).unwrap();
                assert_eq!(written.picture, holds.picture);
                assert_eq!(written.picture_bytes, holds.picture_bytes);
                assert_eq!(frames(&clip), picture);
            }
        }
        let left: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.ends_with(".partial"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        if kept.is_none() {
            fs::remove_dir_all(&folder).unwrap();
        }
    }

    /// Mutes a real clip, for its first sound track to be measured:
    /// `ECHO_TEST_CLIP=<a copy of a clip> ECHO_TEST_MUTED=<the bits, 6 for the microphone
    /// and Discord> cargo test -p echo-viewer mutes_a_real -- --ignored --nocapture`.
    /// ⚠️ The file is written to: give it a copy.
    #[test]
    #[ignore = "writes into the clip named by ECHO_TEST_CLIP"]
    fn mutes_a_real_clip_everywhere() {
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        let muted = std::env::var("ECHO_TEST_MUTED").expect("ECHO_TEST_MUTED");
        mp4::mark_muted(&clip, Muted::from_byte(muted.parse().unwrap())).unwrap();
        let (before, began) = (mp4::sounds(&clip), std::time::Instant::now());
        assert_eq!(settle(&clip).unwrap(), Settled::Done);
        println!(
            "{before:?} to {:?} in {:?}",
            mp4::sounds(&clip),
            began.elapsed()
        );
        assert!(!mp4::about(&clip).out_of_place);
    }

    /// A clip playing in Windows' engine, with the pictures along its bar being made, is
    /// written each mute as it is made, and plays on. Nothing shows and nothing is heard:
    /// `cargo test -p echo-viewer written_as_it_plays -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn a_mute_is_written_as_it_plays() {
        use std::time::Instant;

        use futures::channel::mpsc;
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;

        use crate::video::{Happened, Video};

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let folder = std::env::temp_dir().join("echo-mutes-played");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("clip.mp4");
        let h264 = ["-c:v", "libx264", "-preset", "ultrafast"];
        pattern(&clip, &tracks::layout(PC | MIC | DISCORD), &h264);
        let date = fs::metadata(&clip).unwrap().modified().unwrap();

        let kept = Kept::new(&clip).unwrap();
        let (events, mut happened) = mpsc::unbounded();
        let video = Video::open(HWND_MESSAGE, &clip, true, 0., events).unwrap();
        let since = Instant::now();
        loop {
            match happened.try_recv() {
                Ok(Happened::Ready) => break,
                Ok(Happened::Failed) => panic!("the engine cannot play it"),
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
            assert!(since.elapsed() < Duration::from_secs(10), "never ready");
        }
        let stills = crate::thumbnails::Stills::open(&clip, (192, 108)).unwrap();
        video.play();

        let mut last = 0.;
        for muted in [
            MIC | DISCORD,
            MIC,
            0,
            DISCORD,
            PC | MIC | DISCORD,
            MIC,
            PC,
            0,
        ] {
            let began = Instant::now();
            let settled = settle_played(&clip, Muted::from_byte(muted), &Leave::new(&kept));
            let took = began.elapsed();
            assert_eq!(settled.unwrap(), Settled::Done, "{muted:03b}");
            let left = tones(&clip, "0:a:0");
            println!("muted {muted:03b} in {took:?}: others play {left:03b}");
            assert_eq!(left, (PC | MIC | DISCORD) & !muted);
            let about = mp4::about(&clip);
            assert_eq!(about.muted.byte(), muted);
            assert!(!about.out_of_place);
            assert_eq!(fs::metadata(&clip).unwrap().modified().unwrap(), date);
            // Still kept, and still playing as it was opened.
            assert!(fs::remove_file(&clip).is_err());
            if video.position() > 2.5 {
                video.seek(0.);
                std::thread::sleep(Duration::from_millis(300));
                last = 0.;
            }
            std::thread::sleep(Duration::from_millis(200));
            let now = video.position();
            assert!(now > last, "stuck at {now}");
            last = now;
            assert_eq!(video.tracks().len(), 5);
            stills.at(Duration::from_secs(2)).unwrap();
        }

        // One taken back changes nothing more, though it was under way.
        let fresh = folder.join("fresh.mp4");
        pattern(&fresh, &tracks::layout(PC | MIC | DISCORD), &h264);
        let kept_fresh = Kept::new(&fresh).unwrap();
        let leave = Leave::new(&kept_fresh);
        let (path, given) = (fresh.clone(), leave.clone());
        let under_way = std::thread::spawn(move || {
            settle_played(&path, Muted::from_byte(MIC), &given).map_err(|e| e.to_string())
        });
        std::thread::sleep(SETTLES + Duration::from_millis(40));
        leave.take_back();
        let then = fs::read(&fresh).unwrap();
        assert_eq!(under_way.join().unwrap(), Ok(Settled::Later));
        assert_eq!(fs::read(&fresh).unwrap(), then);
        assert_eq!(
            settle_played(&fresh, Muted::from_byte(0), &leave).unwrap(),
            Settled::Later
        );
        assert_eq!(fs::read(&fresh).unwrap(), then);

        // Read by a program that shuts writers out, it waits.
        use std::os::windows::fs::OpenOptionsExt;
        let reading = File::options().read(true).share_mode(1).open(&fresh);
        let again = Leave::new(&kept_fresh);
        assert_eq!(
            settle_played(&fresh, Muted::from_byte(0), &again).unwrap(),
            Settled::Held
        );
        assert_eq!(fs::read(&fresh).unwrap(), then);
        drop(reading);
        kept_fresh.let_go();

        // Let go of, nothing has either open.
        drop(stills);
        video.close();
        kept.let_go();
        assert!(!held_open(&clip) && !held_open(&fresh));
        let left: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|file| file.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        fs::remove_dir_all(&folder).unwrap();
    }

    /// Has the clip named by `ECHO_TEST_CLIP`, a copy of one the recorder wrote, play in
    /// Windows' engine and be muted each way there is meanwhile, with no window and no
    /// sound: `cargo test -p echo-viewer real_clip_is_muted_as -- --ignored --nocapture`.
    /// Prints only times and what the file says of itself. ⚠️ It writes into the clip.
    #[test]
    #[ignore = "writes into the clip named by ECHO_TEST_CLIP"]
    fn a_real_clip_is_muted_as_it_plays() {
        use futures::channel::mpsc;
        use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
        use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;

        use crate::video::{Happened, Video};

        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let count = mp4::streams(&clip).unwrap().sounds;
        let all = tracks::sounds(&tracks::held(count, mp4::sounds(&clip)).unwrap());
        let kept = Kept::new(&clip).unwrap();
        let (events, mut happened) = mpsc::unbounded();
        let video = Video::open(HWND_MESSAGE, &clip, true, 0., events).unwrap();
        let since = std::time::Instant::now();
        while !matches!(happened.try_recv(), Ok(Happened::Ready)) {
            assert!(since.elapsed() < Duration::from_secs(10), "never ready");
            std::thread::sleep(Duration::from_millis(2));
        }
        println!("ready after {:?}, {:?}", since.elapsed(), video.length());
        let opened = video.tracks();
        for muted in [0, PC, MIC, DISCORD, MIC | DISCORD, PC | MIC | DISCORD, 0] {
            if muted & !all != 0 {
                continue;
            }
            video.seek(1.);
            video.play();
            let began = std::time::Instant::now();
            let settled = settle_played(&clip, Muted::from_byte(muted), &Leave::new(&kept));
            let took = began.elapsed();
            assert_eq!(settled.unwrap(), Settled::Done);
            let count = mp4::streams(&clip).unwrap().sounds;
            let first = tracks::held(count, mp4::sounds(&clip)).unwrap()[0];
            println!("muted {muted:03b} in {took:?}: the first track holds {first:04b}");
            assert_eq!(first, tracks::wanted(all, muted));
            std::thread::sleep(Duration::from_millis(500));
            let at = video.position();
            assert!(at > 1.2, "stuck at {at}");
            assert_eq!(video.tracks().len(), opened.len());
        }
        while let Ok(said) = happened.try_recv() {
            assert_ne!(said, Happened::Failed);
        }
        video.close();
        kept.let_go();
        assert!(!held_open(&clip));
    }

    /// A clip held open to play is left as it was, and done once it is let go of.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn a_clip_held_open_is_left_for_later() {
        let clip = std::env::temp_dir().join("echo-mutes-held.mp4");
        let h264 = ["-c:v", "libx264", "-preset", "ultrafast"];
        pattern(&clip, &tracks::layout(PC | MIC | DISCORD), &h264);
        mp4::mark_muted(&clip, Muted::from_byte(DISCORD)).unwrap();
        let before = fs::read(&clip).unwrap();
        let open = fs::File::open(&clip).unwrap();
        assert_eq!(settle(&clip).unwrap(), Settled::Held);
        assert_eq!(fs::read(&clip).unwrap(), before);
        drop(open);
        assert_eq!(settle(&clip).unwrap(), Settled::Done);
        // A cut of it, as Windows' reader and writer make one, keeps the order.
        let cut = std::env::temp_dir().join("echo-mutes-held-cut.mp4");
        crate::trim::trim(
            &clip,
            &cut,
            Duration::from_millis(0),
            Duration::from_secs(4),
        )
        .unwrap();
        assert_eq!(mp4::sounds(&cut), mp4::sounds(&clip));
        for (track, holds) in mp4::sounds(&cut).unwrap().into_iter().enumerate() {
            assert_eq!(tones(&cut, &format!("0:a:{track}")), holds);
        }
        fs::remove_file(&clip).unwrap();
        fs::remove_file(&cut).unwrap();
    }
}
