//! The clips asked for and not yet in the library, as the note lists them for the viewer's
//! cards: listed when the key is pressed, given their file when their save starts, and
//! taken off once it ends, however it ends. The saver's thread changes the list and only
//! the run loop writes the note, so each change sets an event the run loop waits on.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use echo_core::control::{PICTURE_PATH, SAVING_LISTED, Saving};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

pub struct Saved {
    clips: Mutex<Clips>,
    /// An auto-reset event set at each change the saver makes. Kept as a number, which
    /// crosses threads.
    changed: isize,
}

#[derive(Default)]
struct Clips {
    next: u64,
    /// The oldest asked for first.
    listed: Vec<Saving>,
}

impl Default for Saved {
    fn default() -> Self {
        let changed =
            unsafe { CreateEventW(None, false, false, None) }.map_or(0, |event| event.0 as isize);
        Self {
            clips: Mutex::default(),
            changed,
        }
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        if self.changed != 0 {
            let _ = unsafe { CloseHandle(self.event()) };
        }
    }
}

impl Saved {
    fn event(&self) -> HANDLE {
        HANDLE(self.changed as _)
    }

    /// The event set when the saver has changed the list. `None` if it could not be made,
    /// when the note catches up at the recorder's next change of its own.
    pub fn changed(&self) -> Option<HANDLE> {
        (self.changed != 0).then(|| self.event())
    }

    fn tell(&self) {
        if self.changed != 0 {
            let _ = unsafe { SetEvent(self.event()) };
        }
    }

    fn clips(&self) -> std::sync::MutexGuard<'_, Clips> {
        self.clips.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lists a clip of `game`, `length` milliseconds long, just asked for. Called by the
    /// run loop, which writes the note itself. Gives what the saver knows it by.
    pub fn asked(&self, game: &str, length: u64) -> u64 {
        let mut clips = self.clips();
        let id = clips.next;
        clips.next += 1;
        clips.listed.push(Saving {
            id,
            game: game.to_owned(),
            length,
            file: String::new(),
        });
        id
    }

    /// The clip's save has started, into what will be `file`.
    pub fn started(&self, id: u64, file: &Path) {
        let file = file.to_string_lossy();
        // A longer name would not fit the note; the card goes when the clip is saved all
        // the same, only not the moment its file is there.
        if file.chars().count() > PICTURE_PATH {
            return;
        }
        if let Some(clip) = self.clips().listed.iter_mut().find(|clip| clip.id == id) {
            clip.file = file.into_owned();
        }
        self.tell();
    }

    /// The clip's save has ended: it is in the library, or it never will be.
    pub fn ended(&self, id: u64) {
        self.clips().listed.retain(|clip| clip.id != id);
        self.tell();
    }

    /// What the note lists: the oldest asked for, as many as fit.
    pub fn listed(&self) -> Vec<Saving> {
        self.clips()
            .listed
            .iter()
            .take(SAVING_LISTED)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;

    use super::*;

    #[test]
    fn a_clip_is_listed_from_its_key_until_its_save_ends() {
        let saved = Saved::default();
        let changed = saved.changed().expect("an event");
        let first = saved.asked("Alpha", 300_000);
        let second = saved.asked("Alpha", 30_000);
        assert_ne!(first, second);
        // The run loop writes the note itself for a key.
        assert_ne!(unsafe { WaitForSingleObject(changed, 0) }, WAIT_OBJECT_0);
        let file = PathBuf::from(r"D:\Echo\Clips\Alpha\Alpha 2026-12-14 21-32-32.mp4");
        saved.started(first, &file);
        assert_eq!(unsafe { WaitForSingleObject(changed, 0) }, WAIT_OBJECT_0);
        let listed = saved.listed();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].file, file.to_string_lossy());
        assert!(
            listed[1].file.is_empty(),
            "the second waits behind the first"
        );
        saved.ended(first);
        assert_eq!(unsafe { WaitForSingleObject(changed, 0) }, WAIT_OBJECT_0);
        assert_eq!(
            saved
                .listed()
                .iter()
                .map(|clip| clip.id)
                .collect::<Vec<_>>(),
            [second]
        );
        saved.ended(second);
        assert!(saved.listed().is_empty());
    }

    #[test]
    fn only_as_many_as_fit_are_listed_the_oldest_first() {
        let saved = Saved::default();
        let ids: Vec<u64> = (0..SAVING_LISTED + 2)
            .map(|_| saved.asked("Alpha", 1))
            .collect();
        let listed: Vec<u64> = saved.listed().iter().map(|clip| clip.id).collect();
        assert_eq!(listed, ids[..SAVING_LISTED]);
        saved.ended(ids[0]);
        assert_eq!(
            saved.listed().last().map(|clip| clip.id),
            Some(ids[SAVING_LISTED])
        );
    }

    #[test]
    fn a_name_too_long_for_the_note_is_left_out() {
        let saved = Saved::default();
        let id = saved.asked("Alpha", 1);
        saved.started(id, &PathBuf::from("x".repeat(PICTURE_PATH + 1)));
        assert!(saved.listed()[0].file.is_empty());
    }
}
