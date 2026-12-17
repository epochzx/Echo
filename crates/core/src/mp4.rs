//! What a clip's file says about the clip, read from the MP4's own boxes without decoding
//! anything: how long it runs, whether it was cut down from a longer one or cropped, which of its
//! sounds the viewer plays it without, and, for a session recorded whole, its bookmarks.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::tracks::{DISCORD, GAME, MIC, PC, boxes, sounds as sounds_of, wanted};

/// The largest `moov` box read into memory. A clip's is a few hundred kilobytes.
const MOOV_LIMIT: u64 = 64 * 1024 * 1024;

/// How much of a movie header is read: as far as the length in its newer, longer layout.
const MOVIE_HEADER: usize = 32;

/// The name of our own box, which says the clip was cut down. A `uuid` box is the kind a
/// program adds for itself, named by sixteen bytes of its choosing; every reader steps over
/// one it does not know.
const TRIMMED: [u8; 16] = [
    0xb2, 0xa4, 0xc6, 0x4a, 0x7f, 0x7e, 0x4f, 0x8b, 0xb7, 0x1b, 0x3e, 0xcd, 0x67, 0xec, 0x90, 0x7d,
];

/// The name of our other box, which says which of the clip's sounds are muted, and whether
/// a clip holding both all PC audio and the game's own sound plays game only. One byte
/// follows the name: the sounds' bits (`tracks::PC` and the rest) together.
const MUTED: [u8; 16] = [
    0x5d, 0x1e, 0x93, 0xa7, 0x0c, 0x42, 0x4b, 0xd6, 0x9a, 0x38, 0xe1, 0x74, 0x2f, 0xb0, 0x6c, 0x15,
];

/// The name of our fifth box, which says what each of the clip's sound tracks holds. A
/// byte follows the name for each, in the file's order: its sounds' bits together.
const SOUNDS: [u8; 16] = [
    0xa9, 0x43, 0x0e, 0x7c, 0xd1, 0x26, 0x4f, 0x95, 0x8c, 0x5a, 0x12, 0xbe, 0x60, 0xf7, 0x3d, 0x48,
];
/// The most of that box that is read.
const SOUNDS_LIMIT: u64 = 64;

/// The name of our third box, which lists the bookmarks in a session recorded whole. Eight
/// bytes follow the name for each: where the clip starts and when the clip key was
/// pressed, each in milliseconds from the start of the file.
const BOOKMARKS: [u8; 16] = [
    0x8e, 0x21, 0xd4, 0x0b, 0x65, 0x9c, 0x47, 0x3a, 0xa1, 0x5f, 0x0d, 0xc8, 0x72, 0xe6, 0x39, 0xb4,
];
/// The most of that box that is read: over a hundred thousand bookmarks.
const BOOKMARKS_LIMIT: u64 = 1024 * 1024;

/// The name of our fourth box, which says the viewer has compressed the clip's picture
/// again. Every such pass loses a little, so a clip is given one.
const COMPRESSED: [u8; 16] = [
    0x3c, 0x97, 0x1a, 0xe5, 0x48, 0xd2, 0x4e, 0x06, 0x8b, 0x74, 0xf0, 0x29, 0xa6, 0x5d, 0xc1, 0x83,
];

/// The name of our sixth box, which says the viewer has cropped the clip's picture: it
/// is a part of the picture the clip was recorded with.
const CROPPED: [u8; 16] = [
    0x71, 0x0f, 0xb8, 0x2d, 0x93, 0x5e, 0x4a, 0xc4, 0xa6, 0x17, 0x5b, 0xe2, 0x0c, 0x88, 0xd9, 0x36,
];

/// The name of our seventh box, which says where the clip as it was recorded went when
/// the viewer saved an edit over it: an item of the Recycle Bin. Windows' own deletion
/// time of it and its size follow the name, eight bytes each, then the path of the bin's
/// record of it (its `$I` file) in UTF-16.
const ORIGINAL: [u8; 16] = [
    0x4f, 0xd3, 0x62, 0x1b, 0xa8, 0x37, 0x4c, 0x59, 0x9e, 0x05, 0xc6, 0x7a, 0x21, 0xfb, 0x84, 0xe0,
];
/// The most of that box that is read: a path far longer than Windows allows.
const ORIGINAL_LIMIT: u64 = 16 * 1024;

/// Where the clip as it was recorded is: an item of the Recycle Bin, put there when an
/// edit was saved over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Original {
    /// When it was put in the bin, as Windows counts time (a `FILETIME`).
    pub deleted: u64,
    /// How many bytes it is.
    pub size: u64,
    /// The bin's record of it: the `$I` file beside the `$R` file that is the clip.
    pub record: PathBuf,
}

/// A moment in a session recorded whole at which the clip key was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bookmark {
    /// Where the clip that press saved starts in the recording.
    pub start: Duration,
    /// When the key was pressed, which is where that clip ends.
    pub pressed: Duration,
}

/// Which of a clip's sounds the viewer plays it without, and whether the game's own sound
/// replaces all PC audio in a clip that holds both. Every sound track stays in the file.
/// Other players go by none of this: they play the first sound track, which is made the
/// one that holds what is heard here (`tracks::lead`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Muted {
    /// Neither all PC audio nor the game's own sound plays.
    pub game: bool,
    pub mic: bool,
    pub discord: bool,
    /// Play the game's own sound instead of all PC audio, in a clip that holds both.
    /// Ignored when `game` is true.
    pub game_only: bool,
}

impl Muted {
    pub fn from_byte(byte: u8) -> Self {
        let game = byte & PC != 0;
        Self {
            game,
            mic: byte & MIC != 0,
            discord: byte & DISCORD != 0,
            game_only: !game && byte & GAME != 0,
        }
    }

    /// The muted sounds' bits together, as `tracks` takes them.
    pub fn byte(self) -> u8 {
        u8::from(self.game) * PC
            + u8::from(self.mic) * MIC
            + u8::from(self.discord) * DISCORD
            + u8::from(!self.game && self.game_only) * GAME
    }

    /// Whether any is muted, or switched to game only.
    pub fn any(self) -> bool {
        self.byte() != 0
    }
}

