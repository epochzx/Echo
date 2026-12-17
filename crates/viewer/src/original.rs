//! A clip as it was recorded, before an edit was saved over it. Save, a crop's Save and
//! a compression's Replace put the clip as it was in the Recycle Bin, under the name the
//! edit then takes; what is written over it says which item of the bin that was
//! (`mp4::Original`), and Restore original puts it back.
//!
//! The bin is read from its own files: on each drive, `$Recycle.Bin\<user>\` holds a
//! `$R…` file that is the item and a `$I…` record of it, which says where it was and
//! when it went. Putting it back is what Explorer's Restore does: the `$R` file renamed
//! to where it was, and its record removed.

use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use echo_core::mp4::{self, Original};

use crate::{trim, work};

/// The bin's folder at the root of every drive.
const BIN: &str = "$Recycle.Bin";
/// A record is a few hundred bytes; anything far longer is not one.
const RECORD_LIMIT: u64 = 64 * 1024;

/// An item of the Recycle Bin, as its record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binned {
    /// Where it was put in the bin from.
    pub from: PathBuf,
    /// When, as Windows counts time.
    pub deleted: u64,
    pub size: u64,
    /// The record (`$I…`) and the item itself (`$R…`).
    pub record: PathBuf,
    pub item: PathBuf,
}

impl Binned {
    /// What a clip written over this one says of it.
    pub fn said(&self) -> Original {
        Original {
            deleted: self.deleted,
            size: self.size,
            record: self.record.clone(),
        }
    }
}

/// What a `$I` record says: a version, the item's size, when it went (a `FILETIME`),
/// then the whole path it was at. Version 1 keeps the path in 260 characters; version 2,
/// from Windows 10, says first how many characters it is.
fn read_record(bytes: &[u8]) -> Option<(PathBuf, u64, u64)> {
    let number = |at: usize| Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    let (size, deleted) = (number(8)?, number(16)?);
    let path = match number(0)? {
        1 => bytes.get(24..24 + 520)?,
        2 => {
            let characters = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            bytes.get(28..28 + characters.checked_mul(2)?)?
        }
        _ => return None,
    };
    let path: Vec<u16> = path
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();
    if path.is_empty() {
        return None;
    }
    Some((
        PathBuf::from(std::ffi::OsString::from_wide(&path)),
        size,
        deleted,
    ))
}

/// The item the record at `record` is of, if it is a record and its item is there.
fn binned(record: &Path) -> Option<Binned> {
    let name = record.file_name()?.to_str()?;
    let rest = name.strip_prefix("$I")?;
    let item = record.with_file_name(format!("$R{rest}"));
    if fs::metadata(record).ok()?.len() > RECORD_LIMIT || !item.is_file() {
        return None;
    }
    let (from, size, deleted) = read_record(&fs::read(record).ok()?)?;
    Some(Binned {
        from,
        deleted,
        size,
        record: record.to_owned(),
        item,
    })
}

/// The bins `clip` may have gone to: the one on its own drive, and the one on the drive
/// its folder really is on, where that is reached through a link.
fn bins(clip: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let real = clip
        .parent()
        .and_then(|folder| fs::canonicalize(folder).ok());
    for path in [Some(clip.to_owned()), real].into_iter().flatten() {
        if let Some(root) = path.ancestors().last()
            && !roots.iter().any(|known| known == root)
        {
            roots.push(root.to_owned());
        }
    }
    // Each user has a folder of their own in a drive's bin, and only theirs can be read.
    roots
        .iter()
        .filter_map(|root| fs::read_dir(root.join(BIN)).ok())
        .flatten()
        .flatten()
        .map(|user| user.path())
        .filter(|folder| fs::read_dir(folder).is_ok())
        .collect()
}

/// Two paths name the same file as Windows records them: its case does not count.
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Every item in the bin that was put there from `clip`'s path, the first to go first.
fn binned_from(clip: &Path) -> Vec<Binned> {
    let mut found: Vec<Binned> = bins(clip)
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("$I"))
        .filter_map(|entry| binned(&entry.path()))
        .filter(|item| same_path(&item.from, clip))
        .collect();
    found.sort_by_key(|item| item.deleted);
    found
}

/// The item the clip at `clip` says is its original, if that is still in the bin and is
/// the same one.
fn named(clip: &Path, said: &Original) -> Option<Binned> {
    binned(&said.record)
        .filter(|item| same_path(&item.from, clip))
        .filter(|item| item.deleted == said.deleted && item.size == said.size)
}

