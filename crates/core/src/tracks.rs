//! A clip's sound tracks: which sounds each holds, and which one plays.
//!
//! A clip holds its default mix first, for players that play only a file's first track,
//! then each sound alone. When both all PC audio and the game's own sound are recorded
//! (All mode while a game is open), the mix holds all PC audio (which already includes
//! the game) alongside the microphone and Discord, and the game's own sound sits on its
//! own track beside it so the viewer can switch to game-only audio without doubling the
//! game. Muting or switching is playing the track that holds exactly what is wanted, or
//! else each wanted sound's lone track together. Clips made before 13 Dec 2026 hold seven,
//! one for every way of hearing three sounds together. Every track but the first is marked
//! off in the file: Windows' writer marks them all on, and some players then play them all
//! at once. Windows' own players go by neither mark: they play the track that says it is
//! the most sound a second, the last of those alike, so every track but the first is made
//! to say it is less. Nothing moves in the file for either; a few bytes per track change.
//!
//! So that a clip with sounds muted plays without them everywhere, the track holding
//! exactly what is left is made the first (`lead`): the tracks' descriptions change places
//! and the frames stay where they are. A clip with no such track is given one by the
//! viewer, and one with every sound muted a silent one, whose byte is 0.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use crate::mp4;

/// The sounds a track can hold, one bit each, together in a byte: all PC audio (or, in
/// older clips, the single desktop/game track), the microphone, Discord, and the game's
/// own sound alone. The same bits are used in `crate::mp4::Muted` (where `PC` mutes all
/// desktop/game audio and `GAME` switches a clip holding both `PC` and `GAME` to game
/// only).
pub const PC: u8 = 1;
pub const MIC: u8 = 2;
pub const DISCORD: u8 = 4;
pub const GAME: u8 = 8;

