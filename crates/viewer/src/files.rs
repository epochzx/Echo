//! What is done with a clip's file: show it in Explorer, send it to the Recycle Bin, or
//! let the mouse carry it to another program.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IDataObject,
};
use windows::Win32::System::Ole::{DROPEFFECT_COPY, IDropSource};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists,
    SHDoDragDrop, SHFILEOPSTRUCTW, SHFileOperationW, SHOpenFolderAndSelectItems,
};
use windows::core::PCWSTR;

/// A path as Windows takes it: UTF-16 with a zero at the end.
fn wide(file: &Path) -> Vec<u16> {
    file.as_os_str().encode_wide().chain([0]).collect()
}

/// Opens the file's folder in Explorer with the file selected. Where that folder is open
/// already, its window comes forward and the file is selected there, in a tab behind
/// another too (`explorer::show_behind`). To be called off the main thread: it sets COM
/// up for the thread it is on, and Explorer may take a moment.
pub fn show_in_folder(file: &Path) -> io::Result<()> {
    let path = wide(file);
    unsafe {
        let ours = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let item = ILCreateFromPathW(PCWSTR(path.as_ptr()));
        let shown = if item.is_null() {
            Err(io::Error::new(io::ErrorKind::NotFound, "no such file"))
        } else {
            // Windows selects the file in a tab behind another and leaves the tab there.
            let shown = if crate::explorer::show_behind(item) {
                Ok(())
            } else {
                // With nothing listed to select, the item itself is selected in its folder.
                SHOpenFolderAndSelectItems(item, None, 0).map_err(io::Error::other)
            };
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

/// Lets the mouse, its button already held, carry the files to another program: a chat,
/// a browser, a folder. It is the drag Explorer starts, so whatever takes a file from
/// Explorer takes these, and it only ever offers a copy: no program can move a clip out
/// of the library. It comes back when the mouse is let go or Escape is pressed.
///
/// ⚠️ Windows runs the window's messages itself until then. It is for the window's own
/// thread, where GPUI has set Windows' drag and drop up, and never from inside anything
/// GPUI has called with the app in hand: the window is drawn from in here.
///
/// ⚠️ No test calls this. With no button held, Windows takes the files as let go at once,
/// on whatever is under the mouse.
pub fn drag_out(files: &[PathBuf]) -> io::Result<()> {
    let offer = offer(files)?;
    // With no window and no source of our own, Windows draws the files under the mouse
    // and ends the drag itself when the button comes up.
    unsafe { SHDoDragDrop(None, &offer, None::<&IDropSource>, DROPEFFECT_COPY) }
        .map(|_| ())
        .map_err(io::Error::other)
}

/// The files as another program is offered them: what Explorer offers of the same files,
/// made by Windows' shell. One that is gone is left out; with none left it is an error.
/// It needs COM set up on the thread it is called on.
fn offer(files: &[PathBuf]) -> io::Result<IDataObject> {
    unsafe {
        let items: Vec<*mut ITEMIDLIST> = files
            .iter()
            .map(|file| {
                let path = wide(file);
                ILCreateFromPathW(PCWSTR(path.as_ptr()))
            })
            .filter(|item| !item.is_null())
            .collect();
        if items.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }
        let listed: Vec<*const ITEMIDLIST> = items.iter().map(|item| item.cast_const()).collect();
        let offer = SHCreateShellItemArrayFromIDLists(&listed)
            .and_then(|all| all.BindToHandler::<_, IDataObject>(None, &BHID_DataObject));
        for item in items {
            ILFree(Some(item));
        }
        offer.map_err(io::Error::other)
    }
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
    use std::ffi::OsString;
    use std::fs;
    use std::os::windows::ffi::OsStringExt;

    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    use super::*;

    /// The whole paths a program that takes files reads out of the offer made of these.
    fn offered(files: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
        unsafe {
            let ours = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let read = offer(files).and_then(|offer| {
                let asked = FORMATETC {
                    cfFormat: CF_HDROP.0,
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                };
                let mut given = offer.GetData(&asked).map_err(io::Error::other)?;
                let list = HDROP(given.u.hGlobal.0);
                let paths = (0..DragQueryFileW(list, u32::MAX, None))
                    .map(|n| {
                        let mut name = vec![0; DragQueryFileW(list, n, None) as usize + 1];
                        let length = DragQueryFileW(list, n, Some(&mut name)) as usize;
                        PathBuf::from(OsString::from_wide(&name[..length]))
                    })
                    .collect();
                ReleaseStgMedium(&mut given);
                Ok(paths)
            });
            if ours {
                CoUninitialize();
            }
            read
        }
    }

    /// An empty folder of this name under the temporary folder.
    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Each path spelled one way, however it was come by.
    fn spelled(files: &[PathBuf]) -> Vec<PathBuf> {
        files
            .iter()
            .map(|file| fs::canonicalize(file).unwrap())
            .collect()
    }

    #[test]
    fn a_clip_carried_out_is_offered_as_its_file() {
        let folder = scratch("echo-drag-test-one");
        let clip = folder.join("Echo 2026-12-12 20-33-10.mp4");
        fs::write(&clip, "a test file from Echo, safe to delete").unwrap();

        let clips = [clip];
        assert_eq!(spelled(&offered(&clips).unwrap()), spelled(&clips));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn clips_of_two_games_are_offered_together_in_order() {
        let folder = scratch("echo-drag-test-two");
        let clips = [
            folder.join("Wardogs").join("second.mp4"),
            folder.join("Desktop").join("first.mp4"),
        ];
        for clip in &clips {
            fs::create_dir_all(clip.parent().unwrap()).unwrap();
            fs::write(clip, "a test file from Echo, safe to delete").unwrap();
        }
        // One that is gone is left out.
        let mut asked = clips.to_vec();
        asked.insert(1, folder.join("Wardogs").join("gone.mp4"));

        assert_eq!(spelled(&offered(&asked).unwrap()), spelled(&clips));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn nothing_is_offered_of_clips_that_are_gone() {
        let missing = std::env::temp_dir().join("echo-no-such-clip.mp4");
        assert_eq!(
            offered(&[missing]).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_path_that_is_not_whole_is_refused() {
        assert_eq!(
            recycle(Path::new("clip.mp4")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_file_that_is_not_there_is_an_error() {
        let missing = std::env::temp_dir().join("echo-no-such-clip.mp4");
        assert_eq!(
            recycle(&missing).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// Opens an Explorer window on the folder of the file named by `ECHO_TEST_SHOW`:
    /// `cargo test -p echo-viewer explorer -- --ignored`.
    #[test]
    #[ignore = "opens an Explorer window"]
    fn explorer_opens_with_the_file_selected() {
        let file = std::env::var_os("ECHO_TEST_SHOW").expect("ECHO_TEST_SHOW names a file");
        show_in_folder(Path::new(&file)).unwrap();
    }

    /// Leaves `echo-recycle-test.txt` in the Recycle Bin:
    /// `cargo test -p echo-viewer recycle -- --ignored`.
    #[test]
    #[ignore = "puts a file in the Recycle Bin"]
    fn a_file_goes_to_the_recycle_bin() {
        let file = std::env::temp_dir().join("echo-recycle-test.txt");
        std::fs::write(&file, "a test file from Echo, safe to delete").unwrap();
        recycle(&file).unwrap();
        assert!(!file.exists());
    }

    /// Leaves `echo-recycle-test-1.txt` and `-2.txt` in the Recycle Bin.
    #[test]
    #[ignore = "puts two files in the Recycle Bin"]
    fn several_files_go_to_the_recycle_bin_together() {
        let files: Vec<PathBuf> = (1..=2)
            .map(|n| std::env::temp_dir().join(format!("echo-recycle-test-{n}.txt")))
            .collect();
        for file in &files {
            std::fs::write(file, "a test file from Echo, safe to delete").unwrap();
        }
        // One that is already gone is passed over.
        let mut asked = files.clone();
        asked.push(std::env::temp_dir().join("echo-no-such-clip.mp4"));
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
