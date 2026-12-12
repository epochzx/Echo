//! One correction to the MP4s Windows writes. Its writer marks every track as on, and some
//! players then play all the sound tracks at once: the mix, plus the PC and the microphone
//! again on top. Only the first sound track should play unless the viewer picks another, so
//! the rest are marked off. Nothing moves in the file; one bit per track changes.

use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

/// The sound tracks of a clip recorded with the PC's sound and the microphone both on,
/// counted from 0 in the order the recorder writes them: both together, which is the one
/// that plays, then each alone. The viewer picks among them by these.
pub const MIX: usize = 0;
pub const PC: usize = 1;
pub const MIC: usize = 2;
/// How many sound tracks such a clip has. One recorded with either off has one track, of
/// whichever was on.
pub const APART: usize = 3;

/// As `play_first_sound_track_only`, of a file just written: it is whole and plays
/// either way, so a failure is said and is not a failure of whatever wrote the file.
pub fn settle(path: &Path) {
    if let Err(e) = play_first_sound_track_only(path) {
        eprintln!("every sound track is marked to play at once: {e}");
    }
}

/// Marks every sound track after the first as off by default.
pub fn play_first_sound_track_only(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    let mut at = 0;
    // The file is a row of boxes. The one named `moov` describes the tracks; the rest,
    // nearly all of the file, is the frames themselves and is stepped over unread.
    while at + 8 <= length {
        let mut header = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut header[..8])?;
        let mut size = u64::from(u32::from_be_bytes(header[..4].try_into().unwrap()));
        let mut start = 8;
        if size == 1 {
            file.read_exact(&mut header[8..])?;
            size = u64::from_be_bytes(header[8..].try_into().unwrap());
            start = 16;
        } else if size == 0 {
            size = length - at;
        }
        if size < start || at + size > length {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not an MP4"));
        }
        if &header[4..8] == b"moov" {
            let mut moov = vec![0; (size - start) as usize];
            file.read_exact(&mut moov)?;
            if turn_off_extra_sound_tracks(&mut moov) > 0 {
                file.seek(SeekFrom::Start(at + start))?;
                file.write_all(&moov)?;
            }
            return Ok(());
        }
        at += size;
    }
    Ok(())
}

/// Works on the contents of a `moov` box. Returns how many tracks it turned off.
fn turn_off_extra_sound_tracks(moov: &mut [u8]) -> usize {
    let mut sound_tracks = 0;
    let mut turned_off = 0;
    let tracks: Vec<_> = boxes(moov, b"trak").collect();
    for track in tracks {
        let inside = &moov[track.clone()];
        let is_sound = boxes(inside, b"mdia").any(|media| {
            boxes(&inside[media.clone()], b"hdlr").any(|handler| {
                // Version and flags, four unused bytes, then what the track holds.
                inside[media.clone()][handler].get(8..12) == Some(b"soun")
            })
        });
        if !is_sound {
            continue;
        }
        sound_tracks += 1;
        if sound_tracks == 1 {
            continue;
        }
        let header = boxes(inside, b"tkhd").next();
        // One byte of version, three of flags; "on" is the lowest bit of the last.
        if let Some(flags) = header.and_then(|header| moov[track][header].get_mut(3)) {
            *flags &= !1;
            turned_off += 1;
        }
    }
    turned_off
}

/// The contents of each box named `kind` directly inside `data`, as ranges of `data`.
pub(crate) fn boxes<'a>(
    data: &'a [u8],
    kind: &'a [u8; 4],
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut at = 0;
    std::iter::from_fn(move || {
        while at + 8 <= data.len() {
            let mut size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let mut start = 8;
            if size == 1 && at + 16 <= data.len() {
                size = u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) as usize;
                start = 16;
            } else if size == 0 {
                size = data.len() - at;
            }
            if size < start || size > data.len() - at {
                // Not a box. Stop here and leave the rest alone.
                at = data.len();
                return None;
            }
            let found = (&data[at + 4..at + 8] == kind).then(|| at + start..at + size);
            at += size;
            if found.is_some() {
                return found;
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        let mut made = ((contents.len() + 8) as u32).to_be_bytes().to_vec();
        made.extend_from_slice(kind);
        made.extend_from_slice(contents);
        made
    }

    /// A track of the given kind (`vide`, `soun`) that is on.
    fn track(holds: &[u8; 4]) -> Vec<u8> {
        let header = make(b"tkhd", &[0, 0, 0, 7, 9, 9, 9, 9]);
        let mut handler = vec![0; 8];
        handler.extend_from_slice(holds);
        let media = make(b"mdia", &make(b"hdlr", &handler));
        make(b"trak", &[header, media].concat())
    }

    /// Whether each track in a `moov`'s contents is on, in order.
    fn on(moov: &[u8]) -> Vec<bool> {
        boxes(moov, b"trak")
            .map(|track| {
                let inside = &moov[track];
                let header = boxes(inside, b"tkhd").next().unwrap();
                inside[header][3] & 1 == 1
            })
            .collect()
    }

    #[test]
    fn only_the_first_sound_track_stays_on() {
        let mut moov = [
            make(b"mvhd", &[0; 20]),
            track(b"vide"),
            track(b"soun"),
            track(b"soun"),
            track(b"soun"),
        ]
        .concat();
        assert_eq!(turn_off_extra_sound_tracks(&mut moov), 2);
        assert_eq!(on(&moov), [true, true, false, false]);
    }

    #[test]
    fn a_clip_with_one_sound_track_is_left_alone() {
        let mut moov = [track(b"vide"), track(b"soun")].concat();
        let before = moov.clone();
        assert_eq!(turn_off_extra_sound_tracks(&mut moov), 0);
        assert_eq!(moov, before);
    }

    #[test]
    fn only_the_on_bit_changes() {
        let mut moov = [track(b"soun"), track(b"soun")].concat();
        let before = moov.clone();
        turn_off_extra_sound_tracks(&mut moov);
        let changed: Vec<_> = (0..moov.len()).filter(|&i| moov[i] != before[i]).collect();
        assert_eq!(changed.len(), 1);
        assert_eq!((before[changed[0]], moov[changed[0]]), (7, 6));
    }

    #[test]
    fn bytes_that_are_not_boxes_are_left_alone() {
        let mut junk = vec![0xff; 64];
        assert_eq!(turn_off_extra_sound_tracks(&mut junk), 0);
        assert_eq!(junk, vec![0xff; 64]);
    }

    #[test]
    fn a_whole_file_is_patched_in_place() {
        let moov = make(
            b"moov",
            &[track(b"vide"), track(b"soun"), track(b"soun")].concat(),
        );
        let file = [make(b"ftyp", b"isom"), make(b"mdat", &[5; 100]), moov].concat();
        let path = std::env::temp_dir().join(format!("echo-mp4-test-{}", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        play_first_sound_track_only(&path).unwrap();
        let after = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(after.len(), file.len());
        let moov_at = 12 + 108 + 8;
        assert_eq!(on(&after[moov_at..]), [true, true, false]);
        assert_eq!(after[..moov_at], file[..moov_at]);
    }
}
