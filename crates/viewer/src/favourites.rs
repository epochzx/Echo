//! The clips marked as favourites: a list the viewer keeps beside the settings file, one
//! clip a line, by its path inside the clip folder. Nothing is written into a clip, so a
//! clip can be marked while the player holds it open or ffmpeg reads it, and an edit
//! saved under the clip's own name (Save, a crop's Save, Replace, Restore original)
//! stays a favourite. A clip renamed or moved outside Echo is no longer one.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use echo_core::config::Config;
use gpui::{App, AppContext};

/// The favourites, each as `key` gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Favourites(HashSet<String>);

impl Favourites {
    /// What a file's text says: a clip a line, blank lines passed over.
    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_lowercase)
                .collect(),
        )
    }

    /// The text of the file, the clips in order so that it reads the same each time.
    fn written(&self) -> String {
        let mut lines: Vec<&str> = self.0.iter().map(String::as_str).collect();
        lines.sort_unstable();
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    fn has(&self, root: &Path, clip: &Path) -> bool {
        self.0.contains(&key(root, clip))
    }

    /// Marks the clip a favourite, or takes the mark away. Whether that changed anything.
    fn set(&mut self, root: &Path, clip: &Path, on: bool) -> bool {
        let key = key(root, clip);
        if on {
            self.0.insert(key)
        } else {
            self.0.remove(&key)
        }
    }
}

/// How a clip is named in the list: its path inside the clip folder, so the list still
/// holds when the whole folder is moved, or the whole path for a clip outside it. Without
/// regard to case, as Windows names files.
fn key(root: &Path, clip: &Path) -> String {
    clip.strip_prefix(root)
        .unwrap_or(clip)
        .to_string_lossy()
        .replace('/', "\\")
        .to_lowercase()
}

/// The favourites as far as they are known.
enum Known {
    /// Not asked for yet.
    Unread,
    /// The file was there and could not be read, when it was last tried, and why.
    Unreadable(Instant, String),
    Read(Favourites),
}

/// How long after a failed read the file is tried again.
const READ_AGAIN: Duration = Duration::from_secs(1);

thread_local! {
    /// Only the window's thread asks.
    static NOW: RefCell<Known> = const { RefCell::new(Known::Unread) };
}

/// The order the list was changed in, so that a write overtaken by a later one is dropped.
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// The last change written, held while one is.
static WRITTEN: Mutex<u64> = Mutex::new(0);

/// The file the favourites are kept in, beside the settings file. Not in it: the recorder
/// has no use for this, and reads that file strictly.
fn file() -> PathBuf {
    Config::folder().join("favourites.txt")
}

impl Known {
    /// The favourites, read from `file` if they have not been. Why not, if they cannot be:
    /// they are not none then, and nothing is to be written over the file.
    fn favourites(&mut self, file: &Path) -> Result<&mut Favourites, String> {
        let due = match self {
            Self::Unread => true,
            Self::Unreadable(tried, _) => tried.elapsed() >= READ_AGAIN,
            Self::Read(_) => false,
        };
        if due {
            *self = match read(file) {
                Ok(favourites) => Self::Read(favourites),
                Err(e) => {
                    eprintln!("the favourites could not be read: {e}");
                    Self::Unreadable(Instant::now(), e.to_string())
                }
            };
        }
        match self {
            Self::Read(favourites) => Ok(favourites),
            Self::Unreadable(_, why) => Err(why.clone()),
            Self::Unread => unreachable!("they were just read"),
        }
    }
}

/// Whether the clip at `clip`, in the library whose clip folder is `root`, is a favourite.
pub fn is(root: &Path, clip: &Path) -> bool {
    NOW.with_borrow_mut(|now| {
        now.favourites(&file())
            .is_ok_and(|favourites| favourites.has(root, clip))
    })
}

/// Marks the clip a favourite, or takes the mark away, and writes the list down off the
/// window's thread. Why not, if the list there is cannot be read: it is left as it is.
pub fn set(root: &Path, clip: &Path, on: bool, cx: &App) -> Result<(), String> {
    let changed = NOW.with_borrow_mut(|now| {
        now.favourites(&file())
            .map(|favourites| favourites.set(root, clip, on).then(|| favourites.written()))
    })?;
    let Some(text) = changed else {
        return Ok(());
    };
    let change = CHANGES.fetch_add(1, Ordering::Relaxed) + 1;
    cx.background_spawn(async move {
        let mut written = WRITTEN.lock().unwrap_or_else(|held| held.into_inner());
        if change <= *written {
            return;
        }
        if let Err(e) = keep(&text, &file()) {
            eprintln!("the favourites were not kept: {e}");
        }
        *written = change;
    })
    .detach();
    Ok(())
}

