use std::path::Path;
use std::sync::{Mutex, PoisonError};

use echo_core::config::Storage;
use echo_core::library::Library;

// shared lock serializes pruning across clip saver and session writer
static KEEPING: Mutex<Option<(Library, u64)>> = Mutex::new(None);

pub fn keep(library: &Library, storage: &Storage) {
    *KEEPING.lock().unwrap_or_else(PoisonError::into_inner) =
        storage.limit_bytes().map(|limit| (library.clone(), limit));
}

// prune oldest files past limit, sparing newly saved file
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