/// The tracks a clip of these sounds holds, each as the sounds in it, in the order the
/// recorder writes them: the default mix first, which other players play, then each sound
/// alone. When both `PC` and `GAME` are present, the mix holds `PC` (which already
/// contains the game) and never `GAME` too; if the mix is a single sound, no extra mix
/// track is written because the first lone track already is the mix.
pub fn layout(sounds: u8) -> Vec<u8> {
    let alone = [PC, GAME, MIC, DISCORD]
        .into_iter()
        .filter(|sound| sounds & sound != 0);
    let mix = if sounds & (PC | GAME) == (PC | GAME) {
        sounds & !GAME
    } else {
        sounds
    };
    if mix.count_ones() > 1 {
        std::iter::once(mix).chain(alone).collect()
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
/// file that does not say, three are PC audio and the microphone, as clips were before
/// files said, four are all three sounds as the recorder laid them out, and seven all
/// three as it did before. `None` when it cannot be told, which a single track never
/// needs.
pub fn held(count: usize, marked: Option<Vec<u8>>) -> Option<Vec<u8>> {
    match marked {
        Some(marked) if marked.len() == count => Some(marked),
        _ if count == 3 => Some(layout(PC | MIC)),
        _ if count == 4 => Some(layout(PC | MIC | DISCORD)),
        _ if count == 7 => Some(every_way(PC | MIC | DISCORD)),
        _ => None,
    }
}

/// Which sounds of `available` are wanted given a `muted` byte (`crate::mp4::Muted::byte`):
/// `PC` mutes desktop/game audio completely, `MIC` and `DISCORD` mute those voices, and
/// `GAME` selects the isolated game track instead of all PC audio when `available` holds
/// both `PC` and `GAME`.
pub fn wanted(available: u8, muted: u8) -> u8 {
    let voices = (available & (MIC | DISCORD)) & !muted;
    let desktop = if muted & PC != 0 {
        0
    } else if available & (PC | GAME) == (PC | GAME) {
        if muted & GAME != 0 { GAME } else { PC }
    } else {
        available & (PC | GAME)
    };
    desktop | voices
}

/// The tracks, counted among the sound tracks, that play together to produce `wanted` and
/// nothing else: the one holding exactly `wanted`, or else each sound of `wanted` on its
/// own track. `None` when `wanted` is 0 or cannot be made of `held`.
pub fn tracks_for(held: &[u8], wanted: u8) -> Option<Vec<usize>> {
    if wanted == 0 {
        return None;
    }
    if let Some(track) = held.iter().position(|held| *held == wanted) {
        return Some(vec![track]);
    }
    let alone: Vec<usize> = [PC, GAME, MIC, DISCORD]
        .into_iter()
        .filter(|sound| wanted & sound != 0)
        .map(|sound| held.iter().position(|held| *held == sound))
        .collect::<Option<_>>()?;
    Some(alone)
}

/// The tracks, counted among the sound tracks, that play together for a `muted` byte
/// (`crate::mp4::Muted::byte`). `None` when every sound the clip has is muted, or when
/// what is wanted cannot be made of its tracks.
pub fn heard(held: &[u8], muted: u8) -> Option<Vec<usize>> {
    tracks_for(held, wanted(sounds(held), muted))
}

/// Every sound in any of these tracks.
pub fn sounds(held: &[u8]) -> u8 {
    held.iter().fold(0, |all, held| all | held)
}

/// What came of `lead`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lead {
    /// The first sound track holds exactly what is heard with the clip's mutes.
    First,
    /// No track does. These, counted among the sound tracks, make it together; none of
    /// them when every sound is muted, and what is missing is a silent track.
    Missing(Vec<usize>),
    /// The file does not say what its tracks hold, or they cannot make what is wanted.
    Unknown,
}

/// Makes the sound track that holds what is heard of the clip at `path`, with the sounds
/// its file says are muted left out, the first, which is the one other players play. No
/// frame moves: the tracks' descriptions change places, and the file keeps its length
/// (but for a box saying what each track holds, where it had none) and its date.
///
/// ⚠️ The file is held alone from the first look to the last byte: a clip something has
/// open is a sharing violation and left as it was, and nothing can open one whose tracks
/// have moved and which does not say so yet.
pub fn lead(path: &Path) -> io::Result<Lead> {
    lead_sharing(path, 0)
}

/// As [`lead`], of a clip that is open to play in a way that lets it be written. Others
/// can go on reading it meanwhile, though one opened in the millisecond its tracks take
/// to move may find them half moved. Still a sharing violation where anything has it open
/// in a way that does not let it be written, as most programs reading it do.
pub fn lead_while_played(path: &Path) -> io::Result<Lead> {
    const FILE_SHARE_READ: u32 = 1;
    lead_sharing(path, FILE_SHARE_READ)
}

fn lead_sharing(path: &Path, share: u32) -> io::Result<Lead> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(share)
        .open(path)?;
    let details = file.metadata()?;
    let length = details.len();
    let count = mp4::streams_in(&mut file, length).map_or(0, |streams| streams.sounds);
    let marked = mp4::sounds_in(&mut file, length);
    let said = marked.as_ref().is_some_and(|marked| marked.len() == count);
    let Some(mut held) = held(count, marked) else {
        return Ok(Lead::Unknown);
    };
    let muted = mp4::about_in(&mut file, length).muted;
    let wanted = wanted(sounds(&held), muted.byte());
    let Some(at) = held.iter().position(|held| *held == wanted) else {
        return Ok(match tracks_for(&held, wanted) {
            Some(tracks) => Lead::Missing(tracks),
            None if wanted == 0 => Lead::Missing(Vec::new()),
            None => Lead::Unknown,
        });
    };
    if at == 0 {
        return Ok(Lead::First);
    }
    // Said before anything moves: what the tracks hold is guessed by their usual order
    // in a file that does not say.
    if !said {
        mp4::sounds_mark_in(&mut file, length, &held)?;
    }
    let length = file.metadata()?.len();
    edit_moov(&mut file, length, |moov| {
        bring_first(moov, at)?;
        turn_on_first_sound_track(moov);
        turn_off_extra_sound_tracks(moov);
        Ok(())
    })?;
    held[..=at].rotate_right(1);
    mp4::sounds_mark_in(&mut file, length, &held)?;
    file.set_modified(details.modified()?)?;
    Ok(Lead::First)
}

/// Marks the first sound track of a file just written as the one to play, however the
/// others were marked, and the rest off, as `lead` leaves them.
pub fn play_first(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let length = file.metadata()?.len();
    edit_moov(&mut file, length, |moov| {
        turn_on_first_sound_track(moov);
        turn_off_extra_sound_tracks(moov);
        Ok(())
    })?;
    Ok(())
}

/// As `play_first_sound_track_only`, of a file just written: it is whole and plays
/// either way, so a failure is said and is not a failure of whatever wrote the file.
pub fn settle(path: &Path) {
    if let Err(e) = play_first_sound_track_only(path) {
        eprintln!("every sound track is marked to play at once: {e}");
    }
}