/// What `file` says the favourites are: none if it is not there. A line that is not text
/// names no clip, and takes none of the others with it.
fn read(file: &Path) -> io::Result<Favourites> {
    match fs::read(file) {
        Ok(text) => Ok(Favourites::parse(&String::from_utf8_lossy(&text))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Favourites::default()),
        Err(e) => Err(e),
    }
}

/// Writes the list's `text` into `file`, making its folder if need be. Written beside it
/// first, so a write cut short leaves the list as it was.
fn keep(text: &str, file: &Path) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let beside = file.with_extension("txt.partial");
    fs::write(&beside, text)?;
    fs::rename(&beside, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_is_named_by_its_place_in_the_clip_folder() {
        let root = Path::new(r"D:\Echo");
        assert_eq!(
            key(root, Path::new(r"D:\Echo\Clips\Wardogs\Echo 1.mp4")),
            r"clips\wardogs\echo 1.mp4"
        );
        // Outside it, by its whole path.
        assert_eq!(
            key(root, Path::new(r"E:\Elsewhere\Echo 1.mp4")),
            r"e:\elsewhere\echo 1.mp4"
        );
    }

    #[test]
    fn marking_a_clip_twice_changes_nothing_the_second_time() {
        let root = Path::new(r"D:\Echo");
        let clip = Path::new(r"D:\Echo\Clips\Wardogs\Echo 1.mp4");
        let mut favourites = Favourites::default();
        assert!(!favourites.has(root, clip));
        assert!(favourites.set(root, clip, true));
        assert!(!favourites.set(root, clip, true));
        assert!(favourites.has(root, clip));
        // The same clip in a clip folder moved elsewhere, and written in another case.
        assert!(favourites.has(
            Path::new(r"F:\Moved"),
            Path::new(r"F:\Moved\CLIPS\Wardogs\echo 1.MP4")
        ));
        assert!(favourites.set(root, clip, false));
        assert!(!favourites.set(root, clip, false));
        assert!(!favourites.has(root, clip));
    }

    #[test]
    fn the_favourites_are_read_as_they_were_written() {
        let root = Path::new(r"D:\Echo");
        let mut favourites = Favourites::default();
        favourites.set(root, Path::new(r"D:\Echo\Clips\B\2.mp4"), true);
        favourites.set(root, Path::new(r"D:\Echo\Clips\A\1.mp4"), true);
        let text = favourites.written();
        assert_eq!(text, "clips\\a\\1.mp4\nclips\\b\\2.mp4\n");
        assert_eq!(Favourites::parse(&text), favourites);
        assert_eq!(
            Favourites::parse("\r\n  Clips\\A\\1.mp4  \r\n\r\nclips\\b\\2.mp4"),
            favourites
        );
        assert_eq!(Favourites::default().written(), "");
    }

    #[test]
    fn favourites_kept_in_a_file_are_read_from_it() {
        // A folder of this run's own: two runs of the tests at once would otherwise
        // write and delete each other's file.
        let folder =
            std::env::temp_dir().join(format!("echo-favourites-test-{}", std::process::id()));
        let file = folder.join("favourites.txt");
        let _ = fs::remove_dir_all(&folder);
        // No file yet: no favourites.
        assert_eq!(read(&file).unwrap(), Favourites::default());
        let root = Path::new(r"D:\Echo");
        let mut favourites = Favourites::default();
        favourites.set(root, Path::new(r"D:\Echo\Clips\A\1.mp4"), true);
        keep(&favourites.written(), &file).unwrap();
        assert_eq!(read(&file).unwrap(), favourites);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_list_that_cannot_be_read_is_not_an_empty_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder =
            std::env::temp_dir().join(format!("echo-favourites-held-{}", std::process::id()));
        let file = folder.join("favourites.txt");
        let (root, clip) = (Path::new(r"D:\Echo"), Path::new(r"D:\Echo\Clips\A\1.mp4"));
        let mut kept = Favourites::default();
        kept.set(root, clip, true);
        keep(&kept.written(), &file).unwrap();

        // Held by another program, shared with none.
        let held = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();
        let mut known = Known::Unread;
        assert!(known.favourites(&file).is_err());
        drop(held);
        // Not tried again at every ask, but read once it is.
        assert!(known.favourites(&file).is_err());
        let Known::Unreadable(tried, _) = &mut known else {
            panic!("the list was read");
        };
        *tried -= READ_AGAIN;
        assert_eq!(known.favourites(&file), Ok(&mut kept));
        fs::remove_dir_all(&folder).unwrap();
    }
}