/// What a clip's file says about the clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct About {
    /// How long it runs. `None` if it is not an MP4 that says so.
    pub duration: Option<Duration>,
    /// It was cut down from a longer clip: the file carries our mark.
    pub trimmed: bool,
    /// Which of its sounds are muted: the file carries that mark too.
    pub muted: Muted,
    /// The viewer has compressed its picture again: the file carries that mark as well.
    pub compressed: bool,
    /// The viewer has cropped its picture: and that one.
    pub cropped: bool,
    /// The file says where the clip as it was recorded is (`original`).
    pub original: bool,
    /// Its first sound track, which other players play, is not what the viewer plays
    /// with those sounds muted (`tracks::lead` puts that right).
    pub out_of_place: bool,
}

impl About {
    /// The viewer has changed the clip: cut it down, compressed it again or cropped it.
    pub fn edited(&self) -> bool {
        self.trimmed || self.compressed || self.cropped || self.original
    }
}

/// What a clip's file holds: how its picture is compressed and how many sounds it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Streams {
    /// The four letters the file names its picture's compression by (`hvc1`, `avc1`).
    /// `None` for a file with no picture.
    pub picture: Option<[u8; 4]>,
    /// What the file says its picture asks of a player, where it says.
    pub level: Option<Level>,
    /// The picture's width and height as the file describes it, where it says.
    pub size: Option<(u32, u32)>,
    /// How many sound tracks it has.
    pub sounds: usize,
    /// How many bytes of the file its sound tracks' frames are, all told.
    pub sound_bytes: u64,
    /// How many its picture's frames are.
    pub picture_bytes: u64,
}

/// How much a file says its picture asks of whatever plays it. A player that cannot
/// manage a level may refuse the file by this alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    /// The level as the file writes it: thirty to a whole level in H.265 (150 is 5.0),
    /// ten in H.264 (51 is 5.1).
    pub number: u8,
    /// H.265's high tier, which lets a level carry several times the rate.
    pub high_tier: bool,
}

/// What the file at `path` holds. `None` if it is not an MP4 that says so.
pub fn streams(path: &Path) -> Option<Streams> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    streams_in(&mut file, length)
}

/// What the file at `path` says about its clip. A file that cannot be read says nothing.
pub fn about(path: &Path) -> About {
    let Ok(mut file) = File::open(path) else {
        return About::default();
    };
    let Ok(details) = file.metadata() else {
        return About::default();
    };
    about_in(&mut file, details.len())
}

/// How long the clip at `path` runs. `None` if it is not an MP4 that says so.
pub fn duration(path: &Path) -> Option<Duration> {
    about(path).duration
}

/// Whether the file at `path` is an MP4 written to its end: a player finds its frames by
/// its `moov` box, which a writer adds last. An error if the file could not be read to
/// tell.
pub fn finished(path: &Path) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    finished_in(&mut file, length)
}

fn finished_in(file: &mut (impl Read + Seek), length: u64) -> io::Result<bool> {
    let mut indexed = false;
    each_box(file, length, |kind, _, _| {
        indexed |= kind == b"moov";
        Ok(())
    })?;
    Ok(indexed)
}

/// Marks the clip at `path` as cut down from a longer one. The mark is a box of our own
/// added to the end of the file, so nothing in the file moves. Marking twice adds one.
pub fn mark_trimmed(path: &Path) -> io::Result<()> {
    mark(path, &TRIMMED)
}

/// Marks the clip at `path` as compressed again by the viewer, as `mark_trimmed` marks a
/// cut: a box of our own added to the end of the file. Marking twice adds one.
pub fn mark_compressed(path: &Path) -> io::Result<()> {
    mark(path, &COMPRESSED)
}

/// Marks the clip at `path` as cropped by the viewer, as `mark_trimmed` marks a cut: a
/// box of our own added to the end of the file. Marking twice adds one.
pub fn mark_cropped(path: &Path) -> io::Result<()> {
    mark(path, &CROPPED)
}

fn mark(path: &Path, name: &[u8; 16]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    mark_in(&mut file, length, name)
}

/// Writes into the clip at `path` which of its sounds are muted. The first time it is a
/// box of our own added to the end of the file; after that one byte of that box changes.
/// A clip never muted is given no box to say so. The file keeps its date: a clip's place
/// among the others is by when it was saved.
pub fn mark_muted(path: &Path, muted: Muted) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let details = file.metadata()?;
    mute_in(&mut file, details.len(), muted)?;
    file.set_modified(details.modified()?)
}

/// The bookmarks the file at `path` holds, in the order they were made. None for a clip,
/// and for a file that cannot be read.
pub fn bookmarks(path: &Path) -> Vec<Bookmark> {
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(details) = file.metadata() else {
        return Vec::new();
    };
    bookmarks_in(&mut file, details.len())
}

/// Writes `bookmarks` into the recording at `path`, as a box of our own added to the end
/// of the file. No bookmarks adds no box. A file is given them once: of two such boxes
/// the last is the one read.
pub fn mark_bookmarks(path: &Path, bookmarks: &[Bookmark]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    bookmark_in(&mut file, length, bookmarks)
}

/// What each sound track of the clip at `path` holds, as its file says: the sounds' bits
/// (`tracks::GAME` and the rest), one byte a track. `None` for a file that does not say,
/// which `tracks::held` makes sense of.
pub fn sounds(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    sounds_in(&mut file, length)
}

/// Writes into the clip at `path` what each of its sound tracks holds, as a box of our
/// own added to the end of the file, or over the one there if it lists as many tracks. Of
/// two such boxes the last is the one read.
pub fn mark_sounds(path: &Path, held: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    sounds_mark_in(&mut file, length, held)
}

/// Where the clip at `path` as it was recorded is, if its file says.
pub fn original(path: &Path) -> Option<Original> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    original_in(&mut file, length)
}

/// Writes into the clip at `path` where the clip as it was recorded is, as a box of our
/// own added to the end of the file. A file is given it once: of two such boxes the last
/// is the one read.
pub fn mark_original(path: &Path, original: &Original) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    original_mark_in(&mut file, length, original)
}

fn original_mark_in(
    file: &mut (impl Read + Write + Seek),
    length: u64,
    original: &Original,
) -> io::Result<()> {
    let whole = each_box(file, length, |_, _, _| Ok(()))?;
    let mut said = original.deleted.to_be_bytes().to_vec();
    said.extend_from_slice(&original.size.to_be_bytes());
    said.extend(
        original
            .record
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes),
    );
    add_box(file, length, whole, &ORIGINAL, &said)
}

