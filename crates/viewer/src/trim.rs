//! Cuts a clip down to part of itself. The frames between the two ends are copied as they
//! are, the picture and every sound track: nothing is decoded or encoded again, so it takes
//! a moment and loses no quality.
//!
//! A picture can only start on a keyframe, so the cut starts on the keyframe at or before
//! the start asked for: up to a second early, never late. The end is to the frame.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use echo_core::library::{ClipTime, Library, claim, complete, unfinished};
use echo_core::mp4::{Bookmark, Muted};
use echo_core::tracks;
use echo_core::writer::{add_copied, mp4_writer};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSourceReader, MF_E_INVALIDSTREAMNUMBER, MF_MT_MAJOR_TYPE,
    MF_SOURCE_READER_ANY_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_VERSION, MFCreateSourceReaderFromURL, MFMediaType_Video, MFSTARTUP_FULL,
    MFSampleExtension_CleanPoint, MFSampleExtension_DecodeTimestamp, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING};

use crate::{files, mutes, original, work};

pub type Problem = Box<dyn Error + Send + Sync>;

/// Media Foundation counts time in tenths of a microsecond.
const TICKS_A_SECOND: u128 = 10_000_000;
/// Frames looked through for the keyframe a cut starts on. A keyframe comes every second
/// in our clips; this allows for one every minute at 60 fps.
const PATIENCE: usize = 3600;
/// How many more times, and how far apart, a clip still held open is sent to the bin.
const RECYCLE_TRIES: usize = 5;
const RECYCLE_WAIT: Duration = Duration::from_millis(100);

/// What a cut came out as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    /// Where in the clip it really starts: the keyframe at or before the start asked for.
    pub start: Duration,
    pub length: Duration,
}

/// Writes the part of `clip` from `start` to `end` to a new file at `into`.
pub fn trim(clip: &Path, into: &Path, start: Duration, end: Duration) -> Result<Cut, Problem> {
    if end <= start {
        return Err("the end is not after the start".into());
    }
    let cut = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let cut = copy(clip, into, ticks(start), ticks(end));
        let _ = MFShutdown();
        cut
    };
    let cut = cut.inspect_err(|_| {
        let _ = fs::remove_file(into);
    })?;
    tracks::settle(into);
    // What the gallery shows a cut clip by.
    if let Err(e) = echo_core::mp4::mark_trimmed(into) {
        eprintln!("the clip is not marked as trimmed: {e}");
    }
    // A cut of a compressed clip is as compressed as the clip, and is not offered again;
    // a cut of a cropped one is as cropped.
    let about = echo_core::mp4::about(clip);
    if about.compressed
        && let Err(e) = echo_core::mp4::mark_compressed(into)
    {
        eprintln!("the cut is not marked as compressed: {e}");
    }
    if about.cropped
        && let Err(e) = echo_core::mp4::mark_cropped(into)
    {
        eprintln!("the cut is not marked as cropped: {e}");
    }
    // A cut of a recording keeps the bookmarks that fall inside it.
    let bookmarks = carried(&echo_core::mp4::bookmarks(clip), cut);
    if let Err(e) = echo_core::mp4::mark_bookmarks(into, &bookmarks) {
        eprintln!("the cut does not have the recording's bookmarks: {e}");
    }
    // Every sound track is copied, in the clip's order.
    if let Some(held) = echo_core::mp4::sounds(clip)
        && let Err(e) = echo_core::mp4::mark_sounds(into, &held)
    {
        eprintln!("the cut does not say what its sound tracks hold: {e}");
    }
    Ok(cut)
}

/// The bookmarks of a recording that are still in a cut of it, placed where they are in
/// the cut. One is in the cut if the clip it marks starts there.
fn carried(bookmarks: &[Bookmark], cut: Cut) -> Vec<Bookmark> {
    bookmarks
        .iter()
        .filter(|bookmark| bookmark.start >= cut.start && bookmark.start < cut.start + cut.length)
        .map(|bookmark| Bookmark {
            start: bookmark.start - cut.start,
            pressed: bookmark.pressed.saturating_sub(cut.start),
        })
        .collect()
}

/// Has a cut say which of its sounds are muted, as the clip it was cut from is in the
/// player, and play without them elsewhere too. The cut is whole and plays either way, so
/// a failure here is not a failed cut.
fn mute(cut: &Path, muted: Muted) {
    if muted.any()
        && let Err(e) = echo_core::mp4::mark_muted(cut, muted)
    {
        eprintln!("the cut does not say what is muted in it: {e}");
    }
    mutes::settle_made(cut);
}

