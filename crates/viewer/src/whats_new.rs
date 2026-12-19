use std::path::{Path, PathBuf};
use std::{fs, io};

use echo_core::config::Config;

use crate::release_notes::{self, Release};
use crate::update::{self, VersionKey, parse_version};

// sentinel when updated from version without seen marker
const NONE_SEEN: &str = "0.0.0";

// separate from config file so recorder strict parsing ignores it
fn file() -> PathBuf {
    Config::folder().join("whats-new.txt")
}

fn this_version() -> Option<VersionKey> {
    parse_version(env!("CARGO_PKG_VERSION"))
}

fn seen(file: &Path) -> Option<VersionKey> {
    parse_version(&fs::read_to_string(file).ok()?)
}

fn write(file: &Path, version: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(file, version)
}

// mark unseen update when no marker exists yet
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

// returns last seen version if older, writes current on fresh install
fn due(file: &Path, this: VersionKey) -> Option<VersionKey> {
    match seen(file) {
        Some(seen) => (seen < this).then_some(seen),
        None => {
            if let Err(e) = write(file, env!("CARGO_PKG_VERSION")) {
                eprintln!("the version could not be noted: {e}");
            }
            None
        }
    }
}

pub struct News {
    pub since: VersionKey,
    // newest first, up to running version
    pub releases: Vec<Release>,
}

// returns empty until running version has notes, or only running version if previous unknown
fn new_since(releases: Vec<Release>, since: VersionKey, this: VersionKey) -> Vec<Release> {
    if !releases.iter().any(|release| release.version == this) {
        return Vec::new();
    }
    let unknown = parse_version(NONE_SEEN) == Some(since);
    releases
        .into_iter()
        .filter(|release| {
            release.version <= this
                && (release.version > since && !unknown || release.version == this)
        })
        .collect()
}

// blocking fetch for installed builds only, skips uninstalled builds sharing marker file
pub fn fetch_due() -> Option<News> {
    let this = this_version()?;
    if !update::installed() {
        return None;
    }
    let since = due(&file(), this)?;
    let releases = release_notes::fetch()
        .inspect_err(|e| eprintln!("what's new could not be fetched: {e}"))
        .ok()?;
    let releases = new_since(releases, since, this);
    (!releases.is_empty()).then_some(News { since, releases })
}

pub fn mark_seen() {
    if let Err(e) = write(&file(), env!("CARGO_PKG_VERSION")) {
        eprintln!("what's new could not be marked as seen: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(due(&file, THIS), None);
        assert_eq!(seen(&file), this_version());
        assert_eq!(due(&file, (99, 0, 0, true)), this_version());
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn an_update_is_due_until_its_notes_are_seen() {
        let file = scratch("update");
        write(&file, "0.9.2").unwrap();
        assert_eq!(due(&file, THIS), Some((0, 9, 2, true)));
        assert_eq!(due(&file, THIS), Some((0, 9, 2, true)));
        write(&file, "0.10.0").unwrap();
        assert_eq!(due(&file, THIS), None);
        assert_eq!(due(&file, (0, 9, 2, true)), None);
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn the_first_update_to_have_this_is_due_though_nothing_was_kept_before_it() {
        let file = scratch("first");
        note_update(&file);
        assert_eq!(due(&file, THIS), Some((0, 0, 0, true)));
        write(&file, "0.10.0").unwrap();
        note_update(&file);
        assert_eq!(due(&file, THIS), None);
        let _ = fs::remove_file(&file);
    }

    fn named(releases: &[Release]) -> Vec<String> {
        releases
            .iter()
            .map(|release| release_notes::named(release.version))
            .collect()
    }

    fn published(versions: &[VersionKey]) -> Vec<Release> {
        versions.iter().copied().map(Release::for_test).collect()
    }

    #[test]
    fn every_release_passed_over_since_the_notes_last_seen_is_new() {
        let releases = published(&[
            (0, 14, 0, true),
            (0, 13, 1, true),
            (0, 13, 0, true),
            (0, 12, 0, true),
            (0, 11, 2, true),
        ]);
        let this = (0, 13, 1, true);
        assert_eq!(
            named(&new_since(releases.clone(), (0, 12, 0, true), this)),
            ["v0.13.1", "v0.13.0"]
        );
        assert_eq!(
            named(&new_since(releases.clone(), (0, 13, 0, true), this)),
            ["v0.13.1"]
        );
        assert_eq!(
            named(&new_since(releases.clone(), (0, 0, 0, true), this)),
            ["v0.13.1"]
        );
        let unwritten = published(&[(0, 13, 0, true), (0, 12, 0, true)]);
        assert!(new_since(unwritten, (0, 12, 0, true), this).is_empty());
        let gap = published(&[(0, 13, 1, true), (0, 12, 0, true)]);
        assert_eq!(
            named(&new_since(gap, (0, 11, 2, true), this)),
            ["v0.13.1", "v0.12.0"]
        );
    }

    #[test]
    fn a_copy_that_was_not_installed_is_shown_nothing_and_goes_online_for_nothing() {
        assert!(fetch_due().is_none());
    }
}
