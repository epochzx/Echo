//! What a clip's file says about the clip, read from the MP4's own boxes without decoding
//! anything: how long it runs, and whether it was cut down from a longer one.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

/// The largest `moov` box read into memory. A clip's is a few hundred kilobytes.
const MOOV_LIMIT: u64 = 64 * 1024 * 1024;

/// The name of our own box, which says the clip was cut down. A `uuid` box is the kind a
/// program adds for itself, named by sixteen bytes of its choosing; every reader steps over
/// one it does not know.
const TRIMMED: [u8; 16] = [
    0xb2, 0xa4, 0xc6, 0x4a, 0x7f, 0x7e, 0x4f, 0x8b, 0xb7, 0x1b, 0x3e, 0xcd, 0x67, 0xec, 0x90, 0x7d,
];

/// What a clip's file says about the clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct About {
    /// How long it runs. `None` if it is not an MP4 that says so.
    pub duration: Option<Duration>,
    /// It was cut down from a longer clip: the file carries our mark.
    pub trimmed: bool,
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

/// Marks the clip at `path` as cut down from a longer one. The mark is a box of our own
/// added to the end of the file, so nothing in the file moves. Marking twice adds one.
pub fn mark_trimmed(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    mark_in(&mut file, length)
}

fn mark_in(file: &mut (impl Read + Write + Seek), length: u64) -> io::Result<()> {
    let mut marked = false;
    let whole = each_box(file, length, |kind, contents, file| {
        marked |= is_our_mark(kind, contents, file)?;
        Ok(())
    })?;
    if marked {
        return Ok(());
    }
    // A box added after anything but a whole row of boxes would not be found again, and
    // after a last box that runs "to the end of the file" it would become part of that box.
    if !whole {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file does not end where its last box does",
        ));
    }
    let mut mark = (8 + TRIMMED.len() as u32).to_be_bytes().to_vec();
    mark.extend_from_slice(b"uuid");
    mark.extend_from_slice(&TRIMMED);
    file.seek(SeekFrom::Start(length))?;
    file.write_all(&mark)
}

/// The one named `moov` describes the clip; the rest, nearly all of the file, is the frames
/// themselves and is stepped over unread.
fn about_in(file: &mut (impl Read + Seek), length: u64) -> About {
    let mut about = About::default();
    // A file that stops making sense part of the way through keeps what it said until then.
    let _ = each_box(file, length, |kind, contents, file| {
        if kind == b"moov" && contents <= MOOV_LIMIT {
            let mut moov = vec![0; contents as usize];
            file.read_exact(&mut moov)?;
            about.duration = movie_duration(&moov);
        } else if is_our_mark(kind, contents, file)? {
            about.trimmed = true;
        }
        Ok(())
    });
    about
}

/// Whether the box of this name, with the file at the start of its contents, is our mark.
fn is_our_mark(kind: &[u8; 4], contents: u64, file: &mut impl Read) -> io::Result<bool> {
    if kind != b"uuid" || contents < TRIMMED.len() as u64 {
        return Ok(false);
    }
    let mut name = [0; TRIMMED.len()];
    file.read_exact(&mut name)?;
    Ok(name == TRIMMED)
}

/// The file is a row of boxes. Each is handed to `found` by its name and the length of its
/// contents, with the file at the start of them. True if the row runs to the very end of
/// the file with every box saying its own size.
fn each_box<F: Read + Seek>(
    file: &mut F,
    length: u64,
    mut found: impl FnMut(&[u8; 4], u64, &mut F) -> io::Result<()>,
) -> io::Result<bool> {
    let mut at = 0;
    while at + 8 <= length {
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
            size = length - at;
            to_the_end = true;
        }
        if size < start || at + size > length {
            return Ok(false);
        }
        let kind: [u8; 4] = header[4..8].try_into().unwrap();
        found(&kind, size - start, file)?;
        at += size;
        if to_the_end {
            return Ok(false);
        }
    }
    Ok(at == length)
}

/// Finds the movie header inside a `moov` box's contents and reads the length from it.
fn movie_duration(moov: &[u8]) -> Option<Duration> {
    let mut rest = moov;
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
        if size < 8 || size > rest.len() {
            return None;
        }
        if &rest[4..8] == b"mvhd" {
            return header_duration(&rest[8..size]);
        }
        rest = &rest[size..];
    }
    None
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
    Some(Duration::from_secs_f64(
        ticks as f64 / ticks_per_second as f64,
    ))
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
        mark_in(&mut file, length)?;
        Ok(file.into_inner())
    }

    fn about_of(file: Vec<u8>) -> About {
        let length = file.len() as u64;
        about_in(&mut Cursor::new(file), length)
    }

    #[test]
    fn a_marked_clip_says_it_was_trimmed_and_still_how_long_it_runs() {
        let whole = About {
            duration: Some(Duration::from_secs(1)),
            trimmed: false,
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
    fn another_programs_box_is_not_our_mark() {
        let mut file = clip();
        file.extend(boxed(b"uuid", &[1; 16]));
        file.extend(boxed(b"uuid", b"short"));
        file.extend(boxed(b"free", &TRIMMED));
        assert!(!about_of(file).trimmed);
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
