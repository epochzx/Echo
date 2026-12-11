//! What the clip menu does with a clip's file: show it in Explorer, or send it to the
//! Recycle Bin.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
    ILCreateFromPathW, ILFree, SHFILEOPSTRUCTW, SHFileOperationW, SHOpenFolderAndSelectItems,
};
use windows::core::PCWSTR;

/// A path as Windows takes it: UTF-16 with a zero at the end.
fn wide(file: &Path) -> Vec<u16> {
    file.as_os_str().encode_wide().chain([0]).collect()
}

/// Opens the file's folder in Explorer with the file selected. Where that folder is open
/// already, its window comes forward and the file is selected there. To be called off the
/// main thread: it sets COM up for the thread it is on, and Explorer may take a moment.
pub fn show_in_folder(file: &Path) -> io::Result<()> {
    let path = wide(file);
    unsafe {
        let ours = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let item = ILCreateFromPathW(PCWSTR(path.as_ptr()));
        let shown = if item.is_null() {
            Err(io::Error::new(io::ErrorKind::NotFound, "no such file"))
        } else {
            // With nothing listed to select, the item itself is selected in its folder.
            let shown = SHOpenFolderAndSelectItems(item, None, 0).map_err(io::Error::other);
            ILFree(Some(item));
            shown
        };
        if ours {
            CoUninitialize();
        }
        shown
    }
}

/// Sends a file to the Recycle Bin, where it can be put back from. It is never deleted
/// outright here: where Windows could only do that (a drive with no bin, a file too big
/// for it), Windows asks the user itself, and a "no" is reported as not deleted.
pub fn recycle(file: &Path) -> io::Result<()> {
    // A path that is not whole is deleted outright by Windows, not recycled.
    if !file.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a full path",
        ));
    }
    if !file.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
    }
    send(wide(file))?;
    if file.exists() {
        return Err(io::Error::other("it was not moved to the Recycle Bin"));
    }
    Ok(())
}

/// Sends several files to the Recycle Bin as one deletion, so Windows asks once at most.
/// A file already gone is passed over. An error says how many are still there.
pub fn recycle_all(files: &[PathBuf]) -> io::Result<()> {
    let mut from = Vec::new();
    for file in files {
        if !file.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a full path",
            ));
        }
        if file.is_file() {
            from.extend(wide(file));
        }
    }
    if from.is_empty() {
        return Ok(());
    }
    let sent = send(from);
    let left = files.iter().filter(|file| file.exists()).count();
    if left > 0 {
        let why = sent.err().map_or_else(String::new, |e| format!(": {e}"));
        return Err(io::Error::other(format!(
            "{left} of {} still there{why}",
            files.len()
        )));
    }
    Ok(())
}

/// Hands Windows a list of whole paths, each ended by a zero, to move to the Recycle Bin.
fn send(mut from: Vec<u16>) -> io::Result<()> {
    // The list itself ends with one more zero.
    from.push(0);
    let flags =
        FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING;
    let mut delete = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: flags.0 as u16,
        ..Default::default()
    };
    let failed = unsafe { SHFileOperationW(&mut delete) };
    if failed != 0 {
        return Err(io::Error::other(format!(
            "Windows could not move it to the Recycle Bin (error {failed:#x})"
        )));
    }
    if delete.fAnyOperationsAborted.as_bool() {
        return Err(io::Error::other("it was not moved to the Recycle Bin"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_is_not_whole_is_refused() {
        assert_eq!(
            recycle(Path::new("clip.mp4")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_file_that_is_not_there_is_an_error() {
        let missing = std::env::temp_dir().join("replay-no-such-clip.mp4");
        assert_eq!(
            recycle(&missing).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// Opens an Explorer window on the folder of the file named by `REPLAY_TEST_SHOW`:
    /// `cargo test -p replay-viewer explorer -- --ignored`.
    #[test]
    #[ignore = "opens an Explorer window"]
    fn explorer_opens_with_the_file_selected() {
        let file = std::env::var_os("REPLAY_TEST_SHOW").expect("REPLAY_TEST_SHOW names a file");
        show_in_folder(Path::new(&file)).unwrap();
    }

    /// Leaves `replay-recycle-test.txt` in the Recycle Bin:
    /// `cargo test -p replay-viewer recycle -- --ignored`.
    #[test]
    #[ignore = "puts a file in the Recycle Bin"]
    fn a_file_goes_to_the_recycle_bin() {
        let file = std::env::temp_dir().join("replay-recycle-test.txt");
        std::fs::write(&file, "a test file from Replay, safe to delete").unwrap();
        recycle(&file).unwrap();
        assert!(!file.exists());
    }

    /// Leaves `replay-recycle-test-1.txt` and `-2.txt` in the Recycle Bin.
    #[test]
    #[ignore = "puts two files in the Recycle Bin"]
    fn several_files_go_to_the_recycle_bin_together() {
        let files: Vec<PathBuf> = (1..=2)
            .map(|n| std::env::temp_dir().join(format!("replay-recycle-test-{n}.txt")))
            .collect();
        for file in &files {
            std::fs::write(file, "a test file from Replay, safe to delete").unwrap();
        }
        // One that is already gone is passed over.
        let mut asked = files.clone();
        asked.push(std::env::temp_dir().join("replay-no-such-clip.mp4"));
        recycle_all(&asked).unwrap();
        assert!(files.iter().all(|file| !file.exists()));
    }

    #[test]
    fn nothing_to_recycle_is_no_error() {
        recycle_all(&[]).unwrap();
        assert_eq!(
            recycle_all(&[PathBuf::from("clip.mp4")])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
