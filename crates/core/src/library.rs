//! Where clips live. The clip folder holds a `Clips` folder with one folder per game in
//! it, `<clip folder>\Clips\<Game>\<clip>.mp4`, and a `Recordings` folder laid out the
//! same for the sessions recorded whole. The gallery lists both as one. Its pictures of
//! them are the app's own and are kept with its settings, out of the clip folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::Config;
use crate::mp4;

/// How many more times a finished file another program has open is tried for its name, and
/// how far apart.
const NAME_TRIES: u32 = 20;
const NAME_WAIT: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    root: PathBuf,
    thumbnails: PathBuf,
}

impl Library {
    /// The library whose clip folder is `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            thumbnails: Config::folder().join("Thumbnails"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder holding every game's folder of clips.
    fn games_dir(&self) -> PathBuf {
        self.root.join("Clips")
    }

    /// The folder holding every game's folder of recordings.
    fn recordings_root(&self) -> PathBuf {
        self.root.join("Recordings")
    }

    /// The folders holding a folder per game: the clips', then the recordings'.
    pub fn kinds(&self) -> [PathBuf; 2] {
        [self.games_dir(), self.recordings_root()]
    }

    /// Makes the `Clips` and `Recordings` folders where they are not there yet, so the
    /// clip folder shows both before anything is saved in either.
    pub fn make_folders(&self) -> io::Result<()> {
        self.kinds().iter().try_for_each(fs::create_dir_all)
    }

    /// The folder holding one game's clips.
    pub fn clips_dir(&self, game: &str) -> PathBuf {
        self.games_dir().join(folder_name(game))
    }

    /// The folder holding one game's recordings.
    pub fn recordings_dir(&self, game: &str) -> PathBuf {
        self.recordings_root().join(folder_name(game))
    }

    /// Where the gallery's pictures are kept: beside the settings file.
    pub fn thumbnails_dir(&self) -> &Path {
        &self.thumbnails
    }

    /// Where the still picture shown for `clip` in the gallery is kept. A recording's
    /// says so in its name: a clip and a recording begun in the same second are named
    /// alike, each in its own folder.
    pub fn thumbnail_path(&self, clip: &Path) -> PathBuf {
        let mut name = clip.file_stem().unwrap_or_default().to_owned();
        if clip.starts_with(self.recordings_root()) {
            name.push(" (recording)");
        }
        name.push(".jpg");
        self.thumbnails_dir().join(name)
    }

    /// Every game with a folder of clips or recordings, by the alphabet, as its folder
    /// names it. Read from the folders that hold them, with no look inside any.
    pub fn games(&self) -> Vec<String> {
        let mut games: Vec<String> = self
            .kinds()
            .iter()
            .flat_map(|kind| entries(kind))
            .filter(|game| game.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|game| game.file_name().to_string_lossy().into_owned())
            .collect();
        games.sort_by_key(|game| game.to_lowercase());
        games.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        games
    }

    /// Every clip and recording in the library, newest first. Read from the folders
    /// alone, without opening a file, so a large library lists at once. No library yet
    /// gives no clips.
    pub fn clips(&self) -> Vec<ClipFile> {
        let mut clips = Vec::new();
        for game in self.kinds().iter().flat_map(|kind| entries(kind)) {
            if !game.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = game.file_name().to_string_lossy().into_owned();
            for file in entries(&game.path()) {
                let path = file.path();
                let is_clip = path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"));
                let Ok(details) = file.metadata() else {
                    continue;
                };
                if is_clip && details.is_file() {
                    clips.push(ClipFile {
                        path,
                        game: name.clone(),
                        size: details.len(),
                        saved: details.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    });
                }
            }
        }
        clips.sort_by(|a, b| b.saved.cmp(&a.saved).then_with(|| a.path.cmp(&b.path)));
        clips
    }

