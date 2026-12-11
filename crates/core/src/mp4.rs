//! How long a clip runs, read from the MP4's own header without decoding anything.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

/// The largest `moov` box read into memory. A clip's is a few hundred kilobytes.
const MOOV_LIMIT: u64 = 64 * 1024 * 1024;

/// How long the clip at `path` runs. `None` if it is not an MP4 that says so.
pub fn duration(path: &Path) -> Option<Duration> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    duration_in(&mut file, length).ok().flatten()
}

/// The file is a row of boxes. The one named `moov` describes the clip; the rest, nearly
/// all of the file, is the frames themselves and is stepped over unread.
fn duration_in(file: &mut (impl Read + Seek), length: u64) -> io::Result<Option<Duration>> {
    let mut at = 0;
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
            return Ok(None);
        }
        if &header[4..8] == b"moov" {
            if size - start > MOOV_LIMIT {
                return Ok(None);
            }
            let mut moov = vec![0; (size - start) as usize];
            file.read_exact(&mut moov)?;
            return Ok(movie_duration(&moov));
        }
        at += size;
    }
    Ok(None)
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
        duration_in(&mut Cursor::new(file), length).unwrap()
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