/// What is asked of a save that cuts a clip down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    /// The part of the clip kept.
    pub start: Duration,
    pub end: Duration,
    /// What the cut says is muted: as the clip is in the player.
    pub muted: Muted,
    /// It takes the clip's place, as Save does; otherwise it is a new clip, as Save copy.
    pub over: bool,
}

/// Cuts `clip`, one of `game`'s, down as `asked`. Returns where the cut is. Nothing must
/// hold the clip open if it is to be replaced.
pub fn save(clip: &Path, library: &Library, game: &str, asked: Asked) -> Result<PathBuf, Problem> {
    let Asked {
        start,
        end,
        muted,
        over,
    } = asked;
    if over {
        save_over(clip, start, end, muted).map(|_| clip.to_owned())
    } else {
        save_copy(clip, library, game, start, end, muted)
    }
}

/// Saves the part of `clip` from `start` to `end` as a new clip of the same game, dated
/// now, with the sounds in `muted` muted in it. Returns where it is.
fn save_copy(
    clip: &Path,
    library: &Library,
    game: &str,
    start: Duration,
    end: Duration,
    muted: Muted,
) -> Result<PathBuf, Problem> {
    let _work = work::begin();
    let copy = NewClip::claim(library, game)?;
    let partial = copy.partial();
    trim(clip, &partial, start, end)?;
    mute(&partial, muted);
    Ok(copy.place()?)
}

/// A new clip being made. Its name is its own from the start (`library::claim`), whatever
/// the recorder saves meanwhile, and it is written under another and renamed when whole,
/// so the gallery never lists half a clip. Dropped before it has been placed, what was
/// written of it is deleted.
pub(crate) struct NewClip {
    clip: PathBuf,
    placed: bool,
}

impl NewClip {
    /// Holds a name for a clip of `game` made now, in a folder that is there.
    pub fn claim(library: &Library, game: &str) -> std::io::Result<Self> {
        Ok(Self {
            clip: claim(&library.clip_path(game, &now()))?,
            placed: false,
        })
    }

    /// Where it goes, unless something else is there by the time it is whole.
    pub fn path(&self) -> &Path {
        &self.clip
    }

    /// Where it is written until then.
    pub fn partial(&self) -> PathBuf {
        unfinished(&self.clip)
    }

    /// Gives the clip, whole now, its name, never over another. Returns where it is.
    pub fn place(mut self) -> std::io::Result<PathBuf> {
        let clip = complete(&self.clip)?;
        self.placed = true;
        Ok(clip)
    }
}

impl Drop for NewClip {
    fn drop(&mut self) {
        if !self.placed {
            let _ = fs::remove_file(self.partial());
        }
    }
}

/// Sends `clip` to the Recycle Bin, trying again a few times: a player that has just let
/// go of it may take a moment to have done so.
pub(crate) fn recycle_when_let_go(clip: &Path) -> std::io::Result<()> {
    let mut binned = files::recycle(clip);
    for _ in 0..RECYCLE_TRIES {
        if binned.is_ok() {
            break;
        }
        std::thread::sleep(RECYCLE_WAIT);
        binned = files::recycle(clip);
    }
    binned
}

/// Puts the file at `partial` in `clip`'s place: the clip as it was goes to the Recycle
/// Bin, and what replaces it has its name and the date `saved`, the clip's own, and says
/// where the clip as it was recorded is (`original::remember`). Nothing must hold the
/// clip open. If the clip cannot be put in the bin, `partial` is removed and the clip
/// stays.
pub(crate) fn take_the_place_of(
    partial: &Path,
    clip: &Path,
    saved: std::time::SystemTime,
) -> Result<(), Problem> {
    // Read before the clip goes: an edit of an edit keeps the first one's original.
    let kept = original::of(clip);
    let size = fs::metadata(clip).map(|file| file.len()).unwrap_or(0);
    if let Err(e) = recycle_when_let_go(clip) {
        let _ = fs::remove_file(partial);
        return Err(format!("the clip as it was could not be put in the Recycle Bin: {e}").into());
    }
    original::remember(clip, kept, size, partial);
    fs::rename(partial, clip).map_err(|e| {
        format!(
            "the clip as it was is in the Recycle Bin, and what was to replace it is at {} \
             but could not be given its name: {e}",
            partial.display()
        )
    })?;
    // Its place in the gallery is by when it was clipped, not when it was written again.
    let _ = fs::File::options()
        .write(true)
        .open(clip)
        .and_then(|file| file.set_modified(saved));
    Ok(())
}