fn original_in(file: &mut (impl Read + Seek), length: u64) -> Option<Original> {
    let mut original = None;
    let _ = each_box(file, length, |kind, contents, file| {
        if contents <= ORIGINAL_LIMIT
            && contents >= ORIGINAL.len() as u64 + 16
            && our_box(kind, contents, file)? == Some(ORIGINAL)
        {
            let mut said = vec![0; contents as usize - ORIGINAL.len()];
            file.read_exact(&mut said)?;
            let number = |at: usize| u64::from_be_bytes(said[at..at + 8].try_into().unwrap());
            let (path, _) = said[16..].as_chunks::<2>();
            let path: Vec<u16> = path.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
            original = Some(Original {
                deleted: number(0),
                size: number(8),
                record: PathBuf::from(OsString::from_wide(&path)),
            });
        }
        Ok(())
    });
    original
}

pub(crate) fn sounds_mark_in(
    file: &mut (impl Read + Write + Seek),
    length: u64,
    held: &[u8],
) -> io::Result<()> {
    // Where in the file the last such box lists the tracks, if it lists as many.
    let mut listed_at = None;
    let whole = each_box(file, length, |kind, contents, file| {
        if our_box(kind, contents, file)? == Some(SOUNDS) {
            let same = contents == (SOUNDS.len() + held.len()) as u64;
            listed_at = same.then_some(file.stream_position()?);
        }
        Ok(())
    })?;
    match listed_at {
        Some(at) => {
            file.seek(SeekFrom::Start(at))?;
            file.write_all(held)
        }
        None => add_box(file, length, whole, &SOUNDS, held),
    }
}

pub(crate) fn sounds_in(file: &mut (impl Read + Seek), length: u64) -> Option<Vec<u8>> {
    let mut held = None;
    let _ = each_box(file, length, |kind, contents, file| {
        if contents <= SOUNDS_LIMIT && our_box(kind, contents, file)? == Some(SOUNDS) {
            let mut listed = vec![0; contents as usize - SOUNDS.len()];
            file.read_exact(&mut listed)?;
            held = Some(listed);
        }
        Ok(())
    });
    held
}

fn bookmarks_in(file: &mut (impl Read + Seek), length: u64) -> Vec<Bookmark> {
    let mut bookmarks = Vec::new();
    // A file that stops making sense part of the way through keeps what it said until then.
    let _ = each_box(file, length, |kind, contents, file| {
        if contents <= BOOKMARKS_LIMIT && our_box(kind, contents, file)? == Some(BOOKMARKS) {
            let mut listed = vec![0; contents as usize - BOOKMARKS.len()];
            file.read_exact(&mut listed)?;
            let moment =
                |bytes: [u8; 4]| Duration::from_millis(u64::from(u32::from_be_bytes(bytes)));
            bookmarks = listed
                .as_chunks::<8>()
                .0
                .iter()
                .map(|&[a, b, c, d, e, f, g, h]| Bookmark {
                    start: moment([a, b, c, d]),
                    pressed: moment([e, f, g, h]),
                })
                .collect();
        }
        Ok(())
    });
    bookmarks
}

fn bookmark_in(
    file: &mut (impl Read + Write + Seek),
    length: u64,
    bookmarks: &[Bookmark],
) -> io::Result<()> {
    let whole = each_box(file, length, |_, _, _| Ok(()))?;
    if bookmarks.is_empty() {
        return Ok(());
    }
    let milliseconds = |moment: Duration| moment.as_millis().min(u128::from(u32::MAX)) as u32;
    let listed: Vec<u8> = bookmarks
        .iter()
        .flat_map(|bookmark| [bookmark.start, bookmark.pressed])
        .flat_map(|moment| milliseconds(moment).to_be_bytes())
        .collect();
    add_box(file, length, whole, &BOOKMARKS, &listed)
}

/// Adds the box of ours named `name`, which says something by being there, unless the
/// file has it already.
fn mark_in(file: &mut (impl Read + Write + Seek), length: u64, name: &[u8; 16]) -> io::Result<()> {
    let mut marked = false;
    let whole = each_box(file, length, |kind, contents, file| {
        marked |= our_box(kind, contents, file)? == Some(*name);
        Ok(())
    })?;
    if marked {
        return Ok(());
    }
    add_box(file, length, whole, name, &[])
}

pub(crate) fn streams_in(file: &mut (impl Read + Seek), length: u64) -> Option<Streams> {
    let mut streams = None;
    let _ = each_box(file, length, |kind, contents, file| {
        if kind == b"moov" && contents <= MOOV_LIMIT {
            let mut moov = vec![0; contents as usize];
            file.read_exact(&mut moov)?;
            streams = Some(streams_of(&moov));
        }
        Ok(())
    });
    streams
}

/// Works on the contents of a `moov` box: each track says what it holds, and a picture's
/// says how it is compressed.
fn streams_of(moov: &[u8]) -> Streams {
    let mut streams = Streams::default();
    for track in boxes(moov, b"trak") {
        let track = &moov[track];
        for media in boxes(track, b"mdia") {
            let media = &track[media];
            // Version and flags, four unused bytes, then what the track holds.
            let holds = boxes(media, b"hdlr")
                .next()
                .and_then(|handler| media[handler].get(8..12));
            match holds {
                Some(b"soun") => {
                    streams.sounds += 1;
                    streams.sound_bytes += frames_bytes(media).unwrap_or(0);
                }
                Some(b"vide") if streams.picture.is_none() => {
                    if let Some((named, level, size)) = compression(media) {
                        streams.picture = Some(named);
                        streams.level = level;
                        streams.size = size;
                        streams.picture_bytes = frames_bytes(media).unwrap_or(0);
                    }
                }
                _ => {}
            }
        }
    }
    streams
}

/// The name a track's frames are described under, the level they are said to be and
/// the picture's width and height, from the contents of its `mdia` box.
#[allow(clippy::type_complexity)]
fn compression(media: &[u8]) -> Option<([u8; 4], Option<Level>, Option<(u32, u32)>)> {
    let information = &media[boxes(media, b"minf").next()?];
    let table = &information[boxes(information, b"stbl").next()?];
    let described = &table[boxes(table, b"stsd").next()?];
    // Version and flags, how many descriptions, then the first one's size and its name.
    let named = described.get(12..16)?.try_into().ok()?;
    // A picture's description goes on for 78 bytes, its width and height 24 bytes in,
    // and the decoder's own settings follow in a box of their own.
    let side = |at: usize| {
        let bytes: [u8; 2] = described.get(at..at + 2)?.try_into().ok()?;
        Some(u32::from(u16::from_be_bytes(bytes))).filter(|side| *side > 0)
    };
    let size = side(16 + 24).zip(side(16 + 26));
    let level = described.get(16 + 78..).and_then(level_in);
    Some((named, level, size))
}

