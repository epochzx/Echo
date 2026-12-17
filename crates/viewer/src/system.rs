//! The System settings: starting with Windows, what a viewer Windows started does, and
//! whether the recorder goes when the window closes.
//!
//! Starting with Windows is an entry in Windows' own list of what it starts as the user
//! signs in, in the user's part of the registry. That entry is the setting: nothing of it
//! is in the settings file, so the two cannot disagree.

use std::io;
use std::path::Path;

use echo_core::config::{Config, ConfigError};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use windows::core::HSTRING;

/// What Windows starts the viewer with, so the viewer knows it was Windows at sign-in and
/// not the user.
pub const AT_SIGN_IN: &str = "startup";

/// Where an entry is kept, under the user's part of the registry.
struct List<'a> {
    /// The key of what Windows starts as the user signs in: a name and a command each.
    run: &'a str,
    /// The key where Windows notes the entries the user has switched off in its own
    /// settings (Task Manager's Startup apps). The entry itself stays where it is.
    approved: &'a str,
    /// The entry's name, which is what Windows' settings show it as.
    name: &'a str,
}

const WINDOWS: List = List {
    run: "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
    approved: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run",
    name: "Echo",
};

/// Whether Windows starts this viewer as the user signs in.
pub fn starts_with_windows() -> bool {
    std::env::current_exe().is_ok_and(|viewer| is_on(&WINDOWS, &command(&viewer)))
}

/// Has Windows start this viewer as the user signs in, or no longer.
pub fn start_with_windows(on: bool) -> io::Result<()> {
    let viewer = std::env::current_exe()?;
    turn(&WINDOWS, on.then(|| command(&viewer)).as_deref())
}

/// Has Windows start this viewer as the user signs in, as this copy is installed. An entry
/// already there stays as it is, whichever copy it starts and switched off or not.
pub fn start_with_windows_unless_set() -> io::Result<()> {
    let viewer = std::env::current_exe()?;
    turn_on_unless_set(&WINDOWS, &command(&viewer))
}

/// Takes Windows' entry away if it starts this viewer, as this copy is uninstalled. One
/// that starts a copy somewhere else is that copy's, and stays.
pub fn forget_this_viewer() -> io::Result<()> {
    let viewer = std::env::current_exe()?;
    if starts(&WINDOWS, &command(&viewer)) {
        turn(&WINDOWS, None)?;
    }
    Ok(())
}

/// Whether the entry is there and runs `command`, switched off in Windows' settings or not.
fn starts(list: &List, command: &str) -> bool {
    text(list.run, list.name).is_some_and(|runs| runs.eq_ignore_ascii_case(command))
}

/// Whether a viewer Windows started as the user signed in starts the recorder and ends
/// there, with no window. With settings that cannot be read it opens the window, which
/// says why: the recorder does not start with those either.
pub fn starts_unseen(settings: &Result<Config, ConfigError>) -> bool {
    settings
        .as_ref()
        .is_ok_and(|config| config.system.start_minimized)
}

/// Whether the recorder is stopped when the viewer's window closes.
pub fn quits_on_close(settings: &Result<Config, ConfigError>) -> bool {
    settings
        .as_ref()
        .is_ok_and(|config| config.system.quit_on_close)
}

/// What Windows runs: the viewer, told that it was Windows that started it. The viewer
/// and not the recorder, which is a console program and would come up with a console.
fn command(viewer: &Path) -> String {
    format!("\"{}\" {AT_SIGN_IN}", viewer.display())
}

/// Whether the entry is there, runs `command`, and has not been switched off in Windows'
/// own settings. An entry for a copy of the viewer somewhere else is not this one's.
fn is_on(list: &List, command: &str) -> bool {
    starts(list, command) && !switched_off(list)
}

/// Writes the entry, or takes it away. Windows' note that the user switched it off goes
/// either way: on, it would keep the entry from being run, and off, it is about nothing.
fn turn(list: &List, command: Option<&str>) -> io::Result<()> {
    forget(list.approved, list.name)?;
    let Some(command) = command else {
        return forget(list.run, list.name);
    };
    let letters: Vec<u16> = command.encode_utf16().chain([0]).collect();
    done(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(list.run),
            &HSTRING::from(list.name),
            REG_SZ.0,
            Some(letters.as_ptr().cast()),
            (letters.len() * 2) as u32,
        )
    })
}

/// Writes the entry only where there is none. Windows' note is left alone with an entry
/// there, so one switched off stays off.
fn turn_on_unless_set(list: &List, command: &str) -> io::Result<()> {
    if text(list.run, list.name).is_some() {
        return Ok(());
    }
    turn(list, Some(command))
}

/// Windows notes an entry switched off as a few bytes under its name, the first of them
/// odd. No note, or an even first byte, is an entry that runs.
fn switched_off(list: &List) -> bool {
    let mut note = [0u8; 16];
    let mut size = note.len() as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(list.approved),
            &HSTRING::from(list.name),
            RRF_RT_REG_BINARY,
            None,
            Some(note.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    read == ERROR_SUCCESS && size > 0 && note[0] % 2 == 1
}

/// The text kept under `name` in `key`. `None` where there is none.
fn text(key: &str, name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    let mut size = 0u32;
    unsafe {
        let asked = RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        );
        if asked != ERROR_SUCCESS {
            return None;
        }
        let mut letters = vec![0u16; (size as usize).div_ceil(2)];
        let read = RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            RRF_RT_REG_SZ,
            None,
            Some(letters.as_mut_ptr().cast()),
            Some(&mut size),
        );
        if read != ERROR_SUCCESS {
            return None;
        }
        // The size counts the zero the text ends with.
        letters.truncate(size as usize / 2);
        while letters.last() == Some(&0) {
            letters.pop();
        }
        Some(String::from_utf16_lossy(&letters))
    }
}