/// Where the clip at `clip` as it was recorded is, if it is in the bin. A clip that says
/// is taken at its word. One edited before clips said, or whose word is out of date, is
/// taken to be the first item put in the bin from its path: every edit is saved over the
/// clip under its own name, so they are the clip as it was before each.
pub fn of(clip: &Path) -> Option<Binned> {
    let about = mp4::about(clip);
    if !about.edited() {
        return None;
    }
    if let Some(said) = mp4::original(clip)
        && let Some(item) = named(clip, &said)
    {
        return Some(item);
    }
    binned_from(clip).into_iter().next()
}

/// After `clip` went to the bin to be written over by `partial`: has `partial` say where
/// the clip as it was recorded is. That is `kept`, the original of the clip that went, if
/// it had one in the bin; otherwise the clip that went is the original, the last item put
/// in the bin from its path, of `size` bytes. Nothing is said if neither is there: the
/// clip was deleted outright (too big for the bin), and nothing can bring it back.
pub fn remember(clip: &Path, kept: Option<Binned>, size: u64, partial: &Path) {
    let original = kept.or_else(|| {
        binned_from(clip)
            .into_iter()
            .rev()
            .find(|item| item.size == size)
    });
    if let Some(original) = original
        && let Err(e) = mp4::mark_original(partial, &original.said())
    {
        eprintln!("the clip does not say where its original is: {e}");
    }
}

/// Puts the clip at `clip` back as it was recorded, from the Recycle Bin, and the clip
/// as it is in the bin in its place, so nothing is lost. Nothing must hold the clip open.
/// If the original cannot be put back, the clip stays as it is and the bin as it was.
///
/// An original a restore that was cut short had already taken out of the bin is beside the
/// clip, and is what is put back: it is in no bin to be found.
pub fn restore(clip: &Path) -> Result<(), trim::Problem> {
    let _work = work::begin();
    let aside = aside(clip);
    if aside.is_file() {
        trim::recycle_when_let_go(clip)
            .map_err(|e| format!("the clip could not be put in the Recycle Bin: {e}"))?;
        return name_again(&aside, clip);
    }
    let original = of(clip).ok_or("its original is not in the Recycle Bin.")?;
    put_back(clip, &original)
}

/// Where a clip's original is between leaving the bin and being given the clip's name.
fn aside(clip: &Path) -> PathBuf {
    clip.with_extension("mp4.restoring")
}

/// Gives the original at `aside` the name of `clip`, which has gone to the bin.
fn name_again(aside: &Path, clip: &Path) -> Result<(), trim::Problem> {
    fs::rename(aside, clip).map_err(|e| {
        format!(
            "the clip is in the Recycle Bin, and its original is at {} but could not be \
             given its name: {e}",
            aside.display()
        )
        .into()
    })
}

/// Puts the item `original` back at `clip`, sending what is there to the bin.
fn put_back(clip: &Path, original: &Binned) -> Result<(), trim::Problem> {
    // Out of the bin first, beside the clip under a name no clip has, so that nothing is
    // in the bin's way and nothing waits on the clip's name.
    let aside = aside(clip);
    if aside.exists() {
        return Err(format!("{} is in the way", aside.display()).into());
    }
    fs::rename(&original.item, &aside)
        .map_err(|e| format!("it could not be taken out of the Recycle Bin: {e}"))?;
    if let Err(e) = trim::recycle_when_let_go(clip) {
        return Err(match fs::rename(&aside, &original.item) {
            Ok(()) => format!("the clip could not be put in the Recycle Bin: {e}"),
            Err(back) => format!(
                "the clip could not be put in the Recycle Bin ({e}), and its original is at \
                 {} but could not be put back in the bin: {back}",
                aside.display()
            ),
        }
        .into());
    }
    name_again(&aside, clip)?;
    // The item is out of the bin: its record goes, as Explorer's Restore does.
    if let Err(e) = fs::remove_file(&original.record) {
        eprintln!("the Recycle Bin's record of the original stays: {e}");
    }
    Ok(())
}

