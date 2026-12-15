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
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use echo_core::mp4::{self, Streams};
use echo_core::tracks::{self, Lead};

use crate::compress::{self, Stop};
use crate::trim::Problem;

/// Room left on the drive after a clip is written again: the recorder may be writing too.
const ROOM_LEFT: u64 = 2 * 1024 * 1024 * 1024;
/// The largest clip written again as the window closes, which waits for it. A larger one
/// is left for the next time the viewer opens.
const CLOSING_LIMIT: u64 = 1024 * 1024 * 1024;
/// How many times a file just written is tried while something has it open, and how far
/// apart.
const TRIES: u32 = 10;
const WAIT: Duration = Duration::from_millis(50);
/// Windows' error for a file something else holds open.
const SHARING_VIOLATION: i32 = 32;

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
}

/// Has the first sound track of `clip` hold what is heard of it with its mutes. Off the
/// window's thread: a clip that needs a track it has not got is read and written whole.
pub fn settle(clip: &Path) -> Result<Settled, Problem> {
    if held_open(clip) {
        return Ok(Settled::Held);
    }
    match tracks::lead(clip) {
        Ok(Lead::First) => Ok(Settled::Done),
        Ok(Lead::Unknown) => Ok(Settled::Never),
        Ok(Lead::Missing(sounds)) => add_first(clip, &sounds),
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
    if fs::metadata(clip).is_ok_and(|file| file.len() <= CLOSING_LIMIT) {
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

/// What of a clip must be as it was for what was made of it to take its place.
fn state(clip: &Path) -> Option<(u64, std::time::SystemTime, u8, Option<Vec<u8>>)> {
    let file = fs::metadata(clip).ok()?;
    let muted = mp4::about(clip).muted.byte();
    Some((file.len(), file.modified().ok()?, muted, mp4::sounds(clip)))
}

/// Writes `clip` again with one more sound track before its others: `sounds` of them
/// together, or silence for none.
fn add_first(clip: &Path, sounds: &[usize]) -> Result<Settled, Problem> {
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
        &Stop::default(),
        &mut |_| {},
    )
    .map_err(|e| e.to_string().into())
    .and_then(|()| finish(clip, &partial, holds, &held, sounds, length))
    .and_then(|()| {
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

    /// Mutes a real clip, for its first sound track to be measured (never listened to):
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