    /// Deletes clips, for good and the oldest first, until every clip and recording left
    /// takes no more than `limit` bytes, and their pictures with them. Never `kept`, the
    /// file just saved, even where it alone is past the limit. A file that cannot be
    /// deleted (open in the viewer's player, being compressed) is passed over for the
    /// next. Gives what was deleted.
    pub fn make_room(&self, limit: u64, kept: &Path) -> Vec<ClipFile> {
        to_fit(self.clips(), limit, kept, |clip| {
            fs::remove_file(&clip.path).is_ok() && {
                let _ = fs::remove_file(self.thumbnail_path(&clip.path));
                true
            }
        })
    }
}

/// The clips `delete` took, the oldest first, for the rest of `clips` (newest first, as
/// `Library::clips` gives them) to take no more than `limit` bytes. Never `kept`. One
/// `delete` could not take still counts, and the next oldest is tried.
fn to_fit(
    clips: Vec<ClipFile>,
    limit: u64,
    kept: &Path,
    mut delete: impl FnMut(&ClipFile) -> bool,
) -> Vec<ClipFile> {
    let mut taken: u64 = clips.iter().map(|clip| clip.size).sum();
    let mut deleted = Vec::new();
    for clip in clips.into_iter().rev() {
        if taken <= limit {
            break;
        }
        if clip.path != kept && delete(&clip) {
            taken -= clip.size;
            deleted.push(clip);
        }
    }
    deleted
}

/// The drive a folder is on, in bytes: how big it is and how much of it is free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drive {
    pub total: u64,
    pub free: u64,
}

/// The drive `folder` is on, asked of the nearest folder up from it that is there: a
/// clip folder not made yet is on its parent's drive. None where Windows cannot say.
pub fn drive(folder: &Path) -> Option<Drive> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;

    let there = folder.ancestors().find(|folder| folder.is_dir())?;
    let (mut free, mut total) = (0u64, 0u64);
    unsafe {
        GetDiskFreeSpaceExW(
            &HSTRING::from(there.as_os_str()),
            Some(&raw mut free),
            Some(&raw mut total),
            None,
        )
    }
    .ok()?;
    Some(Drive { total, free })
}

/// One clip as the folders describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipFile {
    pub path: PathBuf,
    /// The folder it is filed under.
    pub game: String,
    /// Bytes.
    pub size: u64,
    /// When the file was last written.
    pub saved: SystemTime,
}

fn entries(folder: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(folder).into_iter().flatten().flatten()
}

/// The name the file at `clip` goes by while it is being written, beside where it will
/// be. It does not end in `.mp4`, so the half-made file is not listed as a clip.
pub fn unfinished(clip: &Path) -> PathBuf {
    clip.with_extension("mp4.partial")
}

impl Library {
    /// Where a clip of `game` saved at `at` goes: `<Game> yyyy-MM-dd HH-mm-ss.mp4`, which
    /// says the game and the date at a glance and sorts by time. Two clips saved in the
    /// same second get the same name here; `free_name` tells them apart.
    pub fn clip_path(&self, game: &str, at: &ClipTime) -> PathBuf {
        self.clips_dir(game).join(file_name(game, at))
    }

    /// Where a session of `game` recorded whole from `at` goes: named as a clip is, in
    /// the game's folder under `Recordings`.
    pub fn recording_path(&self, game: &str, at: &ClipTime) -> PathBuf {
        self.recordings_dir(game).join(file_name(game, at))
    }
}

/// `<Game> yyyy-MM-dd HH-mm-ss.mp4`.
fn file_name(game: &str, at: &ClipTime) -> String {
    format!(
        "{} {:04}-{:02}-{:02} {:02}-{:02}-{:02}.mp4",
        folder_name(game),
        at.year,
        at.month,
        at.day,
        at.hour,
        at.minute,
        at.second
    )
}

/// `clip`, or, when a clip by that name is there or being written, the same name with
/// " (2)", " (3)" and on after it.
pub fn free_name(clip: &Path) -> PathBuf {
    let taken = |path: &Path| path.exists() || unfinished(path).exists();
    names_for(clip)
        .find(|path| !taken(path))
        .expect("some number is free")
}

