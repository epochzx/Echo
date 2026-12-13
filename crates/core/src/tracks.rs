//! A clip's sound tracks: which sounds each holds, and which one plays.
//!
//! A clip holds its sounds mixed, first, for players that play only a file's first track,
//! then each sound alone: with the game's sound, the microphone and Discord, four. Muting
//! a sound is playing the tracks without it: the one that holds exactly what is left, or
//! else the lone sounds left, together. Clips made before 13 Dec 2026 hold seven, one for
//! every way of hearing the three together. Every track but the first is marked off in
//! the file: Windows' writer marks them all on, and some players then play them all at
//! once. Nothing moves in the file for that; one bit per track changes.

use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

/// The sounds a track can hold, one bit each, together in a byte: the game's sound (or
/// all the PC's, by the settings), the microphone and Discord. The same bits say which
/// are muted (`crate::mp4::Muted`).
pub const GAME: u8 = 1;
pub const MIC: u8 = 2;
pub const DISCORD: u8 = 4;

/// The tracks a clip of these sounds holds, each as the sounds in it, in the order the
/// recorder writes them: all of them mixed, the one other players play, then each alone,
/// the game's sound first. One sound is one track. The game's sound and the microphone
/// make the three tracks clips had before Discord had one: both, the game's sound, the
/// microphone.
pub fn layout(sounds: u8) -> Vec<u8> {
    let alone = [GAME, MIC, DISCORD]
        .into_iter()
        .filter(|sound| sounds & sound != 0);
    if sounds.count_ones() > 1 {
        std::iter::once(sounds).chain(alone).collect()
    } else {
        alone.collect()
    }
}

/// The tracks clips held before 13 Dec 2026, which are still read: every way of hearing
/// these sounds together, most sounds first, ties by the bits.
fn every_way(sounds: u8) -> Vec<u8> {
    let mut tracks: Vec<u8> = (1..=sounds).filter(|held| held & !sounds == 0).collect();
    tracks.sort_by_key(|held| (std::cmp::Reverse(held.count_ones()), *held));
    tracks
}

/// What each of a clip's `count` sound tracks holds: as its file says (`marked`). For a
/// file that does not say, three are the game's sound and the microphone, as clips were
/// before files said, four are all three sounds as the recorder lays them out, and seven
/// all three as it did before. `None` when it cannot be told, which a single track never
/// needs.
pub fn held(count: usize, marked: Option<Vec<u8>>) -> Option<Vec<u8>> {
    match marked {
        Some(marked) if marked.len() == count => Some(marked),
        _ if count == 3 => Some(layout(GAME | MIC)),
        _ if count == 4 => Some(layout(GAME | MIC | DISCORD)),
        _ if count == 7 => Some(every_way(GAME | MIC | DISCORD)),
        _ => None,
    }
}

/// The tracks, counted among the sound tracks, that play together with `muted` sounds
/// left out: the one holding exactly the rest, or else a track for each sound of the rest
/// that holds it alone. `None` when every sound the clip has is muted, or when the rest
/// cannot be made of its tracks.
pub fn heard(held: &[u8], muted: u8) -> Option<Vec<usize>> {
    let wanted = sounds(held) & !muted;
    if wanted == 0 {
        return None;
    }
    if let Some(track) = held.iter().position(|held| *held == wanted) {
        return Some(vec![track]);
    }
    let alone: Vec<usize> = [GAME, MIC, DISCORD]
        .into_iter()
        .filter(|sound| wanted & sound != 0)
        .map(|sound| held.iter().position(|held| *held == sound))
        .collect::<Option<_>>()?;
    Some(alone)
}