/// Cuts `clip` itself down to the part from `start` to `end`. The clip as it was goes to
/// the Recycle Bin, and the cut keeps its name and its date, with the sounds in `muted`
/// muted in it. Nothing must hold the clip open.
fn save_over(clip: &Path, start: Duration, end: Duration, muted: Muted) -> Result<Cut, Problem> {
    let _work = work::begin();
    let saved = fs::metadata(clip)?.modified()?;
    let partial = unfinished(clip);
    let cut = trim(clip, &partial, start, end)?;
    mute(&partial, muted);
    take_the_place_of(&partial, clip, saved)?;
    Ok(cut)
}

fn now() -> ClipTime {
    let now = jiff::Zoned::now();
    ClipTime {
        year: now.year() as u16,
        month: now.month() as u16,
        day: now.day() as u16,
        hour: now.hour() as u16,
        minute: now.minute() as u16,
        second: now.second() as u16,
    }
}

pub(crate) fn ticks(time: Duration) -> i64 {
    (time.as_nanos() / 100) as i64
}

pub(crate) fn time(ticks: i64) -> Duration {
    Duration::from_nanos((ticks.max(0) as u128 * 1_000_000_000 / TICKS_A_SECOND) as u64)
}

unsafe fn copy(clip: &Path, into: &Path, start: i64, end: i64) -> Result<Cut, Problem> {
    unsafe {
        let reader: IMFSourceReader =
            MFCreateSourceReaderFromURL(&HSTRING::from(clip.as_os_str()), None)?;
        // Every track as it is in the file: asking for a track's own type back means
        // "hand over the compressed frames".
        let mut tracks: Vec<IMFMediaType> = Vec::new();
        loop {
            match reader.GetNativeMediaType(tracks.len() as u32, 0) {
                Ok(kind) => tracks.push(kind),
                Err(e) if e.code() == MF_E_INVALIDSTREAMNUMBER => break,
                Err(e) => return Err(e.into()),
            }
        }
        let picture = tracks
            .iter()
            .position(|kind| kind.GetGUID(&MF_MT_MAJOR_TYPE) == Ok(MFMediaType_Video))
            .ok_or("the clip has no picture")?;
        for (track, kind) in tracks.iter().enumerate() {
            reader.SetStreamSelection(track as u32, true)?;
            reader.SetCurrentMediaType(track as u32, None, kind)?;
        }

        // A seek lands the picture on or near the keyframe before the time asked for, and
        // the sound at the time itself. Seeking again to that keyframe's own time starts
        // them together.
        seek(&reader, start)?;
        let from = keyframe_before(&reader, picture as u32, start)?;
        seek(&reader, from)?;

        let writer = mp4_writer(into)?;
        // The reader lists a file's tracks last first, and the writer lays the sound tracks
        // down in the order they are added. Added as listed, a cut's sound would come out
        // the other way round: the microphone first, which would then be the one that
        // plays. So they are added in the file's order.
        let mut outputs = vec![0; tracks.len()];
        for (track, kind) in tracks.iter().enumerate().rev() {
            outputs[track] = add_copied(&writer, kind)?;
        }
        writer.BeginWriting()?;

        let mut over = vec![false; tracks.len()];
        let mut length = 0;
        // The picture starts on the keyframe and not before: a frame ahead of it could
        // not be decoded.
        let mut started = false;
        while over.iter().any(|over| !over) {
            let (mut track, mut flags, mut at) = (0, 0, 0);
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(
                MF_SOURCE_READER_ANY_STREAM.0 as u32,
                0,
                Some(&mut track),
                Some(&mut flags),
                Some(&mut at),
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err("the clip could not be read".into());
            }
            let track = track as usize;
            let Some(done) = over.get_mut(track) else {
                continue;
            };
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 || at >= end {
                *done = true;
            }
            // A frame of sound that began before the keyframe is left out.
            if let Some(sample) = sample
                && !*done
                && at >= from
            {
                if track == picture && !started {
                    if !keyframe(&sample).unwrap_or(true) {
                        continue;
                    }
                    started = true;
                }
                sample.SetSampleTime(at - from)?;
                // A frame can carry a second time, when it is to be decoded. Left counting
                // from the old start, it has the writer put down a track longer than its
                // frames.
                if let Ok(decoded) = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
                    let decoded = (decoded as i64 - from).max(0);
                    sample.SetUINT64(&MFSampleExtension_DecodeTimestamp, decoded as u64)?;
                }
                writer.WriteSample(outputs[track], &sample)?;
                if track == picture {
                    length = length.max(at - from + sample.GetSampleDuration().unwrap_or(0));
                }
            }
        }
        writer.Finalize()?;
        Ok(Cut {
            start: time(from),
            length: time(length),
        })
    }
}