/// How many bytes a track's frames are, all told, from the contents of its `mdia` box:
/// the table of their sizes (`stsz`), added up.
fn frames_bytes(media: &[u8]) -> Option<u64> {
    let information = &media[boxes(media, b"minf").next()?];
    let table = &information[boxes(information, b"stbl").next()?];
    let sizes = &table[boxes(table, b"stsz").next()?];
    let number = |at: usize| {
        let bytes = sizes.get(at..at + 4)?.try_into().ok()?;
        Some(u64::from(u32::from_be_bytes(bytes)))
    };
    // Version and flags, one size for every frame or none, then how many frames.
    let (each, count) = (number(4)?, number(8)?);
    if each != 0 {
        return Some(each * count);
    }
    let (listed, _) = sizes.get(12..)?.as_chunks::<4>();
    Some(
        listed
            .iter()
            .take(count as usize)
            .map(|size| u64::from(u32::from_be_bytes(*size)))
            .sum(),
    )
}

/// The level among a decoder's settings: H.265's are in `hvcC`, H.264's in `avcC`.
fn level_in(settings: &[u8]) -> Option<Level> {
    if let Some(h265) = boxes(settings, b"hvcC").next() {
        let h265 = &settings[h265];
        // The tier is one bit of the second byte; the level is the thirteenth.
        return Some(Level {
            number: *h265.get(12)?,
            high_tier: h265.get(1)? & 0x20 != 0,
        });
    }
    let h264 = &settings[boxes(settings, b"avcC").next()?];
    Some(Level {
        number: *h264.get(3)?,
        high_tier: false,
    })
}

fn mute_in(file: &mut (impl Read + Write + Seek), length: u64, muted: Muted) -> io::Result<()> {
    // Where in the file the byte after our box's name is, if the box is there.
    let mut byte_at = None;
    let whole = each_box(file, length, |kind, contents, file| {
        if contents > MUTED.len() as u64 && our_box(kind, contents, file)? == Some(MUTED) {
            byte_at = Some(file.stream_position()?);
        }
        Ok(())
    })?;
    match byte_at {
        Some(at) => {
            file.seek(SeekFrom::Start(at))?;
            file.write_all(&[muted.byte()])
        }
        None if muted.any() => add_box(file, length, whole, &MUTED, &[muted.byte()]),
        None => Ok(()),
    }
}

/// Adds a box of ours, by its name and what follows the name, after the file's last box.
fn add_box(
    file: &mut (impl Write + Seek),
    length: u64,
    whole: bool,
    name: &[u8; 16],
    rest: &[u8],
) -> io::Result<()> {
    // A box added after anything but a whole row of boxes would not be found again, and
    // after a last box that runs "to the end of the file" it would become part of that box.
    if !whole {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file does not end where its last box does",
        ));
    }
    let mut added = ((8 + name.len() + rest.len()) as u32)
        .to_be_bytes()
        .to_vec();
    added.extend_from_slice(b"uuid");
    added.extend_from_slice(name);
    added.extend_from_slice(rest);
    file.seek(SeekFrom::Start(length))?;
    file.write_all(&added)
}

/// The one named `moov` describes the clip, and of that only its movie header is read: the
/// tables beside it and the frames themselves, nearly all of the file, are stepped over.
pub(crate) fn about_in(file: &mut (impl Read + Seek), length: u64) -> About {
    let mut about = About::default();
    let mut held: Option<Vec<u8>> = None;
    // A file that stops making sense part of the way through keeps what it said until then.
    let _ = each_box(file, length, |kind, contents, file| {
        if kind == b"moov" {
            let start = file.stream_position()?;
            boxes_between(file, start, start + contents, |kind, contents, file| {
                if kind == b"mvhd" {
                    // The length is within the header's first bytes in either layout.
                    let mut header = [0; MOVIE_HEADER];
                    let held = contents.min(MOVIE_HEADER as u64) as usize;
                    file.read_exact(&mut header[..held])?;
                    about.duration = header_duration(&header[..held]);
                }
                Ok(())
            })?;
            return Ok(());
        }
        match our_box(kind, contents, file)? {
            Some(TRIMMED) => about.trimmed = true,
            Some(COMPRESSED) => about.compressed = true,
            Some(CROPPED) => about.cropped = true,
            Some(ORIGINAL) => about.original = true,
            Some(MUTED) if contents > MUTED.len() as u64 => {
                let mut byte = [0];
                file.read_exact(&mut byte)?;
                about.muted = Muted::from_byte(byte[0]);
            }
            Some(SOUNDS) if contents <= SOUNDS_LIMIT => {
                let mut listed = vec![0; contents as usize - SOUNDS.len()];
                file.read_exact(&mut listed)?;
                held = Some(listed);
            }
            _ => {}
        }
        Ok(())
    });
    about.out_of_place = match held.as_deref() {
        Some([_]) => false,
        Some(held @ [first, ..]) => *first != wanted(sounds_of(held), about.muted.byte()),
        // A file that does not say holds its mix first, as it was written.
        _ => about.muted.any(),
    };
    about
}

/// The sixteen-byte name of the box of this kind, with the file at the start of its
/// contents, if it is the kind a program adds for itself. The file is left after the name.
fn our_box(kind: &[u8; 4], contents: u64, file: &mut impl Read) -> io::Result<Option<[u8; 16]>> {
    if kind != b"uuid" || contents < 16 {
        return Ok(None);
    }
    let mut name = [0; 16];
    file.read_exact(&mut name)?;
    Ok(Some(name))
}

/// The file is a row of boxes. Each is handed to `found` by its name and the length of its
/// contents, with the file at the start of them. True if the row runs to the very end of
/// the file with every box saying its own size.
fn each_box<F: Read + Seek>(
    file: &mut F,
    length: u64,
    found: impl FnMut(&[u8; 4], u64, &mut F) -> io::Result<()>,
) -> io::Result<bool> {
    boxes_between(file, 0, length, found)
}

