//! When What's new is due: the notes of the release Echo was just updated to, shown the
//! first time the window opens after the update, and once only (`release_notes.rs` has the
//! box). Which version's notes were last seen is kept in a file of the viewer's own.

use std::path::{Path, PathBuf};
use std::{fs, io};

use echo_core::config::Config;

use crate::release_notes::{self, Release};
use crate::update::{self, VersionKey, parse_version};

/// Written for a copy that was updated and has no word of which notes were seen: older
/// than any release.
const NONE_SEEN: &str = "0.0.0";

/// The file that holds the version whose notes were last seen. Not the settings file,
/// which the recorder reads strictly.
fn file() -> PathBuf {
    Config::folder().join("whats-new.txt")
}

/// The version this copy is.
fn this_version() -> Option<VersionKey> {
    parse_version(env!("CARGO_PKG_VERSION"))
}

/// What `file` says was last seen. `None` with no such file, or one that is not ours.
fn seen(file: &Path) -> Option<VersionKey> {
    parse_version(&fs::read_to_string(file).ok()?)
}

fn write(file: &Path, version: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(file, version)
}

/// The updater started this viewer: it says so in the file where there is none yet, which
/// otherwise reads as a copy newly installed. The window may open only later, after an
/// update applied unseen at sign-in.
pub fn updated() {
    note_update(&file());
}

fn note_update(file: &Path) {
    if seen(file).is_none()
        && let Err(e) = write(file, NONE_SEEN)
    {
        eprintln!("the update could not be noted: {e}");
    }
}

/// Whether the notes of `this` version are still to be shown, by what `file` says. A copy
/// with no word of it is newly installed: nothing is new to it, and from here on it has.
fn due(file: &Path, this: VersionKey) -> bool {
    match seen(file) {
        Some(seen) => seen < this,
        None => {
            if let Err(e) = write(file, env!("CARGO_PKG_VERSION")) {
                eprintln!("the version could not be noted: {e}");
            }
            false
        }
    }
}

/// The notes to show as the window opens: this version's, the first time after an update
/// to it. `None` too when they could not be fetched or are not written yet, and they are
/// then looked for at the next opening. Goes online only when they are due, and blocks
/// while it does. ⚠️ Never for a copy run from where it was built: it shares the file with
/// the installed one.
pub fn fetch_due() -> Option<Release> {
    let this = this_version()?;
    if !update::installed() || !due(&file(), this) {
        return None;
    }
    let releases = release_notes::fetch()
        .inspect_err(|e| eprintln!("what's new could not be fetched: {e}"))
        .ok()?;
    releases.into_iter().find(|release| release.version == this)
}

/// The notes are on screen: never again for this version.
pub fn mark_seen() {
    if let Err(e) = write(&file(), env!("CARGO_PKG_VERSION")) {
        eprintln!("what's new could not be marked as seen: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of the test's own, not there yet.
    fn scratch(name: &str) -> PathBuf {
        let file = std::env::temp_dir()
            .join("echo-whats-new-test")
            .join(format!("{name}-{}.txt", std::process::id()));
        let _ = fs::remove_file(&file);
        file
    }

    const THIS: VersionKey = (0, 10, 0, true);

    #[test]
    fn a_new_install_is_shown_nothing() {
        let file = scratch("install");
        assert!(!due(&file, THIS));
        // It has word of its version from then on, so the next one's notes are due.
        assert_eq!(seen(&file), this_version());
        assert!(due(&file, (99, 0, 0, true)));
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn an_update_is_due_until_its_notes_are_seen() {
        let file = scratch("update");
        write(&file, "0.9.2").unwrap();
        // Asking does not use it up: notes not fetched are still due at the next opening.
        assert!(due(&file, THIS));
        assert!(due(&file, THIS));
        write(&file, "0.10.0").unwrap();
        assert!(!due(&file, THIS));
        // Back on an older version, which has nothing new in it.
        assert!(!due(&file, (0, 9, 2, true)));
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn the_first_update_to_have_this_is_due_though_nothing_was_kept_before_it() {
        let file = scratch("first");
        // Applied at sign-in: noted then, and due when the window opens later.
        note_update(&file);
        assert!(due(&file, THIS));
        // Started by the updater with word already there: that stands.
        write(&file, "0.10.0").unwrap();
        note_update(&file);
        assert!(!due(&file, THIS));
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn a_copy_that_was_not_installed_is_shown_nothing_and_goes_online_for_nothing() {
        assert!(fetch_due().is_none());
    }
}