/// Writes sound track `sound` of `clip` (counted from 0 in the file's order) alone to an
/// audio file at `into`, from `start` to `end`, or to the clip's end. Its frames are copied
/// as they are, so it takes a moment and loses nothing. Written under another name and
/// renamed when whole, over any file there.
pub fn save_sound(
    clip: &Path,
    into: &Path,
    sound: usize,
    start: Duration,
    end: Option<Duration>,
) -> Result<Duration, Problem> {
    let partial = PathBuf::from(format!("{}.partial", into.display()));
    let length = unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let length = copy_sound(clip, &partial, sound, ticks(start), end.map(ticks));
        let _ = MFShutdown();
        length
    };
    let length = length.inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;
    fs::rename(&partial, into).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;
    Ok(time(length))
}

/// Writes sound tracks `sounds` of `clip` (counted as [`save_sound`] counts them) together
/// to an audio file at `into`, from `start` to `end`, or to the clip's end: one is copied
/// as [`save_sound`] copies it, and more are mixed, each as loud as it is alone, as the
/// player plays them together. Mixing compresses the sound again, with ffmpeg. Written
/// under another name and renamed when whole, over any file there.
pub fn save_sounds(
    clip: &Path,
    into: &Path,
    sounds: &[usize],
    start: Duration,
    end: Option<Duration>,
) -> Result<Duration, Problem> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;

    let _work = work::begin();
    let [first, ..] = sounds else {
        return Err("there is no sound to save".into());
    };
    if sounds.len() == 1 {
        return save_sound(clip, into, *first, start, end);
    }
    let program =
        crate::compress::program().ok_or("ffmpeg, which mixes the sounds, was not found")?;
    let partial = PathBuf::from(format!("{}.partial", into.display()));
    let inputs: String = sounds
        .iter()
        .map(|sound| format!("[0:a:{sound}]"))
        .collect();
    // `normalize=0`: summed as they are, not each turned down by how many there are.
    let filter = format!(
        "{inputs}amix=inputs={}:normalize=0:duration=longest[mixed]",
        sounds.len()
    );
    let mut made = Command::new(program);
    made.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    if !start.is_zero() {
        made.arg("-ss").arg(format!("{:.3}", start.as_secs_f64()));
    }
    made.arg("-i").arg(clip);
    if let Some(end) = end {
        made.arg("-t")
            .arg(format!("{:.3}", end.saturating_sub(start).as_secs_f64()));
    }
    let done = made
        .args(["-filter_complex", &filter, "-map", "[mixed]"])
        .args(["-c:a", "aac", "-b:a", "192k", "-f", "ipod"])
        .arg(&partial)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
        .output()?;
    if !done.status.success() {
        let _ = fs::remove_file(&partial);
        let said = String::from_utf8_lossy(&done.stderr);
        let said = said
            .lines()
            .last()
            .unwrap_or("ffmpeg failed")
            .trim()
            .to_owned();
        return Err(said.into());
    }
    let length = echo_core::mp4::duration(&partial);
    fs::rename(&partial, into).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;
    length.ok_or_else(|| "the audio file does not say how long it runs".into())
}