/// Every sound in any of these tracks.
pub fn sounds(held: &[u8]) -> u8 {
    held.iter().fold(0, |all, held| all | held)
}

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
        // Never `at + size`: a 64-bit size near its largest would wrap past the end.
        if size < start || size > length - at {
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
    fn the_game_and_the_microphone_keep_the_three_tracks_clips_had() {
        assert_eq!(layout(GAME | MIC), [GAME | MIC, GAME, MIC]);
        assert_eq!(layout(GAME), [GAME]);
        assert_eq!(layout(MIC), [MIC]);
        assert!(layout(0).is_empty());
    }

    #[test]
    fn three_sounds_make_four_tracks_all_of_them_first() {
        let all = GAME | MIC | DISCORD;
        assert_eq!(layout(all), [all, GAME, MIC, DISCORD]);
        assert_eq!(layout(GAME | DISCORD), [GAME | DISCORD, GAME, DISCORD]);
        assert_eq!(layout(MIC | DISCORD), [MIC | DISCORD, MIC, DISCORD]);
        assert_eq!(layout(DISCORD), [DISCORD]);
    }

    #[test]
    fn a_clip_from_before_files_said_is_the_game_and_the_microphone() {
        assert_eq!(held(3, None), Some(layout(GAME | MIC)));
        assert_eq!(held(1, None), None);
        let marked = layout(GAME | DISCORD);
        assert_eq!(held(3, Some(marked.clone())), Some(marked));
        // Four or seven can only be all three, should a file not say.
        let all = GAME | MIC | DISCORD;
        assert_eq!(held(4, None), Some(layout(all)));
        assert_eq!(
            held(7, None),
            Some(vec![
                all,
                GAME | MIC,
                GAME | DISCORD,
                MIC | DISCORD,
                GAME,
                MIC,
                DISCORD
            ])
        );
        // A mark that does not fit the file is not believed.
        assert_eq!(held(5, Some(layout(GAME | MIC))), None);
    }

    #[test]
    fn the_tracks_heard_hold_what_is_not_muted() {
        let what = |held: &[u8], muted| {
            heard(held, muted).map(|tracks| tracks.iter().map(|at| held[*at]).collect::<Vec<_>>())
        };
        let four = layout(GAME | MIC | DISCORD);
        assert_eq!(heard(&four, 0), Some(vec![0]));
        // Two left are their own tracks played together.
        assert_eq!(what(&four, DISCORD), Some(vec![GAME, MIC]));
        assert_eq!(what(&four, GAME), Some(vec![MIC, DISCORD]));
        assert_eq!(what(&four, GAME | MIC), Some(vec![DISCORD]));
        assert_eq!(heard(&four, GAME | MIC | DISCORD), None);
        // A clip of seven has every choice ready made, and plays it alone.
        let seven = every_way(GAME | MIC | DISCORD);
        assert_eq!(what(&seven, DISCORD), Some(vec![GAME | MIC]));
        assert_eq!(what(&seven, GAME), Some(vec![MIC | DISCORD]));
        assert_eq!(what(&seven, GAME | MIC), Some(vec![DISCORD]));
        // Muting a sound the clip does not have changes nothing.
        let three = layout(GAME | MIC);
        assert_eq!(heard(&three, DISCORD), Some(vec![0]));
        assert_eq!(heard(&three, MIC | DISCORD), Some(vec![1]));
        assert_eq!(heard(&three, GAME | MIC), None);
        assert_eq!(sounds(&three), GAME | MIC);
        // What cannot be made of the tracks is not guessed at.
        assert_eq!(
            heard(&[GAME | MIC | DISCORD, GAME | MIC], DISCORD),
            Some(vec![1])
        );
        assert_eq!(heard(&[GAME | MIC | DISCORD, GAME | MIC], GAME), None);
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

    #[test]
    fn a_box_that_says_it_is_nearly_as_long_as_can_be_is_not_an_mp4() {
        // Past the first box, a 64-bit size near its largest: added to where the box is,
        // it would wrap round to before the end.
        let mut file = make(b"ftyp", b"isom");
        file.extend(1u32.to_be_bytes());
        file.extend(b"free");
        file.extend((u64::MAX - 4).to_be_bytes());
        let path = std::env::temp_dir().join(format!("echo-huge-box-{}", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        let read = play_first_sound_track_only(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