/// As `each_box`, of the row of boxes from `at` in the file to `end`: the whole file, or
/// the contents of a box that holds others.
fn boxes_between<F: Read + Seek>(
    file: &mut F,
    mut at: u64,
    end: u64,
    mut found: impl FnMut(&[u8; 4], u64, &mut F) -> io::Result<()>,
) -> io::Result<bool> {
    while at + 8 <= end {
        let mut header = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header[..8])?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().unwrap()));
        let mut start = 8;
        let mut to_the_end = false;
        if size == 1 {
            file.read_exact(&mut header[8..])?;
            size = u64::from_be_bytes(header[8..].try_into().unwrap());
            start = 16;
        } else if size == 0 {
            size = end - at;
            to_the_end = true;
        }
        // Never `at + size`: a 64-bit size near its largest would wrap past the end.
        if size < start || size > end - at {
            return Ok(false);
        }
        let kind: [u8; 4] = header[4..8].try_into().unwrap();
        found(&kind, size - start, file)?;
        at += size;
        if to_the_end {
            return Ok(false);
        }
    }
    Ok(at == end)
}

/// The header says how many ticks the movie lasts and how many ticks make a second. The
/// older layout holds its times in 32 bits, the newer in 64.
fn header_duration(header: &[u8]) -> Option<Duration> {
    let (ticks_per_second, ticks) = match *header.first()? {
        0 => (
            u64::from(u32::from_be_bytes(header.get(12..16)?.try_into().ok()?)),
            u64::from(u32::from_be_bytes(header.get(16..20)?.try_into().ok()?)),
        ),
        1 => (
            u64::from(u32::from_be_bytes(header.get(20..24)?.try_into().ok()?)),
            u64::from_be_bytes(header.get(24..32)?.try_into().ok()?),
        ),
        _ => return None,
    };
    if ticks_per_second == 0 {
        return None;
    }
    // A length past what a `Duration` holds is no length.
    Duration::try_from_secs_f64(ticks as f64 / ticks_per_second as f64).ok()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let mut out = (contents.len() as u32 + 8).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(contents);
        out
    }

    /// A movie header in the older layout: 600 ticks a second, `ticks` long.
    fn old_header(ticks: u32) -> Vec<u8> {
        let mut header = vec![0; 12];
        header.extend_from_slice(&600u32.to_be_bytes());
        header.extend_from_slice(&ticks.to_be_bytes());
        header.extend_from_slice(&[0; 80]);
        boxed(b"mvhd", &header)
    }

    fn read(file: Vec<u8>) -> Option<Duration> {
        let length = file.len() as u64;
        about_in(&mut Cursor::new(file), length).duration
    }

    /// A clip of one second, the way Windows writes one: the frames, then the header.
    fn clip() -> Vec<u8> {
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"mdat", &[7; 300]));
        file.extend(boxed(b"moov", &old_header(600)));
        file
    }

    fn marked(file: Vec<u8>) -> io::Result<Vec<u8>> {
        let length = file.len() as u64;
        let mut file = Cursor::new(file);
        mark_in(&mut file, length, &TRIMMED)?;
        Ok(file.into_inner())
    }

    fn compressed(file: Vec<u8>) -> io::Result<Vec<u8>> {
        let length = file.len() as u64;
        let mut file = Cursor::new(file);
        mark_in(&mut file, length, &COMPRESSED)?;
        Ok(file.into_inner())
    }

    #[test]
    fn a_box_that_says_it_is_nearly_as_long_as_can_be_ends_the_reading() {
        // Past the first box, a 64-bit size near its largest: added to where the box is,
        // it would wrap round to before the end, and the walk would go back over the file.
        let mut file = clip();
        file.extend(1u32.to_be_bytes());
        file.extend(b"free");
        file.extend((u64::MAX - 4).to_be_bytes());
        // What came before it is still read.
        assert_eq!(read(file.clone()), Some(Duration::from_secs(1)));
        let length = file.len() as u64;
        assert!(!each_box(&mut Cursor::new(file), length, |_, _, _| Ok(())).unwrap());
    }

    #[test]
    fn a_file_is_finished_once_it_says_where_its_frames_are() {
        let finished = |file: Vec<u8>| {
            let length = file.len() as u64;
            finished_in(&mut Cursor::new(file), length).unwrap()
        };
        assert!(finished(clip()));
        assert!(!finished(Vec::new()));
        // Cut off among its frames, whose box says it is longer than the file.
        assert!(!finished(clip()[..200].to_vec()));
        // Every frame written, and what finds them not.
        let mut frames = boxed(b"ftyp", b"isom");
        frames.extend(boxed(b"mdat", &[7; 300]));
        assert!(!finished(frames));
        assert!(finished_in(&mut Cursor::new(vec![0; 4]), 400).is_err());
    }

    #[test]
    fn a_length_past_what_can_be_held_is_no_length() {
        // The newer header: a second of one tick, and every bit of the length set.
        let mut header = vec![1, 0, 0, 0];
        header.extend([0; 16]);
        header.extend(1u32.to_be_bytes());
        header.extend(u64::MAX.to_be_bytes());
        header.extend([0; 80]);
        assert_eq!(header_duration(&header), None);
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"moov", &boxed(b"mvhd", &header)));
        assert_eq!(read(file), None);
        // An ordinary one is read as before.
        header[20..24].copy_from_slice(&600u32.to_be_bytes());
        header[24..32].copy_from_slice(&1200u64.to_be_bytes());
        assert_eq!(header_duration(&header), Some(Duration::from_secs(2)));
    }

    #[test]
    fn a_compressed_clip_says_so_beside_its_other_marks() {
        assert!(!about_of(clip()).compressed);
        let small = compressed(clip()).unwrap();
        assert_eq!(small.len(), clip().len() + 24);
        assert_eq!(small[..clip().len()], clip()[..]);
        let said = about_of(small.clone());
        assert!(said.compressed && !said.trimmed);
        assert_eq!(said.duration, Some(Duration::from_secs(1)));
        // Marked again, it is the same file; marked as cut, it is both.
        assert_eq!(compressed(small.clone()).unwrap(), small);
        let both = about_of(marked(small).unwrap());
        assert!(both.compressed && both.trimmed);
    }

    #[test]
    fn a_cropped_clip_says_so_beside_its_other_marks() {
        let crop = |file: Vec<u8>| {
            let length = file.len() as u64;
            let mut file = Cursor::new(file);
            mark_in(&mut file, length, &CROPPED).unwrap();
            file.into_inner()
        };
        assert!(!about_of(clip()).cropped);
        let cropped = crop(clip());
        assert_eq!(cropped.len(), clip().len() + 24);
        let said = about_of(cropped.clone());
        assert!(said.cropped && !said.trimmed && !said.compressed);
        assert_eq!(said.duration, Some(Duration::from_secs(1)));
        // Marked again, it is the same file; marked as cut, it is both.
        assert_eq!(crop(cropped.clone()), cropped);
        let both = about_of(marked(cropped).unwrap());
        assert!(both.cropped && both.trimmed);
    }

    /// A track holding `holds` (`vide`, `soun`) whose frames are described as `named`,
    /// with `settings` after a picture's description: the decoder's own box.
    fn track_with(holds: &[u8; 4], named: &[u8; 4], settings: &[u8]) -> Vec<u8> {
        let mut handler = vec![0; 8];
        handler.extend_from_slice(holds);
        let mut described = vec![0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 16];
        described.extend_from_slice(named);
        described.extend_from_slice(&[0; 78]);
        described.extend_from_slice(settings);
        // Three frames, of 100, 200 and 300 bytes.
        let sizes = [
            [0u8; 8].as_slice(),
            &3u32.to_be_bytes(),
            &100u32.to_be_bytes(),
            &200u32.to_be_bytes(),
            &300u32.to_be_bytes(),
        ]
        .concat();
        let table = boxed(
            b"stbl",
            &[boxed(b"stsd", &described), boxed(b"stsz", &sizes)].concat(),
        );
        let media = [boxed(b"hdlr", &handler), boxed(b"minf", &table)].concat();
        boxed(b"trak", &boxed(b"mdia", &media))
    }

    fn track(holds: &[u8; 4], named: &[u8; 4]) -> Vec<u8> {
        track_with(holds, named, &[])
    }

    /// A clip whose one track is a picture described as `named`, with these settings.
    fn level_of(named: &[u8; 4], settings: &[u8]) -> Option<Level> {
        let mut file = boxed(b"ftyp", b"isom");
        let moov = [old_header(600), track_with(b"vide", named, settings)].concat();
        file.extend(boxed(b"moov", &moov));
        let length = file.len() as u64;
        let streams = streams_in(&mut Cursor::new(file), length).unwrap();
        assert_eq!(streams.picture, Some(*named));
        streams.level
    }

    #[test]
    fn a_clip_says_what_level_its_picture_is() {
        // H.265: the tier is a bit of the second byte, the level the thirteenth.
        let mut h265 = [0u8; 23];
        (h265[0], h265[1], h265[12]) = (1, 0x21, 150);
        assert_eq!(
            level_of(b"hvc1", &boxed(b"hvcC", &h265)),
            Some(Level {
                number: 150,
                high_tier: true,
            })
        );
        h265[1] = 0x01;
        // Other boxes may come before the decoder's.
        let after = [boxed(b"colr", &[0; 11]), boxed(b"hvcC", &h265)].concat();
        assert_eq!(
            level_of(b"hvc1", &after),
            Some(Level {
                number: 150,
                high_tier: false,
            })
        );
        // H.264: the fourth byte, and it has no tiers.
        assert_eq!(
            level_of(b"avc1", &boxed(b"avcC", &[1, 100, 0, 51, 0xff])),
            Some(Level {
                number: 51,
                high_tier: false,
            })
        );
        // No settings, or settings cut short, say nothing.
        assert_eq!(level_of(b"hvc1", &[]), None);
        assert_eq!(level_of(b"hvc1", &boxed(b"hvcC", &[1, 0x21])), None);
        assert_eq!(level_of(b"avc1", &boxed(b"avcC", &[1, 100])), None);
    }

    #[test]
    fn a_clip_says_how_big_its_picture_is() {
        let size_of = |track: Vec<u8>| {
            let mut file = boxed(b"ftyp", b"isom");
            file.extend(boxed(b"moov", &[old_header(600), track].concat()));
            let length = file.len() as u64;
            streams_in(&mut Cursor::new(file), length).unwrap().size
        };
        // A description that gives no size says none.
        assert_eq!(size_of(track(b"vide", b"hvc1")), None);
        // The width and height are 24 bytes into the description after its name.
        let mut sized = track(b"vide", b"hvc1");
        let named = sized.windows(4).position(|four| four == b"hvc1").unwrap();
        sized[named + 4 + 24..named + 4 + 28].copy_from_slice(&[0x07, 0x80, 0x04, 0x38]);
        assert_eq!(size_of(sized), Some((1920, 1080)));
    }

    #[test]
    fn a_clip_says_how_its_picture_is_compressed_and_how_many_sounds_it_has() {
        let moov = [
            old_header(600),
            track(b"vide", b"hvc1"),
            track(b"soun", b"mp4a"),
            track(b"soun", b"mp4a"),
            track(b"soun", b"mp4a"),
        ]
        .concat();
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"moov", &moov));
        file.extend(boxed(b"mdat", &[7; 300]));
        let length = file.len() as u64;
        assert_eq!(
            streams_in(&mut Cursor::new(file), length),
            // The sound's frames are counted apart from the picture's.
            Some(Streams {
                picture: Some(*b"hvc1"),
                level: None,
                size: None,
                sounds: 3,
                sound_bytes: 1800,
                picture_bytes: 600,
            })
        );
        // A file with no tracks holds nothing; one that is no MP4 does not say.
        let length = clip().len() as u64;
        assert_eq!(
            streams_in(&mut Cursor::new(clip()), length),
            Some(Streams::default())
        );
        assert_eq!(streams_in(&mut Cursor::new(vec![0xff; 64]), 64), None);
    }

    fn about_of(file: Vec<u8>) -> About {
        let length = file.len() as u64;
        about_in(&mut Cursor::new(file), length)
    }

    #[test]
    fn a_marked_clip_says_it_was_trimmed_and_still_how_long_it_runs() {
        let whole = About {
            duration: Some(Duration::from_secs(1)),
            ..About::default()
        };
        assert_eq!(about_of(clip()), whole);
        let cut = marked(clip()).unwrap();
        assert_eq!(cut.len(), clip().len() + 24);
        assert_eq!(cut[..clip().len()], clip()[..]);
        assert_eq!(
            about_of(cut.clone()),
            About {
                trimmed: true,
                ..whole
            }
        );
        // Marked again, it is the same file.
        assert_eq!(marked(cut.clone()).unwrap(), cut);
    }

    #[test]
    fn a_clip_says_where_its_original_is_and_is_edited() {
        let said = Original {
            deleted: 134_101_234_567_890_123,
            size: 52_428_800,
            record: PathBuf::from(r"D:\$Recycle.Bin\S-1-5-21-1\$IAB12CD.mp4"),
        };
        let mut file = Cursor::new(clip());
        let length = clip().len() as u64;
        assert_eq!(original_in(&mut file, length), None);
        assert!(!about_of(clip()).edited());
        original_mark_in(&mut file, length, &said).unwrap();
        let file = file.into_inner();
        assert_eq!(file[..clip().len()], clip()[..]);
        let length = file.len() as u64;
        assert_eq!(
            original_in(&mut Cursor::new(file.clone()), length),
            Some(said)
        );
        let about = about_of(file.clone());
        assert!(about.original && about.edited() && !about.trimmed);
        assert_eq!(about.duration, Some(Duration::from_secs(1)));
        // Other marks after it still read.
        let both = marked(file).unwrap();
        assert!(about_of(both.clone()).trimmed);
        assert!(original_in(&mut Cursor::new(both.clone()), both.len() as u64).is_some());
    }

    fn muted(file: Vec<u8>, game: bool, mic: bool) -> io::Result<Vec<u8>> {
        let length = file.len() as u64;
        let mut file = Cursor::new(file);
        let muted = Muted {
            game,
            mic,
            discord: false,
            game_only: false,
        };
        mute_in(&mut file, length, muted)?;
        Ok(file.into_inner())
    }

    #[test]
    fn discord_muted_is_a_bit_of_its_own() {
        let all = Muted::from_byte(PC | MIC | DISCORD);
        assert!(all.game && all.mic && all.discord && !all.game_only);
        let discord = Muted::from_byte(DISCORD);
        assert_eq!(
            (
                discord.game,
                discord.mic,
                discord.discord,
                discord.game_only
            ),
            (false, false, true, false)
        );
        assert!(discord.any());
        assert_eq!(discord.byte(), DISCORD);
        // Switching to game only uses the GAME bit and does not count as muting desktop sound.
        let only = Muted::from_byte(GAME);
        assert_eq!(
            (only.game, only.mic, only.discord, only.game_only),
            (false, false, false, true)
        );
        assert!(only.any());
        assert_eq!(only.byte(), GAME);
        // Muting desktop sound clears game_only.
        let both = Muted::from_byte(PC | GAME);
        assert!(both.game && !both.game_only);
        assert_eq!(both.byte(), PC);
    }

    #[test]
    fn a_clip_says_what_its_sound_tracks_hold() {
        let held = crate::tracks::layout(PC | GAME | MIC | DISCORD);
        let length = clip().len() as u64;
        let mut file = Cursor::new(clip());
        assert_eq!(sounds_in(&mut file, length), None);
        sounds_mark_in(&mut file, length, &held).unwrap();
        let marked = file.into_inner();
        assert_eq!(marked.len(), clip().len() + 24 + held.len());
        assert_eq!(marked[..clip().len()], clip()[..]);
        let length = marked.len() as u64;
        assert_eq!(
            sounds_in(&mut Cursor::new(marked.clone()), length),
            Some(held)
        );
        // The clip still says everything else about itself.
        assert_eq!(about_of(marked).duration, Some(Duration::from_secs(1)));
    }

    #[test]
    fn a_clip_says_which_of_its_sounds_are_muted() {
        assert_eq!(about_of(clip()).muted, Muted::default());
        // The first mute adds a box of 25 bytes after everything else.
        let quiet = muted(clip(), false, true).unwrap();
        assert_eq!(quiet.len(), clip().len() + 25);
        assert_eq!(quiet[..clip().len()], clip()[..]);
        let said = about_of(quiet.clone());
        assert_eq!((said.muted.game, said.muted.mic), (false, true));
        assert_eq!(said.duration, Some(Duration::from_secs(1)));
        assert!(!said.trimmed);
        // Every one after changes that box's last byte, and nothing else.
        for (game, mic) in [(true, true), (true, false), (false, false), (false, true)] {
            let changed = muted(quiet.clone(), game, mic).unwrap();
            assert_eq!(changed.len(), quiet.len());
            assert_eq!(changed[..quiet.len() - 1], quiet[..quiet.len() - 1]);
            let said = about_of(changed).muted;
            assert_eq!((said.game, said.mic), (game, mic));
        }
    }

    #[test]
    fn a_clip_never_muted_is_left_as_it_is() {
        assert_eq!(muted(clip(), false, false).unwrap(), clip());
    }

    #[test]
    fn a_clip_can_be_both_trimmed_and_muted() {
        let both = muted(marked(clip()).unwrap(), true, false).unwrap();
        let said = about_of(both.clone());
        assert!(said.trimmed);
        assert_eq!((said.muted.game, said.muted.mic), (true, false));
        // In the other order too, and marking it trimmed again adds nothing.
        let other = marked(muted(clip(), true, false).unwrap()).unwrap();
        assert_eq!(about_of(other.clone()), said);
        assert_eq!(marked(other.clone()).unwrap(), other);
    }

    fn bookmarked(file: Vec<u8>, bookmarks: &[Bookmark]) -> io::Result<Vec<u8>> {
        let length = file.len() as u64;
        let mut file = Cursor::new(file);
        bookmark_in(&mut file, length, bookmarks)?;
        Ok(file.into_inner())
    }

    fn bookmarks_of(file: Vec<u8>) -> Vec<Bookmark> {
        let length = file.len() as u64;
        bookmarks_in(&mut Cursor::new(file), length)
    }

    #[test]
    fn a_recording_lists_its_bookmarks() {
        let at = |start, pressed| Bookmark {
            start: Duration::from_millis(start),
            pressed: Duration::from_millis(pressed),
        };
        assert!(bookmarks_of(clip()).is_empty());
        // None to write leaves the file as it is.
        assert_eq!(bookmarked(clip(), &[]).unwrap(), clip());
        let two = [at(0, 12_500), at(3_570_000, 3_600_000)];
        let marked_up = bookmarked(clip(), &two).unwrap();
        assert_eq!(marked_up.len(), clip().len() + 24 + 16);
        assert_eq!(marked_up[..clip().len()], clip()[..]);
        assert_eq!(bookmarks_of(marked_up.clone()), two);
        // It still says the rest, and the other marks sit beside this one.
        assert_eq!(about_of(marked_up.clone()), about_of(clip()));
        let all = muted(marked(marked_up).unwrap(), true, false).unwrap();
        assert_eq!(bookmarks_of(all.clone()), two);
        assert!(about_of(all).trimmed);
        // Written a second time, the later list is the one read.
        let again = bookmarked(bookmarked(clip(), &two).unwrap(), &two[1..]).unwrap();
        assert_eq!(bookmarks_of(again), two[1..]);
    }

    #[test]
    fn a_file_that_is_not_a_whole_row_of_boxes_is_not_bookmarked() {
        let mut loose = clip();
        loose.extend_from_slice(&[0; 5]);
        let one = [Bookmark {
            start: Duration::ZERO,
            pressed: Duration::from_secs(30),
        }];
        assert!(bookmarked(loose, &one).is_err());
    }

    #[test]
    fn a_muted_file_keeps_its_date() {
        let path = std::env::temp_dir().join(format!("echo-muted-test-{}", std::process::id()));
        std::fs::write(&path, clip()).unwrap();
        let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(then))
            .unwrap();
        let both = Muted {
            game: true,
            mic: true,
            discord: false,
            game_only: false,
        };
        mark_muted(&path, both).unwrap();
        let after = about(&path);
        let dated = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!((after.muted.game, after.muted.mic), (true, true));
        assert_eq!(dated, then);
    }

    /// Prints what a real file says of itself, for setting beside `ffprobe`'s word on its
    /// length: `ECHO_TEST_CLIP=<clip> cargo test -p echo-core says_of_a_real_clip --
    /// --ignored --nocapture`. Nothing is written.
    #[test]
    #[ignore = "reads the clip named by ECHO_TEST_CLIP"]
    fn says_of_a_real_clip() {
        let clip = std::path::PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("a clip"));
        let about = about(&clip);
        println!("{about:?}, {} bookmarks", bookmarks(&clip).len());
        assert!(about.duration.is_some());
    }

    /// Mutes a real clip and reads it back, to see that a clip as the recorder writes it
    /// takes the box: `ECHO_TEST_CLIP=<a copy of a clip> cargo test -p echo-core
    /// mutes_a_real_clip -- --ignored`. ⚠️ The file is written to: give it a copy.
    #[test]
    #[ignore = "writes into the clip named by ECHO_TEST_CLIP"]
    fn mutes_a_real_clip() {
        let clip = std::path::PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("a clip"));
        let before = about(&clip);
        let details = std::fs::metadata(&clip).unwrap();
        assert!(before.duration.is_some());
        let no_mic = Muted {
            mic: true,
            ..Muted::default()
        };
        mark_muted(&clip, no_mic).unwrap();
        let expected = About {
            muted: no_mic,
            out_of_place: about(&clip).out_of_place,
            ..before
        };
        assert_eq!(about(&clip), expected);
        let grown = if before.muted == Muted::default() {
            25
        } else {
            0
        };
        let after = std::fs::metadata(&clip).unwrap();
        assert!(after.len() - details.len() <= grown);
        assert_eq!(after.modified().unwrap(), details.modified().unwrap());
        // Let be heard again, the box stays and says nothing is muted.
        mark_muted(&clip, Muted::default()).unwrap();
        assert_eq!(about(&clip).muted, Muted::default());
        assert_eq!(std::fs::metadata(&clip).unwrap().len(), after.len());
        mark_muted(&clip, no_mic).unwrap();
    }

    #[test]
    fn a_file_that_is_not_a_whole_row_of_boxes_is_not_muted() {
        let mut loose = clip();
        loose.extend_from_slice(&[0; 5]);
        assert!(muted(loose, true, false).is_err());
    }

    #[test]
    fn another_programs_box_is_not_our_mark() {
        let mut file = clip();
        file.extend(boxed(b"uuid", &[1; 16]));
        file.extend(boxed(b"uuid", b"short"));
        file.extend(boxed(b"free", &TRIMMED));
        // Our name for the muted box with no byte after it says nothing.
        file.extend(boxed(b"uuid", &MUTED));
        let said = about_of(file);
        assert!(!said.trimmed);
        assert_eq!(said.muted, Muted::default());
    }

    #[test]
    fn a_file_that_is_not_a_whole_row_of_boxes_is_not_marked() {
        // Bytes after the last box.
        let mut loose = clip();
        loose.extend_from_slice(&[0; 5]);
        assert!(marked(loose).is_err());
        // A last box that runs to the end of the file, whatever is put there.
        let mut open = boxed(b"moov", &old_header(600));
        open.extend_from_slice(&0u32.to_be_bytes());
        open.extend_from_slice(b"mdat");
        open.extend_from_slice(&[7; 40]);
        assert!(marked(open).is_err());
        assert!(marked(b"not an mp4 at all, just text".to_vec()).is_err());
    }

    #[test]
    fn reads_the_length_from_the_end_of_the_file() {
        let mut file = boxed(b"ftyp", b"isom");
        file.extend(boxed(b"mdat", &[7; 300]));
        let mut moov = boxed(b"udta", b"something else first");
        moov.extend(old_header(18_300));
        file.extend(boxed(b"moov", &moov));
        assert_eq!(read(file), Some(Duration::from_millis(30_500)));
    }

    #[test]
    fn reads_the_newer_layout() {
        let mut header = vec![1, 0, 0, 0];
        header.extend_from_slice(&[0; 16]);
        header.extend_from_slice(&10_000_000u32.to_be_bytes());
        header.extend_from_slice(&45_000_000u64.to_be_bytes());
        header.extend_from_slice(&[0; 80]);
        let file = boxed(b"moov", &boxed(b"mvhd", &header));
        assert_eq!(read(file), Some(Duration::from_millis(4_500)));
    }

    #[test]
    fn steps_over_a_box_with_a_long_size() {
        let mut file = 1u32.to_be_bytes().to_vec();
        file.extend_from_slice(b"mdat");
        file.extend_from_slice(&24u64.to_be_bytes());
        file.extend_from_slice(&[9; 8]);
        file.extend(boxed(b"moov", &old_header(600)));
        assert_eq!(read(file), Some(Duration::from_secs(1)));
    }

    #[test]
    fn anything_else_has_no_length() {
        assert_eq!(read(Vec::new()), None);
        assert_eq!(read(b"not an mp4 at all, just text".to_vec()), None);
        assert_eq!(read(boxed(b"moov", &boxed(b"trak", &[0; 40]))), None);
        // A box that claims to run past the end of the file.
        let mut cut = boxed(b"moov", &old_header(600));
        cut.truncate(40);
        assert_eq!(read(cut), None);
    }
}