unsafe fn copy_sound(
    clip: &Path,
    into: &Path,
    sound: usize,
    start: i64,
    end: Option<i64>,
) -> Result<i64, Problem> {
    unsafe {
        let reader: IMFSourceReader =
            MFCreateSourceReaderFromURL(&HSTRING::from(clip.as_os_str()), None)?;
        let mut tracks: Vec<IMFMediaType> = Vec::new();
        loop {
            match reader.GetNativeMediaType(tracks.len() as u32, 0) {
                Ok(kind) => tracks.push(kind),
                Err(e) if e.code() == MF_E_INVALIDSTREAMNUMBER => break,
                Err(e) => return Err(e.into()),
            }
        }
        let track = sound_stream(&tracks, sound).ok_or("the clip has no such sound track")?;
        // Only the one track is read: the rest of a long recording, its picture above all,
        // is never touched.
        for index in 0..tracks.len() {
            reader.SetStreamSelection(index as u32, index == track)?;
        }
        reader.SetCurrentMediaType(track as u32, None, &tracks[track])?;
        // Sound has no keyframes: a seek lands on the time asked for.
        if start > 0 {
            seek(&reader, start)?;
        }

        let writer = mp4_writer(into)?;
        let output = add_copied(&writer, &tracks[track])?;
        writer.BeginWriting()?;
        let mut length = 0;
        loop {
            let (mut flags, mut at) = (0, 0);
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(
                track as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut at),
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err("the clip could not be read".into());
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0
                || end.is_some_and(|end| at >= end)
            {
                break;
            }
            // A frame of sound that began before the start is left out.
            let Some(sample) = sample.filter(|_| at >= start) else {
                continue;
            };
            sample.SetSampleTime(at - start)?;
            if let Ok(decoded) = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
                let decoded = (decoded as i64 - start).max(0);
                sample.SetUINT64(&MFSampleExtension_DecodeTimestamp, decoded as u64)?;
            }
            writer.WriteSample(output, &sample)?;
            length = length.max(at - start + sample.GetSampleDuration().unwrap_or(0));
        }
        if length == 0 {
            return Err("there is no sound there".into());
        }
        writer.Finalize()?;
        Ok(length)
    }
}

/// Which of the reader's streams is the clip's sound track `sound`, counted in the file's
/// order. ⚠️ The reader lists a file's tracks last first (see `copy`), so its sound
/// streams are the file's the other way round.
fn sound_stream(tracks: &[IMFMediaType], sound: usize) -> Option<usize> {
    let sounds: Vec<usize> = tracks
        .iter()
        .enumerate()
        .filter(|(_, kind)| unsafe { kind.GetGUID(&MF_MT_MAJOR_TYPE) } != Ok(MFMediaType_Video))
        .map(|(index, _)| index)
        .collect();
    in_file_order(&sounds, sound)
}

/// The `sound`th of `sounds`, the reader's sound streams, counted in the file's order.
fn in_file_order(sounds: &[usize], sound: usize) -> Option<usize> {
    sounds.iter().rev().nth(sound).copied()
}

/// Moves the reader to `at`, in ticks from the start of the clip.
pub(crate) unsafe fn seek(reader: &IMFSourceReader, at: i64) -> windows::core::Result<()> {
    // A 64-bit whole number, in the wrapping the call takes.
    let position = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_I8,
                Anonymous: PROPVARIANT_0_0_0 { hVal: at.max(0) },
                ..Default::default()
            }),
        },
    };
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &position) }
}

/// Whether a frame can be decoded with nothing before it, if the file says.
unsafe fn keyframe(sample: &IMFSample) -> Option<bool> {
    unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }
        .ok()
        .map(|clean| clean != 0)
}