/// `clip`, then the same name with " (2)", " (3)" and on after it.
fn names_for(clip: &Path) -> impl Iterator<Item = PathBuf> {
    let stem = clip.file_stem().unwrap_or_default().to_string_lossy();
    let extension = clip.extension().unwrap_or_default().to_string_lossy();
    let numbered = (2..).map(move |n| clip.with_file_name(format!("{stem} ({n}).{extension}")));
    std::iter::once(clip.to_path_buf()).chain(numbered)
}

/// Holds a name for a file about to be written: `clip`, or the first free one after it as
/// `free_name` gives them, with its unfinished file made at once, empty, for the writer to
/// write over. Made only where none is there (`create_new`), so a name is held by one
/// writer however close together two ask: two clips saved in the same second each get
/// their own. The folder is made too.
pub fn claim(clip: &Path) -> io::Result<PathBuf> {
    if let Some(folder) = clip.parent() {
        fs::create_dir_all(folder)?;
    }
    for name in names_for(clip) {
        if name.exists() {
            continue;
        }
        match fs::File::create_new(unfinished(&name)) {
            Ok(_) => return Ok(name),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("some number is free")
}

/// Gives the finished file written as `unfinished(clip)` its name, never over a file
/// already there: one that is (put there by something else since the name was claimed)
/// sends it to the next free name instead. Gives the name it got. A file another program
/// has open for a moment, as a virus scanner has one just written, is waited for. Where it
/// cannot be given a name it is left as it is: it is whole, and no longer needs its writer.
pub fn complete(clip: &Path) -> io::Result<PathBuf> {
    let partial = unfinished(clip);
    for name in names_for(clip) {
        if name != clip && unfinished(&name).exists() {
            continue;
        }
        let mut moved = move_without_replacing(&partial, &name);
        for _ in 0..NAME_TRIES {
            if !moved.as_ref().is_err_and(in_use) {
                break;
            }
            std::thread::sleep(NAME_WAIT);
            moved = move_without_replacing(&partial, &name);
        }
        match moved {
            Ok(()) => return Ok(name),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("some number is free")
}

/// Whether `error` says another program has the file open in a way that stops this.
/// Windows refuses some of these as access denied.
fn in_use(error: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    // The code is bare from the standard library, and the low half of one from `windows`.
    error.raw_os_error().is_some_and(|code| {
        matches!(
            code & 0xFFFF,
            ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION
        )
    })
}

/// What [`Library::tidy`] did with a file that was left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tidied {
    /// It was whole, and has its name now.
    Named(PathBuf),
    /// It was no use to any player, and is gone. How many bytes it took.
    Removed(PathBuf, u64),
}

/// What a file a program left behind when it was ended part of the way was for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Left {
    /// The clip or recording that goes here, or an edit of it, written by a program that
    /// was ended before it gave the file its name.
    Unfinished(PathBuf),
    /// The clip that goes here as it was recorded, on its way back from the Recycle Bin.
    Original(PathBuf),
    /// A step on the way to another file, of no use by itself.
    Step,
}

/// What the file of this name was for, if it is one of those this app leaves.
fn left(path: &Path) -> Option<Left> {
    let name = path.file_name()?.to_str()?;
    if let Some(clip) = name.strip_suffix(".restoring") {
        return clip
            .ends_with(".mp4")
            .then(|| Left::Original(path.with_file_name(clip)));
    }
    let of = name.strip_suffix(".partial")?;
    if of.ends_with(".mp4") {
        return Some(Left::Unfinished(path.with_file_name(of)));
    }
    let numbered = |of: &str| {
        of.rsplit_once('.')
            .is_some_and(|(_, number)| number.parse::<u64>().is_ok())
    };
    (of.ends_with(".mp4.cut") || of.strip_suffix(".sound").is_some_and(numbered))
        .then_some(Left::Step)
}

/// Whether nothing has the file open, and nothing has written to it for `idle`.
fn abandoned(file: &Path, idle: Duration) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    // Opened sharing nothing, which Windows refuses while any other has it open.
    let Ok(file) = fs::File::options().read(true).share_mode(0).open(file) else {
        return false;
    };
    file.metadata()
        .and_then(|file| file.modified())
        .is_ok_and(|written| written.elapsed().is_ok_and(|since| since >= idle))
}

impl Library {
    /// Deals with the files that programs ended part of the way left among the clips: one
    /// that is whole is given its name, never over another, and one no player could open
    /// is deleted. Only those nothing has open and nothing has written to for `idle`: the
    /// viewer may be writing one now. One that cannot be read is left alone, and so is a
    /// clip's original while the clip is there (`Restore original` takes it up).
    pub fn tidy(&self, idle: Duration) -> Vec<Tidied> {
        let mut tidied = Vec::new();
        for game in self.kinds().iter().flat_map(|kind| entries(kind)) {
            if !game.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            for file in entries(&game.path()) {
                let path = file.path();
                let Some(left) = left(&path) else {
                    continue;
                };
                if !abandoned(&path, idle) {
                    continue;
                }
                let size = file.metadata().map_or(0, |file| file.len());
                let done = match left {
                    Left::Original(clip) => move_without_replacing(&path, &clip)
                        .ok()
                        .map(|()| Tidied::Named(clip)),
                    Left::Unfinished(clip) => match mp4::finished(&path) {
                        Ok(true) => complete(&clip).ok().map(Tidied::Named),
                        Ok(false) => remove(path, size),
                        Err(_) => None,
                    },
                    Left::Step => remove(path, size),
                };
                tidied.extend(done);
            }
        }
        tidied
    }
}

fn remove(path: PathBuf, size: u64) -> Option<Tidied> {
    fs::remove_file(&path)
        .is_ok()
        .then_some(Tidied::Removed(path, size))
}

/// Renames `from` to `to`, failing with `AlreadyExists` where `to` is there:
/// `fs::rename` replaces it on Windows.
fn move_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::HSTRING;

    unsafe {
        MoveFileExW(
            &HSTRING::from(from.as_os_str()),
            &HSTRING::from(to.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
    }
    .map_err(io::Error::from)
}

/// The local wall-clock moment a clip was saved, to the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

/// A game's title as a folder name: the characters Windows forbids are dropped, as are the
/// trailing dots and spaces it strips silently. A file kept for the game is named the
/// same way.
pub fn folder_name(game: &str) -> String {
    let kept: String = game
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
        .collect();
    let name = kept.trim().trim_end_matches(['.', ' ']);
    if name.is_empty() {
        "Unknown".to_owned()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_title_is_kept() {
        assert_eq!(folder_name("Battlefield 6"), "Battlefield 6");
    }

    #[test]
    fn forbidden_characters_are_dropped() {
        assert_eq!(
            folder_name("Call of Duty: Black Ops 7"),
            "Call of Duty Black Ops 7"
        );
        assert_eq!(folder_name("What?/Why*"), "WhatWhy");
    }

    #[test]
    fn trailing_dots_and_spaces_are_dropped() {
        assert_eq!(folder_name("  S.T.A.L.K.E.R. "), "S.T.A.L.K.E.R");
    }

    #[test]
    fn nothing_left_is_unknown() {
        assert_eq!(folder_name(" ?. "), "Unknown");
    }

    #[test]
    fn clip_is_named_for_its_game_and_moment() {
        let at = ClipTime {
            year: 2026,
            month: 12,
            day: 11,
            hour: 23,
            minute: 13,
            second: 7,
        };
        assert_eq!(
            Library::new(r"D:\Echo").clip_path("Battlefield 6", &at),
            Path::new(r"D:\Echo\Clips\Battlefield 6\Battlefield 6 2026-12-11 23-13-07.mp4")
        );
        // The characters Windows forbids are left out, as from the game's folder.
        assert_eq!(
            Library::new(r"D:\Echo")
                .clip_path("Call of Duty: Black Ops 7", &at)
                .file_name()
                .unwrap(),
            "Call of Duty Black Ops 7 2026-12-11 23-13-07.mp4"
        );
    }

    #[test]
    fn a_clip_saved_in_the_same_second_gets_a_number() {
        let folder =
            std::env::temp_dir().join(format!("echo-free-name-test-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("Alpha 2026-12-11 23-13-07.mp4");
        assert_eq!(free_name(&clip), clip);

        fs::write(&clip, b"first").unwrap();
        let second = folder.join("Alpha 2026-12-11 23-13-07 (2).mp4");
        assert_eq!(free_name(&clip), second);

        // One still being written holds its name too.
        fs::write(unfinished(&second), b"half written").unwrap();
        assert_eq!(
            free_name(&clip),
            folder.join("Alpha 2026-12-11 23-13-07 (3).mp4")
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_name_is_held_from_when_it_is_claimed_and_never_written_over() {
        let folder = std::env::temp_dir().join(format!("echo-claim-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let clip = folder.join("Alpha 2026-12-11 23-13-07.mp4");
        let second = folder.join("Alpha 2026-12-11 23-13-07 (2).mp4");
        // The folder is made, and the name held by its unfinished file at once.
        assert_eq!(claim(&clip).unwrap(), clip);
        assert_eq!(fs::read(unfinished(&clip)).unwrap(), b"");
        assert_eq!(free_name(&clip), second, "held for any other writer");
        assert_eq!(claim(&clip).unwrap(), second);

        // Finished, each takes its own name.
        fs::write(unfinished(&clip), b"recording").unwrap();
        assert_eq!(complete(&clip).unwrap(), clip);
        fs::write(unfinished(&second), b"clip").unwrap();
        assert_eq!(complete(&second).unwrap(), second);
        assert_eq!(fs::read(&clip).unwrap(), b"recording");
        assert_eq!(fs::read(&second).unwrap(), b"clip");
        assert!(!unfinished(&clip).exists() && !unfinished(&second).exists());

        // A file put at a name since it was held is left alone: the finished one goes to
        // the next name no one holds.
        assert_eq!(
            claim(&clip).unwrap(),
            folder.join("Alpha 2026-12-11 23-13-07 (3).mp4")
        );
        let late = folder.join("Late.mp4");
        assert_eq!(claim(&late).unwrap(), late);
        fs::write(&late, b"there first").unwrap();
        fs::write(unfinished(&late), b"late").unwrap();
        fs::write(unfinished(&folder.join("Late (2).mp4")), b"held").unwrap();
        assert_eq!(complete(&late).unwrap(), folder.join("Late (3).mp4"));
        assert_eq!(fs::read(&late).unwrap(), b"there first");
        assert_eq!(fs::read(folder.join("Late (3).mp4")).unwrap(), b"late");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_finished_file_waits_for_a_program_that_has_it_open() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = std::env::temp_dir().join(format!("echo-in-use-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let clip = claim(&folder.join("Alpha.mp4")).unwrap();
        fs::write(unfinished(&clip), b"whole").unwrap();
        // Open for reading by a program that lets nothing move it.
        let hold = || {
            fs::File::options()
                .read(true)
                .share_mode(1)
                .open(unfinished(&clip))
                .unwrap()
        };
        let held = hold();
        let letting_go = std::thread::spawn(move || {
            std::thread::sleep(NAME_WAIT * 3);
            drop(held);
        });
        assert_eq!(complete(&clip).unwrap(), clip);
        letting_go.join().unwrap();
        assert_eq!(fs::read(&clip).unwrap(), b"whole");

        // Never let go of, it keeps the name it was written under.
        fs::rename(&clip, unfinished(&clip)).unwrap();
        let held = hold();
        assert!(complete(&clip).is_err());
        drop(held);
        assert_eq!(fs::read(unfinished(&clip)).unwrap(), b"whole");
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_the_files_this_app_leaves_are_known_by_name() {
        let folder = Path::new(r"D:\Echo\Clips\Alpha");
        let of = |name: &str| left(&folder.join(name));
        let clip = folder.join("Alpha v1.2.mp4");
        assert_eq!(
            of("Alpha v1.2.mp4.partial"),
            Some(Left::Unfinished(clip.clone()))
        );
        assert_eq!(of("Alpha v1.2.mp4.restoring"), Some(Left::Original(clip)));
        assert_eq!(of("Alpha v1.2.mp4.cut.partial"), Some(Left::Step));
        assert_eq!(of("Alpha v1.2.14.sound.partial"), Some(Left::Step));
        for other in [
            "Alpha v1.2.mp4",
            "Alpha.partial",
            "Alpha.mkv.partial",
            "Alpha.sound.partial",
            "Alpha.restoring",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    #[test]
    fn what_an_ended_program_left_is_named_if_whole_and_deleted_if_not() {
        let root = std::env::temp_dir().join(format!("echo-tidy-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let library = Library::new(&root);
        let (clips, recordings) = (library.clips_dir("Alpha"), library.recordings_dir("Alpha"));
        fs::create_dir_all(&clips).unwrap();
        fs::create_dir_all(&recordings).unwrap();
        let whole = [&b"\0\0\0\x08ftyp"[..], b"\0\0\0\x08moov"].concat();
        let cut_off = b"\0\0\0\x08ftyp\x7f\0\0\0mdatframes".to_vec();
        let hour = Duration::from_secs(3600);
        let put = |path: PathBuf, holds: &[u8], old: bool| {
            fs::write(&path, holds).unwrap();
            let age = if old { hour * 2 } else { Duration::ZERO };
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - age)
                .unwrap();
            path
        };
        let saved = clips.join("saved.mp4");
        put(unfinished(&saved), &whole, true);
        let taken = put(clips.join("taken.mp4"), b"there first", true);
        put(unfinished(&taken), &whole, true);
        let killed = put(unfinished(&recordings.join("killed.mp4")), &cut_off, true);
        let claimed = put(unfinished(&recordings.join("claimed.mp4")), b"", true);
        let step = put(clips.join("a.mp4.cut.partial"), &whole, true);
        let original = clips.join("original.mp4");
        put(clips.join("original.mp4.restoring"), b"recorded", true);
        // Left alone: one written to lately, one open, and an original whose clip is there.
        let writing = put(unfinished(&clips.join("writing.mp4")), &cut_off, false);
        let open = put(unfinished(&clips.join("open.mp4")), &cut_off, true);
        let reading = fs::File::open(&open).unwrap();
        let waiting = put(clips.join("taken.mp4.restoring"), b"recorded", true);

        let mut tidied = library.tidy(hour);
        drop(reading);
        let mut expected = vec![
            Tidied::Named(saved.clone()),
            Tidied::Named(clips.join("taken (2).mp4")),
            Tidied::Named(original.clone()),
            Tidied::Removed(killed.clone(), cut_off.len() as u64),
            Tidied::Removed(claimed.clone(), 0),
            Tidied::Removed(step.clone(), whole.len() as u64),
        ];
        let by_name = |done: &Tidied| format!("{done:?}");
        tidied.sort_by_key(by_name);
        expected.sort_by_key(by_name);
        assert_eq!(tidied, expected);
        assert_eq!(fs::read(&saved).unwrap(), whole);
        assert_eq!(fs::read(&taken).unwrap(), b"there first");
        assert_eq!(fs::read(&original).unwrap(), b"recorded");
        assert!(!killed.exists() && !claimed.exists() && !step.exists());
        assert!(writing.exists() && open.exists() && waiting.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lists_clips_newest_first_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("echo-library-test-{}", std::process::id()));
        let library = Library::new(&root);
        assert!(library.clips().is_empty(), "no library yet");
        // Both folders are there before anything is saved, and making them again is fine.
        library.make_folders().unwrap();
        library.make_folders().unwrap();
        assert!(root.join("Clips").is_dir() && root.join("Recordings").is_dir());
        assert!(library.clips().is_empty() && library.games().is_empty());

        let old = library.clips_dir("Alpha").join("EchoAlpha1.mp4");
        let new = library.clips_dir("Beta Game").join("EchoBetaGame2.MP4");
        let recorded = library.recordings_dir("Gamma").join("Gamma whole.mp4");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::create_dir_all(recorded.parent().unwrap()).unwrap();
        fs::create_dir_all(library.recordings_dir("Alpha")).unwrap();
        fs::write(&old, b"12345").unwrap();
        fs::write(&new, b"123").unwrap();
        fs::write(&recorded, b"1234567").unwrap();
        fs::write(unfinished(&old), b"half written").unwrap();
        fs::write(
            root.join("Clips").join("stray.mp4"),
            b"not in a game folder",
        )
        .unwrap();
        fs::write(
            root.join("Recordings").join("stray.mp4"),
            b"not in a game folder",
        )
        .unwrap();
        let outside = root.join("Alpha");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("EchoAlpha3.mp4"), b"not under Clips").unwrap();
        let now = SystemTime::now();
        let age = |file: &Path, minutes: u64| {
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(now - std::time::Duration::from_secs(minutes * 60))
                .unwrap();
        };
        age(&old, 60);
        age(&recorded, 30);

        let clips = library.clips();
        assert_eq!(clips.len(), 3);
        assert_eq!((clips[0].path.as_path(), clips[0].size), (new.as_path(), 3));
        assert_eq!(clips[0].game, "Beta Game");
        // A recording is listed among the clips by its date, under its game.
        assert_eq!(
            (clips[1].path.as_path(), clips[1].size),
            (recorded.as_path(), 7)
        );
        assert_eq!(clips[1].game, "Gamma");
        assert_eq!((clips[2].path.as_path(), clips[2].size), (old.as_path(), 5));
        // Its games are the folders of both, each once, and not the files among them.
        assert_eq!(library.games(), ["Alpha", "Beta Game", "Gamma"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_oldest_go_until_the_rest_fit() {
        // Newest first, as the library lists them: 1 GB each, but the newest at 3.
        let clips: Vec<ClipFile> = (0..6u64)
            .map(|age| ClipFile {
                path: PathBuf::from(format!("{age}.mp4")),
                game: "Alpha".into(),
                size: if age == 0 { 3 } else { 1 },
                saved: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100 - age),
            })
            .collect();
        let names = |gone: Vec<ClipFile>| -> Vec<String> {
            gone.iter()
                .map(|clip| clip.path.display().to_string())
                .collect()
        };
        let newest = Path::new("0.mp4");
        // 8 in all: down to 5 takes the three oldest.
        assert_eq!(
            names(to_fit(clips.clone(), 5, newest, |_| true)),
            ["5.mp4", "4.mp4", "3.mp4"]
        );
        // Within the limit, nothing goes.
        assert!(to_fit(clips.clone(), 8, newest, |_| true).is_empty());
        // One that cannot be deleted is passed over for the next.
        let held = |clip: &ClipFile| clip.path != Path::new("5.mp4");
        assert_eq!(
            names(to_fit(clips.clone(), 6, newest, held)),
            ["4.mp4", "3.mp4"]
        );
        // The file just saved stays, even past the limit alone.
        assert_eq!(names(to_fit(clips.clone(), 1, newest, |_| true)).len(), 5);
        assert!(
            !names(to_fit(clips.clone(), 0, Path::new("3.mp4"), |_| true))
                .contains(&"3.mp4".to_owned())
        );
    }

    #[test]
    fn making_room_deletes_the_oldest_files() {
        let root = std::env::temp_dir().join(format!("echo-room-test-{}", std::process::id()));
        let library = Library::new(&root);
        let folder = library.clips_dir("Alpha");
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(library.recordings_dir("Alpha")).unwrap();
        let now = SystemTime::now();
        let made: Vec<PathBuf> = (0..4u64)
            .map(|age| {
                // The oldest is a recording: recordings and clips count alike.
                let folder = if age == 3 {
                    library.recordings_dir("Alpha")
                } else {
                    folder.clone()
                };
                let clip = folder.join(format!("echo-room-test-{}-{age}.mp4", std::process::id()));
                fs::write(&clip, [0u8; 10]).unwrap();
                fs::File::options()
                    .write(true)
                    .open(&clip)
                    .unwrap()
                    .set_modified(now - std::time::Duration::from_secs(age * 60))
                    .unwrap();
                clip
            })
            .collect();
        // A recording still being written is no clip and is never touched.
        fs::write(unfinished(&folder.join("Writing.mp4")), [0u8; 100]).unwrap();
        let gone = library.make_room(25, &made[0]);
        assert_eq!(
            gone.iter().map(|clip| &clip.path).collect::<Vec<_>>(),
            [&made[3], &made[2]]
        );
        assert!(made[0].exists() && made[1].exists());
        assert!(!made[2].exists() && !made[3].exists());
        assert!(unfinished(&folder.join("Writing.mp4")).exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_drive_is_found_for_a_folder_not_made_yet() {
        let here = drive(&std::env::temp_dir()).unwrap();
        assert!(here.total > 0 && here.free <= here.total);
        let later = std::env::temp_dir().join("echo-not-made").join("Clips");
        assert_eq!(drive(&later).map(|drive| drive.total), Some(here.total));
    }

    #[test]
    fn a_thumbnail_is_named_for_its_clip() {
        let library = Library::new(r"D:\Echo");
        let picture = library.thumbnail_path(Path::new(r"D:\Echo\Clips\Alpha\EchoAlpha1.mp4"));
        assert_eq!(picture, library.thumbnails_dir().join("EchoAlpha1.jpg"));
        // Kept with the settings, never in the clip folder.
        assert!(!picture.starts_with(r"D:\Echo"));
        assert_eq!(library.thumbnails_dir().parent(), Some(&*Config::folder()));
    }

    #[test]
    fn a_clip_and_a_recording_of_the_same_second_have_their_own_pictures() {
        let library = Library::new(r"D:\Echo");
        let at = ClipTime {
            year: 2026,
            month: 12,
            day: 14,
            hour: 20,
            minute: 0,
            second: 0,
        };
        let clip = library.clip_path("Alpha", &at);
        let recording = library.recording_path("Alpha", &at);
        assert_eq!(clip.file_name(), recording.file_name());
        assert_ne!(
            library.thumbnail_path(&clip),
            library.thumbnail_path(&recording)
        );
        assert_eq!(
            library.thumbnail_path(&recording),
            library
                .thumbnails_dir()
                .join("Alpha 2026-12-14 20-00-00 (recording).jpg")
        );
    }

    #[test]
    fn clips_and_recordings_sit_in_a_folder_for_their_game() {
        let library = Library::new(r"D:\Echo");
        assert_eq!(
            library.clips_dir("Battlefield 6"),
            Path::new(r"D:\Echo\Clips\Battlefield 6")
        );
        assert_eq!(
            library.recordings_dir("Battlefield 6"),
            Path::new(r"D:\Echo\Recordings\Battlefield 6")
        );
    }

    /// Counts what is in a real clip folder, by game, so the listing can be checked
    /// without a window: `ECHO_TEST_LIBRARY=<clip folder>`.
    #[test]
    #[ignore = "reads a real clip folder"]
    fn counts_the_clips_in_a_folder() {
        let folder = std::env::var("ECHO_TEST_LIBRARY").expect("ECHO_TEST_LIBRARY");
        let mut games = std::collections::BTreeMap::new();
        for clip in Library::new(folder).clips() {
            *games.entry(clip.game).or_insert(0) += 1;
        }
        println!("clips by game: {games:?}");
    }
}
