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

use replay_core::library::{ClipTime, Library};
use replay_core::mp4::{Bookmark, Muted};
use replay_core::tracks;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader, MF_E_INVALIDSTREAMNUMBER,
    MF_MT_MAJOR_TYPE, MF_SINK_WRITER_DISABLE_THROTTLING, MF_SOURCE_READER_ANY_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_TRANSCODE_CONTAINERTYPE, MF_VERSION,
    MFCreateAttributes, MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFSTARTUP_FULL, MFSampleExtension_CleanPoint, MFSampleExtension_DecodeTimestamp, MFShutdown,
    MFStartup, MFTranscodeContainerType_MPEG4,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING};

use crate::files;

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
    // The clip is whole and plays either way, so a failure here is not a failed cut.
    if let Err(e) = tracks::play_first_sound_track_only(into) {
        eprintln!("every sound track is marked to play at once: {e}");
    }
    // What the gallery shows a cut clip by.
    if let Err(e) = replay_core::mp4::mark_trimmed(into) {
        eprintln!("the clip is not marked as trimmed: {e}");
    }
    // A cut of a compressed clip is as compressed as the clip, and is not offered again.
    if replay_core::mp4::about(clip).compressed
        && let Err(e) = replay_core::mp4::mark_compressed(into)
    {
        eprintln!("the cut is not marked as compressed: {e}");
    }
    // A cut of a recording keeps the bookmarks that fall inside it.
    let bookmarks = carried(&replay_core::mp4::bookmarks(clip), cut);
    if let Err(e) = replay_core::mp4::mark_bookmarks(into, &bookmarks) {
        eprintln!("the cut does not have the recording's bookmarks: {e}");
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
/// player. The cut is whole and plays either way, so a failure here is not a failed cut.
fn mute(cut: &Path, muted: Muted) {
    if muted.any()
        && let Err(e) = replay_core::mp4::mark_muted(cut, muted)
    {
        eprintln!("the cut does not say what is muted in it: {e}");
    }
}

/// Saves the part of `clip` from `start` to `end` as a new clip of the same game, dated
/// now, with the sounds in `muted` muted in it. Returns where it is.
pub fn save_copy(
    clip: &Path,
    library: &Library,
    game: &str,
    start: Duration,
    end: Duration,
    muted: Muted,
) -> Result<PathBuf, Problem> {
    let copy = new_clip(library, game)?;
    // Written under another name and renamed when whole, so the gallery never lists half
    // a clip.
    let partial = copy.with_extension("mp4.partial");
    trim(clip, &partial, start, end)?;
    mute(&partial, muted);
    fs::rename(&partial, &copy).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;
    Ok(copy)
}

/// Where a new clip of `game` made now goes: a name no clip has, in a folder that is there.
pub(crate) fn new_clip(library: &Library, game: &str) -> std::io::Result<PathBuf> {
    let mut at = now();
    let mut clip = library.clip_path(game, &at);
    while clip.exists() {
        at.millisecond = (at.millisecond + 1) % 1000;
        clip = library.clip_path(game, &at);
    }
    if let Some(folder) = clip.parent() {
        fs::create_dir_all(folder)?;
    }
    Ok(clip)
}

/// Puts the file at `partial` in `clip`'s place: the clip as it was goes to the Recycle
/// Bin, and what replaces it has its name and the date `saved`, the clip's own. Nothing
/// must hold the clip open. If the clip cannot be put in the bin, `partial` is removed
/// and the clip stays.
pub(crate) fn take_the_place_of(
    partial: &Path,
    clip: &Path,
    saved: std::time::SystemTime,
) -> Result<(), Problem> {
    // A player that has just let go of the clip may take a moment to have done so.
    let mut binned = files::recycle(clip);
    for _ in 0..RECYCLE_TRIES {
        if binned.is_ok() {
            break;
        }
        std::thread::sleep(RECYCLE_WAIT);
        binned = files::recycle(clip);
    }
    if let Err(e) = binned {
        let _ = fs::remove_file(partial);
        return Err(format!("the clip as it was could not be put in the Recycle Bin: {e}").into());
    }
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
pub fn save_over(
    clip: &Path,
    start: Duration,
    end: Duration,
    muted: Muted,
) -> Result<Cut, Problem> {
    let saved = fs::metadata(clip)?.modified()?;
    let partial = clip.with_extension("mp4.partial");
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
        millisecond: now.millisecond() as u16,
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

        let writer = writer(into)?;
        // The reader lists a file's tracks last first, and the writer lays the sound tracks
        // down in the order they are added. Added as listed, a cut's sound came out the
        // other way round: the microphone first, which is then the one that plays. So
        // they are added in the file's order.
        let mut outputs = vec![0; tracks.len()];
        for (track, kind) in tracks.iter().enumerate().rev() {
            let output = writer.AddStream(kind)?;
            // Input type equal to the stream type means "already encoded, copy it".
            writer.SetInputMediaType(output, kind, None)?;
            outputs[track] = output;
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
                // frames (seen on the sound of a clip that was itself a cut).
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

/// A writer of MP4 at `path`, whatever the path ends in.
unsafe fn writer(path: &Path) -> windows::core::Result<IMFSinkWriter> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.expect("MFCreateAttributes succeeded without attributes");
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        // Throttling paces writes for live capture; these frames already exist.
        attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)
    }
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
/// land on the keyframe itself (one file gave the frame ahead of it first), so the frames
/// up to `start` are looked through. With no keyframe that early, the first one after.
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
    /// `REPLAY_TEST_CLIP=<clip of 4 s or more> REPLAY_TEST_FOLDER=<empty folder>
    /// cargo test -p replay-viewer saves_a_cut -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a clip, and leaves a copy of it in the Recycle Bin"]
    fn saves_a_cut_as_a_copy_and_over_the_clip() {
        use std::time::SystemTime;

        let clip = PathBuf::from(std::env::var_os("REPLAY_TEST_CLIP").expect("REPLAY_TEST_CLIP"));
        let folder =
            PathBuf::from(std::env::var_os("REPLAY_TEST_FOLDER").expect("REPLAY_TEST_FOLDER"));
        let library = Library::new(&folder);
        let mine = library
            .clips_dir("Test Game")
            .join("ReplayTestGame20260101000000000.mp4");
        fs::create_dir_all(mine.parent().unwrap()).unwrap();
        fs::copy(&clip, &mine).unwrap();
        // As a recording has them: one before the part cut out, one inside it.
        let bookmark = |start, pressed| Bookmark {
            start: Duration::from_millis(start),
            pressed: Duration::from_millis(pressed),
        };
        let recorded = [bookmark(500, 900), bookmark(2000, 2500)];
        replay_core::mp4::mark_bookmarks(&mine, &recorded).unwrap();
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::options()
            .write(true)
            .open(&mine)
            .unwrap()
            .set_modified(then)
            .unwrap();
        let whole = replay_core::mp4::duration(&mine).expect("the clip's length");
        let (from, to) = (Duration::from_millis(1400), Duration::from_millis(3200));
        let near = |length: Duration, wanted: f64| (length.as_secs_f64() - wanted).abs() < 0.1;

        // A copy: a new clip of the same game, and the clip itself as it was.
        let copy = save_copy(&mine, &library, "Test Game", from, to, Muted::default()).unwrap();
        assert_ne!(copy, mine);
        assert_eq!(copy.parent(), mine.parent());
        let copied = replay_core::mp4::duration(&copy).expect("the copy's length");
        assert!(near(copied, 2.2), "the copy runs {copied:?}");
        assert_eq!(replay_core::mp4::duration(&mine), Some(whole));
        // The copy says it was cut down; the clip it was cut from does not.
        assert!(replay_core::mp4::about(&copy).trimmed);
        assert!(!replay_core::mp4::about(&mine).trimmed);
        assert!(!replay_core::mp4::about(&copy).muted.any());
        // The copy starts on the keyframe at 1 s, and has the bookmark that is inside it.
        assert_eq!(replay_core::mp4::bookmarks(&copy), [bookmark(1000, 1500)]);
        assert_eq!(replay_core::mp4::bookmarks(&mine), recorded);

        // Over the clip: the same name and date, the cut inside, nothing left beside it,
        // and muted as it was in the player.
        let no_mic = Muted {
            game: false,
            mic: true,
        };
        let cut = save_over(&mine, from, to, no_mic).unwrap();
        assert_eq!(replay_core::mp4::about(&mine).muted, no_mic);
        assert_eq!(cut.start, Duration::from_secs(1));
        assert!(near(cut.length, 2.2), "the cut runs {:?}", cut.length);
        assert!(!mine.with_extension("mp4.partial").exists());
        assert_eq!(fs::metadata(&mine).unwrap().modified().unwrap(), then);
        let length = replay_core::mp4::duration(&mine).expect("the cut's length");
        assert!(near(length, 2.2), "the clip now runs {length:?}");
        assert!(replay_core::mp4::about(&mine).trimmed);
        assert_eq!(replay_core::mp4::bookmarks(&mine), [bookmark(1000, 1500)]);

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
        let shorter = replay_core::mp4::about(&again);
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

    /// Cuts a real clip so the result can be measured (never watched):
    /// `REPLAY_TEST_CLIP=<clip> REPLAY_TEST_CUT=<new file> REPLAY_TEST_FROM=<seconds>
    /// REPLAY_TEST_TO=<seconds> cargo test -p replay-viewer cuts_a_clip -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a clip"]
    fn cuts_a_clip() {
        let seconds = |name: &str| {
            Duration::from_secs_f64(std::env::var(name).expect(name).parse().expect(name))
        };
        let clip = PathBuf::from(std::env::var_os("REPLAY_TEST_CLIP").expect("REPLAY_TEST_CLIP"));
        let into = PathBuf::from(std::env::var_os("REPLAY_TEST_CUT").expect("REPLAY_TEST_CUT"));
        let cut = trim(
            &clip,
            &into,
            seconds("REPLAY_TEST_FROM"),
            seconds("REPLAY_TEST_TO"),
        )
        .unwrap();
        println!(
            "cut from {:.3} s, {:.3} s long",
            cut.start.as_secs_f64(),
            cut.length.as_secs_f64()
        );
    }
}
