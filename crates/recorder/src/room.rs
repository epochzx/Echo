//! The storage limit (`[storage] limit_gb`): once a clip or a session's file is whole,
//! the oldest clips and recordings are deleted for good until all of them fit in it
//! again (`Library::make_room`). Only then: a limit set lower in the settings deletes
//! nothing until the next file is saved.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use echo_core::config::Storage;
use echo_core::library::Library;

/// The library kept within the limit, and the limit in bytes, as the settings last said.
/// One lock, so the clip saver and a session's file never delete at once.
static KEEPING: Mutex<Option<(Library, u64)>> = Mutex::new(None);

/// Keeps `library` within `storage`'s limit from now on, or nothing with no limit.
pub fn keep(library: &Library, storage: &Storage) {
    *KEEPING.lock().unwrap_or_else(PoisonError::into_inner) =
        storage.limit_bytes().map(|limit| (library.clone(), limit));
}

/// `saved` has just been made whole: deletes the oldest files past the limit, never it.
/// Called on the thread that saved it.
pub fn make_room(saved: &Path) {
    let keeping = KEEPING.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((library, limit)) = keeping.as_ref() else {
        return;
    };
    for clip in library.make_room(*limit, saved) {
        println!(
            "deleted {} ({} MB) for the storage limit",
            clip.path.display(),
            clip.size / 1_000_000
        );
    }
}