/// Marks every sound track after the first as off by default, and as less sound a second
/// than the first, which is what Windows' own players choose by. True when the file
/// changed. The file keeps its date: a clip's place among the others is by when it was
/// saved.
pub fn play_first_sound_track_only(path: &Path) -> io::Result<bool> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let details = file.metadata()?;
    let changed = edit_moov(&mut file, details.len(), |moov| {
        turn_off_extra_sound_tracks(moov);
        Ok(())
    })?;
    if changed {
        file.set_modified(details.modified()?)?;
    }
    Ok(changed)
}

/// Puts the contents of the file's `moov` box through `change`, which leaves them as long
/// as they were, and writes them back where they are. True when they changed.
fn edit_moov(
    file: &mut File,
    length: u64,
    change: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
) -> io::Result<bool> {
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
            let before = moov.clone();
            change(&mut moov)?;
            if moov == before {
                return Ok(false);
            }
            if moov.len() != before.len() {
                return Err(io::Error::other("the tracks' descriptions changed length"));
            }
            file.seek(SeekFrom::Start(at + start))?;
            file.write_all(&moov)?;
            return Ok(true);
        }
        at += size;
    }
    Ok(false)
}

/// The contents of each sound track's box in the contents of a `moov` box.
fn sound_tracks(moov: &[u8]) -> Vec<Range<usize>> {
    boxes(moov, b"trak")
        .filter(|track| {
            let inside = &moov[track.clone()];
            boxes(inside, b"mdia").any(|media| {
                boxes(&inside[media.clone()], b"hdlr").any(|handler| {
                    // Version and flags, four unused bytes, then what the track holds.
                    inside[media.clone()][handler].get(8..12) == Some(b"soun")
                })
            })
        })
        .collect()
}

/// Moves the `at`th sound track of a `moov` box's contents before the other sound tracks,
/// which keep their order. Everything else stays in its place among the boxes.
fn bring_first(moov: &mut Vec<u8>, at: usize) -> io::Result<()> {
    let wrong = |what| io::Error::new(io::ErrorKind::InvalidData, what);
    let mut tracks = Vec::new();
    for track in sound_tracks(moov) {
        // The box with its header: its length and its name, 8 bytes, or 16 for a box that
        // says its length in the longer way.
        let start = if &moov[track.start - 4..track.start] == b"trak" {
            track.start - 8
        } else {
            track.start - 16
        };
        // One that runs "to the end" could be nowhere but last.
        if moov[start..start + 4] == [0; 4] {
            return Err(wrong("a track does not say its length"));
        }
        tracks.push(start..track.end);
    }
    if at >= tracks.len() {
        return Err(wrong("there is no such sound track"));
    }
    let mut order = tracks.clone();
    order[..=at].rotate_right(1);
    let mut made = Vec::with_capacity(moov.len());
    let mut from = 0;
    for (place, track) in tracks.iter().zip(order) {
        made.extend_from_slice(&moov[from..place.start]);
        made.extend_from_slice(&moov[track]);
        from = place.end;
    }
    made.extend_from_slice(&moov[from..]);
    *moov = made;
    Ok(())
}

/// Marks the first sound track in a `moov` box's contents on, and has it say it holds as
/// much sound a second as any other says: a microphone's track says half what a mix does,
/// and Windows' own players would pass it over.
fn turn_on_first_sound_track(moov: &mut [u8]) {
    let tracks = sound_tracks(moov);
    let Some(first) = tracks.first().cloned() else {
        return;
    };
    let mut most = [0; 2];
    for track in tracks {
        let inside = &moov[track];
        for at in stated_rates(inside) {
            let says = read_rates(&inside[at..]);
            most = [most[0].max(says[0]), most[1].max(says[1])];
        }
    }
    for at in stated_rates(&moov[first.clone()]) {
        let at = first.start + at;
        moov[at..at + 4].copy_from_slice(&most[0].to_be_bytes());
        moov[at + 4..at + 8].copy_from_slice(&most[1].to_be_bytes());
    }
    let header = boxes(&moov[first.clone()], b"tkhd").next();
    if let Some(flags) = header.and_then(|header| moov[first][header].get_mut(3)) {
        *flags |= 1;
    }
}