/// The time of the keyframe a cut from `start` begins on: the last one at or before it,
/// read on from where a seek to `start` has just put the reader. A seek does not always
/// land on the keyframe itself (it can land on the frame ahead of it), so the frames up
/// to `start` are looked through. With no keyframe that early, the first one after.
unsafe fn keyframe_before(
    reader: &IMFSourceReader,
    picture: u32,
    start: i64,
) -> Result<i64, Problem> {
    let (mut first, mut last) = (None, None);
    for _ in 0..PATIENCE {
        let (mut flags, mut at) = (0, 0);
        let mut sample: Option<IMFSample> = None;
        unsafe {
            reader.ReadSample(
                picture,
                0,
                None,
                Some(&mut flags),
                Some(&mut at),
                Some(&mut sample),
            )?;
        }
        if let Some(sample) = sample {
            // A file that does not say is taken to have landed on one.
            if unsafe { keyframe(&sample) }.unwrap_or(first.is_none()) {
                first.get_or_insert(at);
                if at <= start {
                    last = Some(at);
                }
            }
            if at > start && first.is_some() {
                break;
            }
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
    }
    last.or(first)
        .ok_or_else(|| "there is no picture at or after the start".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_tracks_are_counted_in_the_files_order() {
        // The reader's streams 1 to 3 are the file's sound tracks last first.
        assert_eq!(in_file_order(&[1, 2, 3], 0), Some(3));
        assert_eq!(in_file_order(&[1, 2, 3], 2), Some(1));
        assert_eq!(in_file_order(&[1, 2, 3], 3), None);
    }

    /// Each sound track of a pattern whose tracks are tones of their own, saved alone, is
    /// that track and no other: the frames match the clip's own track by track. Run on the
    /// pattern, on a cut of it (written by the writer the recorder uses), and on a pattern
    /// of three tracks: `cargo test -p echo-viewer saves_each_sound_track -- --ignored
    /// --nocapture`. Silent: nothing is played.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn saves_each_sound_track_alone() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let program = crate::compress::program().expect("ffmpeg");
        let folder = std::env::temp_dir().join("echo-save-sound");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let pattern = |into: &Path, sounds: usize| {
            let mut made = Command::new(&program);
            made.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("testsrc2=s=640x360:r=60:d=8");
            for sound in 1..=sounds {
                made.args(["-f", "lavfi", "-i"]).arg(format!(
                    "sine=frequency={}:sample_rate=48000:duration=8",
                    200 * sound
                ));
            }
            made.args(["-map", "0:v"]);
            for sound in 1..=sounds {
                made.args(["-map", &format!("{sound}:a")]);
            }
            let made = made
                .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "60"])
                .args([
                    "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "96k", "-f", "mp4",
                ])
                .arg(into)
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .unwrap();
            assert!(made.success());
        };
        // The frames of one sound track, by their checksums.
        let frames = |file: &Path, sound: usize| -> Vec<String> {
            let listed = Command::new(&program)
                .args(["-hide_banner", "-loglevel", "error", "-i"])
                .arg(file)
                .args([
                    "-map",
                    &format!("0:a:{sound}"),
                    "-c",
                    "copy",
                    "-f",
                    "framecrc",
                    "-",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .unwrap();
            String::from_utf8_lossy(&listed.stdout)
                .lines()
                .filter(|line| !line.starts_with('#'))
                // The sixth field: a frame can carry more after it (the encoder's skipped
                // samples, on a track's first).
                .filter_map(|line| line.split(',').nth(5).map(|crc| crc.trim().to_owned()))
                .collect()
        };
        let each = |clip: &Path, sounds: usize| {
            for sound in 0..sounds {
                let into = folder.join(format!("sound-{sound}.m4a"));
                let length = save_sound(clip, &into, sound, Duration::ZERO, None).unwrap();
                let saved = frames(&into, 0);
                let own = frames(clip, sound);
                let next = frames(clip, (sound + 1) % sounds);
                let matching = saved.iter().filter(|crc| own.contains(crc)).count();
                let elsewhere = saved.iter().filter(|crc| next.contains(crc)).count();
                let strays: Vec<usize> = (0..saved.len())
                    .filter(|at| !own.contains(&saved[*at]))
                    .collect();
                println!(
                    "{}: track {sound}, {length:?}, {} frames of its {}, {matching} in its \
                     track, {elsewhere} in the next, not in it at {strays:?}",
                    clip.file_name().unwrap().to_string_lossy(),
                    saved.len(),
                    own.len()
                );
                assert!(saved.len() > 250 && matching == saved.len() && elsewhere == 0);
                assert_eq!(echo_core::mp4::streams(&into).map(|s| s.sounds), Some(1));
            }
        };
        let seven = folder.join("seven.mp4");
        pattern(&seven, 7);
        each(&seven, 7);
        let cut = folder.join("cut.mp4");
        trim(&seven, &cut, Duration::from_secs(1), Duration::from_secs(7)).unwrap();
        each(&cut, 7);
        let three = folder.join("three.mp4");
        pattern(&three, 3);
        each(&three, 3);
        // A part of a track: from its start to its end, and nothing of the picture.
        let part = folder.join("part.m4a");
        let length = save_sound(
            &seven,
            &part,
            6,
            Duration::from_secs(2),
            Some(Duration::from_secs(5)),
        )
        .unwrap();
        println!("2 s to 5 s of track 6: {length:?}");
        assert!((length.as_secs_f64() - 3.).abs() < 0.05);
        let streams = echo_core::mp4::streams(&part).unwrap();
        assert!(streams.picture.is_none() && streams.sounds == 1);

        // Tracks saved together are mixed, each as loud as alone and nothing else in.
        // Track n is a tone of 200 (n + 1) Hz.
        let decoded = |file: &Path| -> Vec<f32> {
            let made = Command::new(&program)
                .args(["-hide_banner", "-loglevel", "error", "-i"])
                .arg(file)
                .args([
                    "-map", "0:a:0", "-ac", "1", "-ar", "48000", "-f", "f32le", "-",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .unwrap();
            made.stdout
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| f32::from_le_bytes(*bytes))
                .collect()
        };
        // How strong a tone is, as a sine's height (Goertzel), over the middle second.
        let height = |samples: &[f32], tone: f32| {
            let middle = &samples[samples.len() / 2 - 24_000..samples.len() / 2 + 24_000];
            let step = 2. * (std::f32::consts::TAU * tone / 48_000.).cos();
            let (mut a, mut b) = (0f32, 0f32);
            for x in middle {
                (a, b) = (x + step * a - b, a);
            }
            2. * (a * a + b * b - step * a * b).max(0.).sqrt() / middle.len() as f32
        };
        let four = folder.join("four.mp4");
        pattern(&four, 4);
        let alone = folder.join("alone.m4a");
        save_sounds(&four, &alone, &[1], Duration::ZERO, None).unwrap();
        let single = height(&decoded(&alone), 400.);
        for (tracks, part) in [
            (&[1, 2][..], None),
            (&[0, 1, 2, 3], None),
            (
                &[1, 3],
                Some((Duration::from_secs(2), Duration::from_secs(5))),
            ),
        ] {
            let mixed = folder.join("mixed.m4a");
            let (start, end) =
                part.map_or((Duration::ZERO, None), |(start, end)| (start, Some(end)));
            let length = save_sounds(&four, &mixed, tracks, start, end).unwrap();
            let samples = decoded(&mixed);
            let heights: Vec<f32> = (1..=4).map(|n| height(&samples, 200. * n as f32)).collect();
            println!("tracks {tracks:?}: {length:?}, heights {heights:?} against {single} alone");
            for (track, height) in heights.iter().enumerate() {
                if tracks.contains(&track) {
                    assert!(
                        (height / single - 1.).abs() < 0.05,
                        "track {track}: {height}"
                    );
                } else {
                    assert!(*height < single / 100., "track {track} is in: {height}");
                }
            }
            let wanted = part.map_or(8., |(start, end)| (end - start).as_secs_f64());
            assert!((length.as_secs_f64() - wanted).abs() < 0.1, "{length:?}");
            assert_eq!(echo_core::mp4::streams(&mixed).map(|s| s.sounds), Some(1));
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn times_convert_both_ways() {
        assert_eq!(ticks(Duration::from_millis(1500)), 15_000_000);
        assert_eq!(time(15_000_000), Duration::from_millis(1500));
        assert_eq!(time(-5), Duration::ZERO);
    }

    #[test]
    fn an_end_before_the_start_is_refused() {
        let nowhere = Path::new("nowhere.mp4");
        assert!(
            trim(
                nowhere,
                nowhere,
                Duration::from_secs(2),
                Duration::from_secs(2)
            )
            .is_err()
        );
    }

    #[test]
    fn a_cut_of_a_recording_keeps_the_bookmarks_inside_it() {
        let seconds = Duration::from_secs;
        let bookmark = |start, pressed| Bookmark {
            start: seconds(start),
            pressed: seconds(pressed),
        };
        let cut = Cut {
            start: seconds(60),
            length: seconds(120),
        };
        let recording = [
            bookmark(10, 40),
            // Starts before the cut and was pressed inside it: its clip does not start here.
            bookmark(45, 75),
            bookmark(60, 90),
            bookmark(170, 200),
            bookmark(180, 210),
        ];
        assert_eq!(
            carried(&recording, cut),
            [bookmark(0, 30), bookmark(110, 140)]
        );
        assert!(carried(&[], cut).is_empty());
    }

    /// Saves a cut both ways, on a copy of a clip in a folder of its own:
    /// `ECHO_TEST_CLIP=<clip of 4 s or more> ECHO_TEST_FOLDER=<empty folder>
    /// cargo test -p echo-viewer saves_a_cut -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a clip, and leaves a copy of it in the Recycle Bin"]
    fn saves_a_cut_as_a_copy_and_over_the_clip() {
        use std::time::SystemTime;

        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        let folder = PathBuf::from(std::env::var_os("ECHO_TEST_FOLDER").expect("ECHO_TEST_FOLDER"));
        let library = Library::new(&folder);
        let mine = library
            .clips_dir("Test Game")
            .join("Test Game 2026-01-01 00-00-00.mp4");
        fs::create_dir_all(mine.parent().unwrap()).unwrap();
        fs::copy(&clip, &mine).unwrap();
        // As a recording has them: one before the part cut out, one inside it.
        let bookmark = |start, pressed| Bookmark {
            start: Duration::from_millis(start),
            pressed: Duration::from_millis(pressed),
        };
        let recorded = [bookmark(500, 900), bookmark(2000, 2500)];
        echo_core::mp4::mark_bookmarks(&mine, &recorded).unwrap();
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::options()
            .write(true)
            .open(&mine)
            .unwrap()
            .set_modified(then)
            .unwrap();
        let whole = echo_core::mp4::duration(&mine).expect("the clip's length");
        let (from, to) = (Duration::from_millis(1400), Duration::from_millis(3200));
        let near = |length: Duration, wanted: f64| (length.as_secs_f64() - wanted).abs() < 0.1;

        // A copy: a new clip of the same game, and the clip itself as it was.
        let copy = save_copy(&mine, &library, "Test Game", from, to, Muted::default()).unwrap();
        assert_ne!(copy, mine);
        assert_eq!(copy.parent(), mine.parent());
        let copied = echo_core::mp4::duration(&copy).expect("the copy's length");
        assert!(near(copied, 2.2), "the copy runs {copied:?}");
        assert_eq!(echo_core::mp4::duration(&mine), Some(whole));
        // The copy says it was cut down; the clip it was cut from does not.
        assert!(echo_core::mp4::about(&copy).trimmed);
        assert!(!echo_core::mp4::about(&mine).trimmed);
        assert!(!echo_core::mp4::about(&copy).muted.any());
        // The copy starts on the keyframe at 1 s, and has the bookmark that is inside it.
        assert_eq!(echo_core::mp4::bookmarks(&copy), [bookmark(1000, 1500)]);
        assert_eq!(echo_core::mp4::bookmarks(&mine), recorded);

        // Over the clip: the same name and date, the cut inside, nothing left beside it,
        // and muted as it was in the player.
        let no_mic = Muted {
            mic: true,
            ..Muted::default()
        };
        let cut = save_over(&mine, from, to, no_mic).unwrap();
        assert_eq!(echo_core::mp4::about(&mine).muted, no_mic);
        assert_eq!(cut.start, Duration::from_secs(1));
        assert!(near(cut.length, 2.2), "the cut runs {:?}", cut.length);
        assert!(!mine.with_extension("mp4.partial").exists());
        assert_eq!(fs::metadata(&mine).unwrap().modified().unwrap(), then);
        let length = echo_core::mp4::duration(&mine).expect("the cut's length");
        assert!(near(length, 2.2), "the clip now runs {length:?}");
        assert!(echo_core::mp4::about(&mine).trimmed);
        assert_eq!(echo_core::mp4::bookmarks(&mine), [bookmark(1000, 1500)]);

        // A cut of a cut: Windows reads a clip that carries the mark, and the new one
        // carries it once.
        let again = save_copy(
            &mine,
            &library,
            "Test Game",
            Duration::ZERO,
            Duration::from_secs(1),
            no_mic,
        )
        .unwrap();
        let shorter = echo_core::mp4::about(&again);
        assert!(shorter.trimmed);
        assert_eq!(shorter.muted, no_mic);
        assert!(
            near(shorter.duration.expect("its length"), 1.),
            "{shorter:?}"
        );
        println!(
            "{whole:?} cut to {length:?}; copy {} runs {copied:?}",
            copy.file_name().unwrap().to_string_lossy()
        );
    }

    /// Cuts a real clip so the result can be measured:
    /// `ECHO_TEST_CLIP=<clip> ECHO_TEST_CUT=<new file> ECHO_TEST_FROM=<seconds>
    /// ECHO_TEST_TO=<seconds> cargo test -p echo-viewer cuts_a_clip -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a clip"]
    fn cuts_a_clip() {
        let seconds = |name: &str| {
            Duration::from_secs_f64(std::env::var(name).expect(name).parse().expect(name))
        };
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        let into = PathBuf::from(std::env::var_os("ECHO_TEST_CUT").expect("ECHO_TEST_CUT"));
        let cut = trim(
            &clip,
            &into,
            seconds("ECHO_TEST_FROM"),
            seconds("ECHO_TEST_TO"),
        )
        .unwrap();
        println!(
            "cut from {:.3} s, {:.3} s long",
            cut.start.as_secs_f64(),
            cut.length.as_secs_f64()
        );
    }
}
