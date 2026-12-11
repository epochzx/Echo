//! What the clip menu does with a clip's file: show it in Explorer, or send it to the
//! Recycle Bin.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
    SHFILEOPSTRUCTW, SHFileOperationW,
};
use windows::core::PCWSTR;

/// Opens the file's folder in Explorer with the file picked out.
pub fn show_in_folder(file: &Path) -> io::Result<()> {
    Command::new("explorer.exe")
        // Explorer wants the quotes around the path alone, after the comma.
        .raw_arg(format!("/select,\"{}\"", file.display()))
        .spawn()
        .map(|_| ())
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
    // A list of paths, each ended by a zero and the list by another.
    let mut from: Vec<u16> = file.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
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
    if delete.fAnyOperationsAborted.as_bool() || file.exists() {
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
}