/// Works on the contents of a `moov` box. Returns how many tracks it turned off.
fn turn_off_extra_sound_tracks(moov: &mut [u8]) -> usize {
    let mut seen = 0;
    let mut turned_off = 0;
    // What the first sound track says it holds a second: at most, and on average.
    let mut first = None;
    for track in sound_tracks(moov) {
        let inside = &moov[track.clone()];
        seen += 1;
        let rates = stated_rates(inside);
        if seen == 1 {
            first = rates.first().map(|&at| read_rates(&inside[at..]));
            continue;
        }
        if let Some(first) = first {
            for at in rates {
                say_less_than(&mut moov[track.start + at..], first);
            }
        }
        let inside = &moov[track.clone()];
        let header = boxes(inside, b"tkhd").next();
        // One byte of version, three of flags; "on" is the lowest bit of the last.
        if let Some(flags) = header.and_then(|header| moov[track][header].get_mut(3)) {
            *flags &= !1;
            turned_off += 1;
        }
    }
    turned_off
}

/// Where in a sound track's contents it says how much sound it holds a second, as the
/// two numbers that follow each other there: at most, then on average. The `esds` box's
/// first, then any `btrt` box's. Empty for a track that says nowhere we know.
fn stated_rates(track: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut esds = None;
    let mut btrt = None;
    let within = |outer: Range<usize>, inner: Range<usize>| {
        outer.start + inner.start..outer.start + inner.end
    };
    for media in boxes(track, b"mdia") {
        for information in boxes(&track[media.clone()], b"minf") {
            let information = within(media.clone(), information);
            for table in boxes(&track[information.clone()], b"stbl") {
                let table = within(information.clone(), table);
                for described in boxes(&track[table.clone()], b"stsd") {
                    let described = within(table.clone(), described);
                    // Version and flags, then how many descriptions follow.
                    let Some(entries) = described.start.checked_add(8) else {
                        continue;
                    };
                    if entries > described.end {
                        continue;
                    }
                    for entry in boxes(&track[entries..described.end], b"mp4a") {
                        let entry = within(entries..described.end, entry);
                        // Six unused bytes, a reference, then the version of what follows
                        // and its 20 bytes, 16 more for version 1 and 36 for version 2.
                        let Some(version) = track.get(entry.start + 8..entry.start + 10) else {
                            continue;
                        };
                        let extra = match u16::from_be_bytes([version[0], version[1]]) {
                            0 => 0,
                            1 => 16,
                            2 => 36,
                            _ => continue,
                        };
                        let inner = entry.start + 28 + extra;
                        if inner > entry.end {
                            continue;
                        }
                        for (kind, at) in [(b"esds", &mut esds), (b"btrt", &mut btrt)] {
                            if let Some(found) = boxes(&track[inner..entry.end], kind).next() {
                                *at = Some(within(inner..entry.end, found));
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(esds) = esds
        && let Some(at) = rates_in_esds(&track[esds.clone()])
    {
        found.push(esds.start + at);
    }
    // Its room for what the decoder may keep, then the two.
    if let Some(btrt) = btrt
        && btrt.len() >= 12
    {
        found.push(btrt.start + 4);
    }
    found
}

/// Where in an `esds` box's contents its two numbers of sound a second are: past its
/// version and flags, inside the description of the stream (tag 3), inside the
/// description of its decoder (tag 4), past what kind of sound it is and the room the
/// decoder needs.
fn rates_in_esds(esds: &[u8]) -> Option<usize> {
    // A tag, then its length in one to four bytes, each but the last with its top bit set.
    let past_tag = |at: usize, tag: u8| -> Option<usize> {
        if *esds.get(at)? != tag {
            return None;
        }
        let mut at = at + 1;
        for _ in 0..4 {
            let byte = *esds.get(at)?;
            at += 1;
            if byte & 0x80 == 0 {
                return Some(at);
            }
        }
        None
    };
    let mut at = past_tag(4, 3)?;
    // The stream's number, then what more it says, each by a bit.
    let flags = *esds.get(at + 2)?;
    at += 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + usize::from(*esds.get(at)?);
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    let at = past_tag(at, 4)? + 5;
    (at + 8 <= esds.len()).then_some(at)
}

fn read_rates(at: &[u8]) -> [u32; 2] {
    let number = |from: usize| u32::from_be_bytes(at[from..from + 4].try_into().unwrap());
    [number(0), number(4)]
}

/// Has the two numbers at the start of `at` say less than `first`'s, by a whole
/// thousand: Windows compares them in thousands, so 192001 is no more than 192000. A
/// number already less, and one where the first says nothing (0), is left as it is.
fn say_less_than(at: &mut [u8], first: [u32; 2]) {
    let now = read_rates(at);
    for (n, (now, first)) in now.into_iter().zip(first).enumerate() {
        let thousands = first / 1000;
        if thousands < 2 || now / 1000 < thousands {
            continue;
        }
        let less = (thousands - 1) * 1000;
        at[n * 4..n * 4 + 4].copy_from_slice(&less.to_be_bytes());
    }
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
        assert_eq!(layout(PC | MIC), [PC | MIC, PC, MIC]);
        assert_eq!(layout(PC), [PC]);
        assert_eq!(layout(GAME), [GAME]);
        assert_eq!(layout(MIC), [MIC]);
        assert!(layout(0).is_empty());
    }

    #[test]
    fn three_sounds_make_four_tracks_all_of_them_first() {
        let all = PC | MIC | DISCORD;
        assert_eq!(layout(all), [all, PC, MIC, DISCORD]);
        assert_eq!(layout(PC | DISCORD), [PC | DISCORD, PC, DISCORD]);
        assert_eq!(layout(MIC | DISCORD), [MIC | DISCORD, MIC, DISCORD]);
        assert_eq!(layout(DISCORD), [DISCORD]);
        assert_eq!(
            layout(GAME | MIC | DISCORD),
            [GAME | MIC | DISCORD, GAME, MIC, DISCORD]
        );
    }

    #[test]
    fn all_pc_and_game_only_never_mix_together() {
        // The default mix holds PC (which already contains the game), never PC | GAME.
        assert_eq!(
            layout(PC | GAME | MIC | DISCORD),
            [PC | MIC | DISCORD, PC, GAME, MIC, DISCORD]
        );
        assert_eq!(layout(PC | GAME | MIC), [PC | MIC, PC, GAME, MIC]);
        assert_eq!(
            layout(PC | GAME | DISCORD),
            [PC | DISCORD, PC, GAME, DISCORD]
        );
        // With neither mic nor Discord, PC alone is already the default mix.
        assert_eq!(layout(PC | GAME), [PC, GAME]);
    }

    #[test]
    fn a_clip_from_before_files_said_is_the_game_and_the_microphone() {
        assert_eq!(held(3, None), Some(layout(PC | MIC)));
        assert_eq!(held(1, None), None);
        let marked = layout(PC | DISCORD);
        assert_eq!(held(3, Some(marked.clone())), Some(marked));
        // Four or seven can only be all three, should a file not say.
        let all = PC | MIC | DISCORD;
        assert_eq!(held(4, None), Some(layout(all)));
        assert_eq!(
            held(7, None),
            Some(vec![
                all,
                PC | MIC,
                PC | DISCORD,
                MIC | DISCORD,
                PC,
                MIC,
                DISCORD
            ])
        );
        // A mark that does not fit the file is not believed.
        assert_eq!(held(5, Some(layout(PC | MIC))), None);
    }

    #[test]
    fn the_tracks_heard_hold_what_is_not_muted() {
        let what = |held: &[u8], muted| {
            heard(held, muted).map(|tracks| tracks.iter().map(|at| held[*at]).collect::<Vec<_>>())
        };
        let four = layout(PC | MIC | DISCORD);
        assert_eq!(heard(&four, 0), Some(vec![0]));
        // Two left are their own tracks played together.
        assert_eq!(what(&four, DISCORD), Some(vec![PC, MIC]));
        assert_eq!(what(&four, PC), Some(vec![MIC, DISCORD]));
        assert_eq!(what(&four, PC | MIC), Some(vec![DISCORD]));
        assert_eq!(heard(&four, PC | MIC | DISCORD), None);
        // A clip of seven has every choice ready made, and plays it alone.
        let seven = every_way(PC | MIC | DISCORD);
        assert_eq!(what(&seven, DISCORD), Some(vec![PC | MIC]));
        assert_eq!(what(&seven, PC), Some(vec![MIC | DISCORD]));
        assert_eq!(what(&seven, PC | MIC), Some(vec![DISCORD]));
        // A clip of five (All audio + Game only + Mic + Discord).
        let five = layout(PC | GAME | MIC | DISCORD);
        assert_eq!(heard(&five, 0), Some(vec![0]));
        assert_eq!(what(&five, GAME), Some(vec![GAME, MIC, DISCORD]));
        assert_eq!(what(&five, GAME | DISCORD), Some(vec![GAME, MIC]));
        assert_eq!(what(&five, GAME | MIC | DISCORD), Some(vec![GAME]));
        assert_eq!(what(&five, PC), Some(vec![MIC, DISCORD]));
        assert_eq!(heard(&five, PC | MIC | DISCORD), None);
        assert_eq!(what(&five, MIC | DISCORD), Some(vec![PC]));
        // A clip of two (All audio + Game only, no mic or Discord).
        let two = layout(PC | GAME);
        assert_eq!(what(&two, 0), Some(vec![PC]));
        assert_eq!(what(&two, GAME), Some(vec![GAME]));
        assert_eq!(heard(&two, PC), None);
        // A clip recorded in Game Only mode (only GAME, no PC): muting PC mutes game.
        let game_only = layout(GAME | MIC | DISCORD);
        assert_eq!(heard(&game_only, 0), Some(vec![0]));
        assert_eq!(what(&game_only, PC), Some(vec![MIC, DISCORD]));
        assert_eq!(what(&game_only, MIC | DISCORD), Some(vec![GAME]));
        // Muting a sound the clip does not have changes nothing.
        let three = layout(PC | MIC);
        assert_eq!(heard(&three, DISCORD), Some(vec![0]));
        assert_eq!(heard(&three, MIC | DISCORD), Some(vec![1]));
        assert_eq!(heard(&three, PC | MIC), None);
        assert_eq!(sounds(&three), PC | MIC);
        // What cannot be made of the tracks is not guessed at.
        assert_eq!(
            heard(&[PC | MIC | DISCORD, PC | MIC], DISCORD),
            Some(vec![1])
        );
        assert_eq!(heard(&[PC | MIC | DISCORD, PC | MIC], PC), None);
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

    /// An `esds` box's contents saying these two numbers, its lengths in one byte or, as
    /// some writers do, in four.
    fn esds(rates: [u32; 2], long: bool) -> Vec<u8> {
        let tagged = |tag: u8, inside: Vec<u8>| {
            let mut made = vec![tag];
            if long {
                made.extend([0x80, 0x80, 0x80]);
            }
            made.push(inside.len() as u8);
            made.extend(inside);
            made
        };
        let mut decoder = vec![0x40, 0x15, 0, 0, 0];
        decoder.extend(rates[0].to_be_bytes());
        decoder.extend(rates[1].to_be_bytes());
        decoder.extend(tagged(5, vec![0x11, 0x90]));
        let mut stream = vec![0, 1, 0];
        stream.extend(tagged(4, decoder));
        stream.extend(tagged(6, vec![2]));
        [vec![0; 4], tagged(3, stream)].concat()
    }

    /// A sound track that is on and says these numbers in its `esds`, and in a `btrt` too
    /// when given one.
    fn rated(rates: [u32; 2], btrt: Option<[u32; 2]>, long: bool) -> Vec<u8> {
        let header = make(b"tkhd", &[0, 0, 0, 7, 9, 9, 9, 9]);
        let mut handler = vec![0; 8];
        handler.extend_from_slice(b"soun");
        let mut entry = vec![0, 0, 0, 0, 0, 0, 0, 1];
        entry.extend([0; 20]);
        entry.extend(make(b"esds", &esds(rates, long)));
        if let Some(btrt) = btrt {
            let mut inside = 6144u32.to_be_bytes().to_vec();
            inside.extend(btrt[0].to_be_bytes());
            inside.extend(btrt[1].to_be_bytes());
            entry.extend(make(b"btrt", &inside));
        }
        let described = [vec![0, 0, 0, 0, 0, 0, 0, 1], make(b"mp4a", &entry)].concat();
        let table = make(b"stbl", &make(b"stsd", &described));
        let media = [make(b"hdlr", &handler), make(b"minf", &table)].concat();
        make(b"trak", &[header, make(b"mdia", &media)].concat())
    }

    /// What each track in a `moov`'s contents says it holds a second, every place it says.
    fn rates(moov: &[u8]) -> Vec<Vec<[u32; 2]>> {
        boxes(moov, b"trak")
            .map(|track| {
                let inside = &moov[track];
                stated_rates(inside)
                    .into_iter()
                    .map(|at| read_rates(&inside[at..]))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn every_track_but_the_first_says_it_holds_less_a_second() {
        // As Windows' writer leaves a clip of four: the mix and the game's sound alike.
        let mut moov = [
            track(b"vide"),
            rated([192_000; 2], None, false),
            rated([192_000; 2], None, false),
            rated([96_000; 2], None, false),
            rated([96_000; 2], None, false),
        ]
        .concat();
        assert_eq!(turn_off_extra_sound_tracks(&mut moov), 3);
        assert_eq!(
            rates(&moov),
            [
                vec![],
                vec![[192_000; 2]],
                vec![[191_000; 2]],
                vec![[96_000; 2]],
                vec![[96_000; 2]]
            ]
        );
        assert_eq!(on(&moov), [true, true, false, false, false]);
        // A second time changes nothing.
        let once = moov.clone();
        turn_off_extra_sound_tracks(&mut moov);
        assert_eq!(moov, once);
    }

    #[test]
    fn a_track_that_says_more_than_the_first_is_brought_under_it_everywhere_it_says() {
        // As ffmpeg writes: what was measured, in both boxes, and in the long lengths.
        let first = [192_000, 190_522];
        let mut moov = [
            rated(first, Some(first), true),
            rated([192_090; 2], Some([192_090; 2]), true),
            rated([96_439; 2], Some([96_439; 2]), true),
        ]
        .concat();
        turn_off_extra_sound_tracks(&mut moov);
        assert_eq!(
            rates(&moov),
            [
                vec![first, first],
                vec![[191_000, 189_000]; 2],
                vec![[96_439; 2]; 2]
            ]
        );
    }

    #[test]
    fn a_first_track_that_says_nothing_leaves_the_others_as_they_are() {
        let mut moov = [rated([0; 2], None, false), rated([192_000; 2], None, false)].concat();
        turn_off_extra_sound_tracks(&mut moov);
        assert_eq!(rates(&moov), [vec![[0; 2]], vec![[192_000; 2]]]);
        assert_eq!(on(&moov), [true, false]);
    }

    #[test]
    fn an_esds_that_is_cut_short_is_not_read() {
        let whole = esds([192_000; 2], false);
        assert!(rates_in_esds(&whole).is_some());
        for length in 0..whole.len() - 4 {
            // Cut before the second number ends, there are not two numbers to read.
            let cut = &whole[..length];
            if let Some(at) = rates_in_esds(cut) {
                assert!(at + 8 <= cut.len());
            }
        }
    }

    /// Makes every clip and recording under `ECHO_SETTLE_FOLDER` play its first sound
    /// track in other players, as a clip saved now does: a library from before that.
    /// Each file keeps its length and its date; one being written (`.partial`) is skipped.
    /// `ECHO_SETTLE_FOLDER=<folder> cargo test -p echo-core settle_a_folder -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn settle_a_folder() {
        let folder = std::path::PathBuf::from(std::env::var("ECHO_SETTLE_FOLDER").unwrap());
        let mut folders = vec![folder];
        let (mut changed, mut alike, mut failed) = (0, 0, 0);
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                if path
                    .extension()
                    .is_none_or(|kind| !kind.eq_ignore_ascii_case("mp4"))
                {
                    continue;
                }
                let before = std::fs::metadata(&path).unwrap();
                match play_first_sound_track_only(&path) {
                    Ok(true) => changed += 1,
                    Ok(false) => alike += 1,
                    Err(e) => {
                        failed += 1;
                        println!("left as it was: {} ({e})", path.display());
                        continue;
                    }
                }
                let after = std::fs::metadata(&path).unwrap();
                assert_eq!(after.len(), before.len(), "{}", path.display());
                assert_eq!(
                    after.modified().unwrap(),
                    before.modified().unwrap(),
                    "{}",
                    path.display()
                );
            }
        }
        println!("{changed} changed, {alike} already right, {failed} left as they were");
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

    /// A clip of four sound tracks, each saying what it holds a second, as the recorder
    /// leaves one: the mix on, the rest off, and what each holds listed if `said`.
    fn four(name: &str, said: bool) -> std::path::PathBuf {
        let moov = [
            track(b"vide"),
            rated([192_000; 2], None, false),
            rated([191_000; 2], None, false),
            rated([96_000; 2], None, false),
            rated([95_000; 2], None, false),
        ]
        .concat();
        let file = [
            make(b"ftyp", b"isom"),
            make(b"mdat", &[5; 100]),
            make(b"moov", &moov),
        ]
        .concat();
        let path =
            std::env::temp_dir().join(format!("echo-lead-test-{name}-{}", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        settle(&path);
        if said {
            mp4::mark_sounds(&path, &layout(PC | MIC | DISCORD)).unwrap();
        }
        path
    }

    /// What each track of the file says it holds a second, and which are on.
    fn says(path: &Path) -> (Vec<u32>, Vec<bool>) {
        let file = std::fs::read(path).unwrap();
        let moov = &file[12 + 108 + 8..];
        let rates = rates(moov)
            .into_iter()
            .filter_map(|says| says.first().copied());
        (rates.map(|says| says[1]).collect(), on(moov))
    }

    #[test]
    fn the_track_left_by_a_mute_is_made_the_first() {
        for said in [true, false] {
            let path = four(if said { "said" } else { "unsaid" }, said);
            let then =
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
            let date = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(then).unwrap();
            drop(file);
            let mute = |byte| mp4::mark_muted(&path, mp4::Muted::from_byte(byte)).unwrap();

            // Nothing muted: the mix is first as it is.
            assert_eq!(lead(&path).unwrap(), Lead::First);
            assert!(!mp4::about(&path).out_of_place);

            // The microphone and Discord muted leave the PC's own track.
            mute(MIC | DISCORD);
            assert!(mp4::about(&path).out_of_place);
            assert_eq!(lead(&path).unwrap(), Lead::First);
            let all = PC | MIC | DISCORD;
            assert_eq!(mp4::sounds(&path), Some(vec![PC, all, MIC, DISCORD]));
            assert!(!mp4::about(&path).out_of_place);
            let (rates, on) = says(&path);
            assert_eq!(rates, [192_000, 191_000, 96_000, 95_000]);
            assert_eq!(on, [true, true, false, false, false]);
            assert_eq!(date(&path), then);

            // A microphone's track says as much as the mix did, once it is the first.
            mute(PC | DISCORD);
            assert_eq!(lead(&path).unwrap(), Lead::First);
            assert_eq!(mp4::sounds(&path), Some(vec![MIC, PC, all, DISCORD]));
            assert_eq!(says(&path).0, [192_000, 191_000, 191_000, 95_000]);
            assert_eq!(says(&path).1, [true, true, false, false, false]);

            // Heard again, the mix is the first again, however often it changes.
            for _ in 0..5 {
                mute(PC | DISCORD);
                assert_eq!(lead(&path).unwrap(), Lead::First);
                mute(0);
                assert!(mp4::about(&path).out_of_place);
                assert_eq!(lead(&path).unwrap(), Lead::First);
            }
            assert_eq!(mp4::sounds(&path).unwrap()[0], all);
            assert_eq!(says(&path).0[0], 192_000);
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn a_clip_something_has_open_is_not_touched() {
        let path = four("open", false);
        mp4::mark_muted(&path, mp4::Muted::from_byte(MIC | DISCORD)).unwrap();
        let before = std::fs::read(&path).unwrap();
        let open = File::open(&path).unwrap();
        // Windows' error for a file something else holds open.
        assert_eq!(lead(&path).unwrap_err().raw_os_error(), Some(32));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(open);
        assert_eq!(lead(&path).unwrap(), Lead::First);
        assert_eq!(mp4::sounds(&path).unwrap()[0], PC);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_mute_that_leaves_no_ready_made_track_says_what_would_make_it() {
        let path = four("missing", true);
        let before = std::fs::read(&path).unwrap();
        mp4::mark_muted(&path, mp4::Muted::from_byte(DISCORD)).unwrap();
        assert_eq!(lead(&path).unwrap(), Lead::Missing(vec![1, 2]));
        mp4::mark_muted(&path, mp4::Muted::from_byte(PC | MIC | DISCORD)).unwrap();
        assert_eq!(lead(&path).unwrap(), Lead::Missing(vec![]));
        assert!(mp4::about(&path).out_of_place);
        // Neither moved anything.
        assert_eq!(std::fs::read(&path).unwrap()[..before.len()], before);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_silent_track_holds_nothing_and_changes_nothing_of_the_rest() {
        let held = [&[0][..], &layout(PC | MIC | DISCORD)].concat();
        assert_eq!(sounds(&held), PC | MIC | DISCORD);
        assert_eq!(heard(&held, 0), Some(vec![1]));
        assert_eq!(heard(&held, DISCORD), Some(vec![2, 3]));
        assert_eq!(heard(&held, PC | MIC | DISCORD), None);
    }

    #[test]
    fn a_track_brought_first_keeps_what_is_around_it() {
        let sound = |rate| rated([rate; 2], None, false);
        let tail = make(b"udta", &[3; 9]);
        let mut moov = [
            make(b"mvhd", &[0; 20]),
            sound(1),
            track(b"vide"),
            sound(2),
            sound(3),
            tail.clone(),
        ]
        .concat();
        bring_first(&mut moov, 2).unwrap();
        let expected = [
            make(b"mvhd", &[0; 20]),
            sound(3),
            track(b"vide"),
            sound(1),
            sound(2),
            tail,
        ]
        .concat();
        assert_eq!(moov, expected);
        assert!(bring_first(&mut moov, 3).is_err());
        assert_eq!(moov, expected);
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