/// Takes away what is kept under `name` in `key`. Nothing there is no error.
fn forget(key: &str, name: &str) -> io::Result<()> {
    let gone =
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
    if gone == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        done(gone)
    }
}

fn done(result: WIN32_ERROR) -> io::Result<()> {
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result.0 as i32))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use windows::Win32::System::Registry::{REG_BINARY, RegDeleteKeyW, RegDeleteTreeW};

    use super::*;

    #[test]
    fn windows_is_told_to_start_the_viewer_and_say_so() {
        let viewer = PathBuf::from("Z:\\My Apps\\Echo\\echo-viewer.exe");
        assert_eq!(
            command(&viewer),
            "\"Z:\\My Apps\\Echo\\echo-viewer.exe\" startup"
        );
    }

    /// Against scratch keys of the test's own, never Windows' list: that is the user's.
    #[test]
    fn an_entry_is_written_read_and_taken_away() {
        let scratch = format!("Software\\Echo-test-{}", std::process::id());
        let (run, approved) = (format!("{scratch}\\Run"), format!("{scratch}\\Approved"));
        let list = List {
            run: &run,
            approved: &approved,
            name: "Echo test",
        };
        let ours = command(Path::new("Z:\\Echo\\echo-viewer.exe"));

        // Nothing there, not even the keys: off, and turning it off is no error.
        assert!(!is_on(&list, &ours));
        turn(&list, None).unwrap();

        turn(&list, Some(&ours)).unwrap();
        assert_eq!(text(&run, "Echo test").as_deref(), Some(ours.as_str()));
        assert!(is_on(&list, &ours));
        assert!(is_on(&list, &ours.to_uppercase()));
        // An entry for a viewer somewhere else is not this one's.
        let theirs = command(Path::new("C:\\Elsewhere\\echo-viewer.exe"));
        assert!(!is_on(&list, &theirs));

        // Switched off in Windows' settings, the entry stays and does not run. Turning
        // it on again takes Windows' note away with it.
        let note = |first: u8| {
            let bytes = [first, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let wrote = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(approved.as_str()),
                    &HSTRING::from("Echo test"),
                    REG_BINARY.0,
                    Some(bytes.as_ptr().cast()),
                    bytes.len() as u32,
                )
            };
            assert_eq!(wrote, ERROR_SUCCESS);
        };
        note(3);
        assert!(!is_on(&list, &ours));
        // Switched off, it still starts this viewer's command: an uninstall takes it away.
        assert!(starts(&list, &ours) && !starts(&list, &theirs));
        note(2);
        assert!(is_on(&list, &ours));
        note(3);
        turn(&list, Some(&ours)).unwrap();
        assert!(is_on(&list, &ours));

        note(3);
        turn(&list, None).unwrap();
        assert_eq!(text(&run, "Echo test"), None);
        assert!(!switched_off(&list));
        assert!(!is_on(&list, &ours));

        // Installed: on where there is no entry. One there stays as it is, switched off
        // or another viewer's.
        turn_on_unless_set(&list, &ours).unwrap();
        assert!(is_on(&list, &ours));
        note(3);
        turn_on_unless_set(&list, &ours).unwrap();
        assert!(starts(&list, &ours) && switched_off(&list));
        turn(&list, Some(&theirs)).unwrap();
        turn_on_unless_set(&list, &ours).unwrap();
        assert_eq!(text(&run, "Echo test").as_deref(), Some(theirs.as_str()));
        turn(&list, None).unwrap();

        unsafe {
            let scratch = HSTRING::from(scratch.as_str());
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &scratch);
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &scratch);
            assert_eq!(text(&run, "Echo test"), None);
        }
    }

    #[test]
    fn a_viewer_windows_started_opens_no_window_unless_told_to() {
        let settings = |text: &str| -> Result<Config, ConfigError> {
            let folder = std::env::temp_dir().join(format!(
                "echo-system-test-{}-{}",
                std::process::id(),
                text.len()
            ));
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("config.toml");
            std::fs::write(&path, text).unwrap();
            let read = Config::load(&path);
            std::fs::remove_dir_all(&folder).unwrap();
            read
        };
        let unset = settings("");
        assert!(starts_unseen(&unset) && !quits_on_close(&unset));
        let set = settings("[system]\nstart_minimized = false\nquit_on_close = true\n");
        assert!(!starts_unseen(&set) && quits_on_close(&set));
        // Settings that cannot be read: the window opens to say so, and closing it stops
        // nothing.
        let broken = settings("[system]\nstart_minimised = 1\n");
        assert!(broken.is_err());
        assert!(!starts_unseen(&broken) && !quits_on_close(&broken));
    }
}