/// A record as Windows 10 and later writes one, for the tests.
#[cfg(test)]
fn record(from: &Path, size: u64, deleted: u64) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 2u64.to_le_bytes().to_vec();
    bytes.extend(size.to_le_bytes());
    bytes.extend(deleted.to_le_bytes());
    bytes.extend((path.len() as u32).to_le_bytes());
    bytes.extend(path.iter().flat_map(|unit| unit.to_le_bytes()));
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_record_of_either_version() {
        let from = Path::new(r"D:\Echo\Clips\Wardogs\Wardogs 2026-12-12 20-33-10.mp4");
        assert_eq!(
            read_record(&record(from, 1234, 99)),
            Some((from.to_owned(), 1234, 99))
        );
        // Version 1 keeps the path in 260 characters, ended by a zero.
        let mut old = 1u64.to_le_bytes().to_vec();
        old.extend(1234u64.to_le_bytes());
        old.extend(99u64.to_le_bytes());
        let mut path: Vec<u16> = from.to_string_lossy().encode_utf16().collect();
        path.resize(260, 0);
        old.extend(path.iter().flat_map(|unit| unit.to_le_bytes()));
        assert_eq!(read_record(&old), Some((from.to_owned(), 1234, 99)));
        // Anything else is not one.
        assert_eq!(read_record(&old[..30]), None);
        assert_eq!(read_record(&[3; 600]), None);
    }

    #[test]
    fn an_item_is_its_record_and_the_file_beside_it() {
        let folder = std::env::temp_dir().join("echo-bin-test");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let from = Path::new(r"D:\Echo\Clips\Wardogs\clip.mp4");
        let record_file = folder.join("$IAB12CD.mp4");
        fs::write(&record_file, record(from, 5, 7)).unwrap();
        // Without its item it is no item.
        assert_eq!(binned(&record_file), None);
        fs::write(folder.join("$RAB12CD.mp4"), "12345").unwrap();
        let item = binned(&record_file).unwrap();
        assert_eq!(item.from, from);
        assert_eq!(item.item, folder.join("$RAB12CD.mp4"));
        assert_eq!(item.said().record, record_file);
        // What a clip says of it names it only while it is the same one.
        let mut said = item.said();
        assert_eq!(named(from, &said), Some(item.clone()));
        assert_eq!(
            named(Path::new(r"d:\echo\clips\wardogs\CLIP.mp4"), &said),
            Some(item)
        );
        said.deleted += 1;
        assert_eq!(named(from, &said), None);
        fs::remove_dir_all(folder).unwrap();
    }

    /// Leaves one item in the Recycle Bin (`echo-cut-short-test.mp4`).
    #[test]
    #[ignore = "puts a file in the Recycle Bin"]
    fn a_restore_cut_short_is_taken_up_by_the_next() {
        let clip = std::env::temp_dir().join("echo-cut-short-test.mp4");
        fs::write(&clip, "a test file from Echo: cut").unwrap();
        fs::write(aside(&clip), "a test file from Echo: recorded").unwrap();
        restore(&clip).unwrap();
        assert_eq!(
            fs::read_to_string(&clip).unwrap(),
            "a test file from Echo: recorded"
        );
        assert!(!aside(&clip).exists());
        fs::remove_file(&clip).unwrap();
    }

    /// Puts clips in the Recycle Bin and brings the first back, leaving two items there
    /// (`echo-restore-test.mp4`): `cargo test -p echo-viewer restore -- --ignored`.
    #[test]
    #[ignore = "puts files in the Recycle Bin"]
    fn the_first_clip_comes_back_from_the_bin_and_the_last_goes_there() {
        let clip = std::env::temp_dir().join("echo-restore-test.mp4");
        let write = |text: &str| fs::write(&clip, format!("a test file from Echo: {text}"));
        // Recorded, then two edits saved over it, each sending the one before to the bin.
        write("recorded").unwrap();
        let size = fs::metadata(&clip).unwrap().len();
        crate::files::recycle(&clip).unwrap();
        write("cut").unwrap();
        let partial = clip.with_extension("mp4.partial");
        fs::write(&partial, []).unwrap();
        remember(&clip, None, size, &partial);
        let first = mp4::original(&partial).expect("the cut says where its original is");
        let _ = fs::remove_file(&partial);
        crate::files::recycle(&clip).unwrap();
        write("cut again").unwrap();

        // The cut said which: the first, of the two from this path (a run before may have
        // left more).
        assert!(binned_from(&clip).len() >= 2);
        let original = named(&clip, &first).expect("the original is in the bin");
        put_back(&clip, &original).unwrap();
        assert!(!original.record.exists());
        assert_eq!(
            fs::read_to_string(&clip).unwrap(),
            "a test file from Echo: recorded"
        );
        assert!(binned_from(&clip).iter().all(|item| item.said() != first));
        fs::remove_file(&clip).unwrap();
    }
}
