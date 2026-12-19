use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use echo_core::mp4::{self, Original};

use crate::{trim, work};

const BIN: &str = "$Recycle.Bin";
// max expected recycle bin metadata file size
const RECORD_LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binned {
    // original path before deletion
    pub from: PathBuf,
    // windows filetime
    pub deleted: u64,
    pub size: u64,
    // recycle bin metadata ($i) and payload ($r) paths
    pub record: PathBuf,
    pub item: PathBuf,
}

impl Binned {
    pub fn said(&self) -> Original {
        Original {
            deleted: self.deleted,
            size: self.size,
            record: self.record.clone(),
        }
    }
}

// parses windows $i recycle bin record (v1 fixed 260-char path, v2 length-prefixed)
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

// recycle bin dirs on clip drive and canonical target drive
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
    // skip inaccessible user sid folders
    roots
        .iter()
        .filter_map(|root| fs::read_dir(root.join(BIN)).ok())
        .flatten()
        .flatten()
        .map(|user| user.path())
        .filter(|folder| fs::read_dir(folder).is_ok())
        .collect()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

// bin entries deleted from clip path, oldest first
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

fn named(clip: &Path, said: &Original) -> Option<Binned> {
    binned(&said.record)
        .filter(|item| same_path(&item.from, clip))
        .filter(|item| item.deleted == said.deleted && item.size == said.size)
}

// finds original in bin via clip metadata, falling back to oldest matching entry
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

// tags edited clip with original bin record so restore can find it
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

// swaps clip with original from bin, resuming interrupted restores from sidecar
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

// staging path while swapping original back
fn aside(clip: &Path) -> PathBuf {
    clip.with_extension("mp4.restoring")
}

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

fn put_back(clip: &Path, original: &Binned) -> Result<(), trim::Problem> {
    // stage outside bin before recycling current clip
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
    // remove $i metadata after restoring $r file
    if let Err(e) = fs::remove_file(&original.record) {
        eprintln!("the Recycle Bin's record of the original stays: {e}");
    }
    Ok(())
}

// builds v2 $i record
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
        // v1 fixed 260-char null-terminated path
        let mut old = 1u64.to_le_bytes().to_vec();
        old.extend(1234u64.to_le_bytes());
        old.extend(99u64.to_le_bytes());
        let mut path: Vec<u16> = from.to_string_lossy().encode_utf16().collect();
        path.resize(260, 0);
        old.extend(path.iter().flat_map(|unit| unit.to_le_bytes()));
        assert_eq!(read_record(&old), Some((from.to_owned(), 1234, 99)));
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
        assert_eq!(binned(&record_file), None);
        fs::write(folder.join("$RAB12CD.mp4"), "12345").unwrap();
        let item = binned(&record_file).unwrap();
        assert_eq!(item.from, from);
        assert_eq!(item.item, folder.join("$RAB12CD.mp4"));
        assert_eq!(item.said().record, record_file);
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

    #[test]
    #[ignore = "puts files in the Recycle Bin"]
    fn the_first_clip_comes_back_from_the_bin_and_the_last_goes_there() {
        let clip = std::env::temp_dir().join("echo-restore-test.mp4");
        let write = |text: &str| fs::write(&clip, format!("a test file from Echo: {text}"));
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
