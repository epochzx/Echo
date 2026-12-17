//! How the running recorder is told to do things from outside, and how it says what it is
//! doing: named Windows events and a block of shared memory. `echo-recorder clip`,
//! `record` and `stop` set the events, the viewer sets them too, and the hotkeys set the
//! clip and record events, so there is one path for every trigger.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub use echo_core::control::{CLIP, RECORD, STOP};
use echo_core::control::{
    INSTANCE, RELOAD, REPLACE_CALLED_OFF, REPLACING, STATUS, STATUS_HEADER, STATUS_SIZE, STOPPING,
    SWITCH, Status, VIEWER_LOOK, WANTED, WANTED_SIZE,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_ABANDONED_0, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, Result};

/// Held by the one running recorder for as long as it lives.
pub struct Control {
    pub clip: HANDLE,
    pub stop: HANDLE,
    pub reload: HANDLE,
    pub switch: HANDLE,
    pub record: HANDLE,
    /// The shared memory the status is written to. It goes when the process does.
    status: *mut u8,
    /// The shared memory a game asked for with `switch` is named in.
    wanted: *mut u8,
    /// Held once the recorder leaves its run loop, until the process exits.
    stopping: Option<HANDLE>,
    _instance: HANDLE,
}

impl Control {
    /// Becomes the running recorder. `None` if one is running already.
    pub fn claim() -> Result<Option<Self>> {
        unsafe {
            let instance = CreateMutexW(None, true, &HSTRING::from(INSTANCE))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return Ok(None);
            }
            Self::hold(instance)
        }
    }

    /// Takes the running recorder's place (`echo-recorder replace`): asks it to stop, waits
    /// for as long as it takes to go, and becomes the running recorder the moment it has,
    /// so there is never a moment with none. Becomes it at once when none runs. `None` when
    /// called off while waiting, by whoever set [`REPLACE_CALLED_OFF`], or when another is
    /// already waiting to take the place ([`REPLACING`]): only one waits, or a second
    /// would take over from the first when it stopped, and Exit would seem not to work.
    pub fn replace() -> Result<Option<Self>> {
        match take_place(INSTANCE, REPLACE_CALLED_OFF, STOP, REPLACING)? {
            Some(instance) => unsafe { Self::hold(instance) },
            None => Ok(None),
        }
    }

    /// Becomes the running recorder, holding `instance`: what anyone talks to it through.
    unsafe fn hold(instance: HANDLE) -> Result<Option<Self>> {
        unsafe {
            let memory = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                STATUS_SIZE as u32,
                &HSTRING::from(STATUS),
            )?;
            let status = MapViewOfFile(memory, FILE_MAP_WRITE, 0, 0, STATUS_SIZE).Value;
            if status.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            let memory = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                WANTED_SIZE as u32,
                &HSTRING::from(WANTED),
            )?;
            let wanted = MapViewOfFile(memory, FILE_MAP_WRITE, 0, 0, WANTED_SIZE).Value;
            if wanted.is_null() {
                return Err(windows::core::Error::from_thread());
            }
            // Auto-reset: each signal is one request.
            Ok(Some(Self {
                clip: CreateEventW(None, false, false, &HSTRING::from(CLIP))?,
                stop: CreateEventW(None, false, false, &HSTRING::from(STOP))?,
                reload: CreateEventW(None, false, false, &HSTRING::from(RELOAD))?,
                switch: CreateEventW(None, false, false, &HSTRING::from(SWITCH))?,
                record: CreateEventW(None, false, false, &HSTRING::from(RECORD))?,
                status: status.cast(),
                wanted: wanted.cast(),
                stopping: None,
                _instance: instance,
            }))
        }
    }

    /// Marks this recorder as shutting down until its process exits, so a viewer opened
    /// straight after Exit waits for it to finish instead of skipping a cold start.
    pub fn mark_stopping(&mut self) {
        if self.stopping.is_some() {
            return;
        }
        if let Ok(event) = unsafe { CreateEventW(None, true, true, &HSTRING::from(STOPPING)) } {
            self.stopping = Some(event);
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        unsafe {
            // Release the instance mutex before the stopping marker so a viewer waiting on
            // `STOPPING` always sees no recorder running the moment its wait ends.
            let _ = CloseHandle(self._instance);
            if let Some(stopping) = self.stopping.take() {
                let _ = CloseHandle(stopping);
            }
        }
    }
}

impl Control {
    /// The process id of the game last asked for with the switch event.
    pub fn wanted(&self) -> u32 {
        unsafe { (*self.wanted.cast::<AtomicU32>()).load(Ordering::Acquire) }
    }

    /// Replaces the status anyone can read. The counter at the front is odd while the text
    /// is being changed, so a reader that catches it mid-write knows to look again. One too
    /// long for its memory is shortened, which is said once.
    pub fn publish(&self, status: &Status) {
        static SAID: AtomicBool = AtomicBool::new(false);
        let text = status.encode().or_else(|| {
            let short = status.encode_shortened();
            if !SAID.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "what the viewer is told is too long, and {}",
                    if short.is_some() {
                        "was shortened"
                    } else {
                        "could not be shortened enough: it goes on showing what it was told before"
                    }
                );
            }
            short
        });
        let Some(text) = text else {
            return;
        };
        unsafe {
            let counter = &*self.status.cast::<AtomicU32>();
            let length = &*self.status.add(4).cast::<AtomicU32>();
            counter.fetch_add(1, Ordering::AcqRel);
            std::ptr::copy_nonoverlapping(
                text.as_ptr(),
                self.status.add(STATUS_HEADER),
                text.len(),
            );
            length.store(text.len() as u32, Ordering::Release);
            counter.fetch_add(1, Ordering::AcqRel);
        }
        // The open viewer reads it now rather than at its next look. None open, none told.
        let _ = signal(VIEWER_LOOK);
    }
}

/// [`Control::replace`]'s wait, by name: the mutex named `instance` held, once the one
/// holding it has ended after `stop` was set; `None` when `called_off` was set first, or
/// when another waits already (holds `waiting`).
fn take_place(
    instance: &str,
    called_off: &str,
    stop: &str,
    waiting: &str,
) -> Result<Option<HANDLE>> {
    unsafe {
        let waiting = CreateMutexW(None, false, &HSTRING::from(waiting))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(waiting);
            return Ok(None);
        }
        let taken = wait_for_place(instance, called_off, stop);
        let _ = CloseHandle(waiting);
        taken
    }
}

fn wait_for_place(instance: &str, called_off: &str, stop: &str) -> Result<Option<HANDLE>> {
    unsafe {
        // Manual-reset, so a call made before this looks still reads as made, and held
        // until the place is taken.
        let called_off = CreateEventW(None, true, false, &HSTRING::from(called_off))?;
        let instance = CreateMutexW(None, true, &HSTRING::from(instance))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            signal(stop)?;
            // The mutex is the old recorder's until its process ends, and then this one's:
            // abandoned is how a mutex whose holder ended without letting go is had.
            let woken = WaitForMultipleObjects(&[instance, called_off], false, INFINITE);
            if woken != WAIT_OBJECT_0 && woken != WAIT_ABANDONED_0 {
                let _ = CloseHandle(called_off);
                let _ = CloseHandle(instance);
                return Ok(None);
            }
        }
        let called = WaitForSingleObject(called_off, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(called_off);
        if called {
            let _ = CloseHandle(instance);
            return Ok(None);
        }
        Ok(Some(instance))
    }
}

/// Sets a named event: the running recorder's, or the open viewer's. False if nothing has
/// made one by that name, which is the recorder not running or the viewer not open.
pub fn signal(event: &str) -> Result<bool> {
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(event)) {
            Ok(handle) => {
                let set = SetEvent(handle);
                let _ = CloseHandle(handle);
                set.map(|()| true)
            }
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use super::*;

    /// Names of this test's own, never the running recorder's.
    fn names(test: &str) -> [String; 4] {
        let id = std::process::id();
        ["Instance", "CalledOff", "Stop", "Waiting"]
            .map(|name| format!("Local\\Echo.Test.{test}.{name}.{id}"))
    }

    /// A recorder already running, on a thread: holds `instance` and ends without letting
    /// go, as a process does, once `stop` is set, or after `deaf` if it does not listen.
    /// Returns once it holds it.
    fn running(instance: &str, stop: &str, deaf: Option<Duration>) -> JoinHandle<()> {
        let (held, holding) = mpsc::channel();
        let (instance, stop) = (HSTRING::from(instance), HSTRING::from(stop));
        let running = thread::spawn(move || unsafe {
            let mutex = CreateMutexW(None, true, &instance).unwrap();
            let event = CreateEventW(None, false, false, &stop).unwrap();
            held.send(()).unwrap();
            match deaf {
                Some(deaf) => thread::sleep(deaf),
                None => {
                    WaitForSingleObject(event, INFINITE);
                }
            }
            let _ = CloseHandle(event);
            let _ = CloseHandle(mutex);
        });
        holding.recv().unwrap();
        running
    }

    #[test]
    fn with_none_running_the_place_is_taken_at_once() {
        let [instance, called_off, stop, waiting] = names("None");
        let taken = take_place(&instance, &called_off, &stop, &waiting).unwrap();
        assert!(taken.is_some());
    }

    #[test]
    fn the_running_one_is_asked_to_stop_and_its_place_taken_as_it_goes() {
        let [instance, called_off, stop, waiting] = names("Taken");
        let old = running(&instance, &stop, None);
        let taken = take_place(&instance, &called_off, &stop, &waiting).unwrap();
        assert!(taken.is_some());
        old.join().unwrap();
    }

    #[test]
    fn only_one_waits_to_take_the_place() {
        let [instance, called_off, stop, waiting] = names("Second");
        let old = running(&instance, &stop, Some(Duration::from_secs(1)));
        let names = (
            instance.clone(),
            called_off.clone(),
            stop.clone(),
            waiting.clone(),
        );
        let first = thread::spawn(move || {
            let (instance, called_off, stop, waiting) = names;
            take_place(&instance, &called_off, &stop, &waiting)
                .unwrap()
                .is_some()
        });
        thread::sleep(Duration::from_millis(200));
        // A second, while the first waits: it takes nothing, at once.
        let started = Instant::now();
        assert!(
            take_place(&instance, &called_off, &stop, &waiting)
                .unwrap()
                .is_none()
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(first.join().unwrap());
        old.join().unwrap();
    }

    #[test]
    fn a_wait_called_off_takes_nothing() {
        let [instance, called_off, stop, waiting] = names("CalledOff");
        let old = running(&instance, &stop, Some(Duration::from_secs(3)));
        let caller = called_off.clone();
        let started = Instant::now();
        let waiting = thread::spawn(move || {
            take_place(&instance, &caller, &stop, &waiting)
                .unwrap()
                .is_some()
        });
        thread::sleep(Duration::from_millis(200));
        assert!(
            signal(&called_off).unwrap(),
            "the waiting one made the event"
        );
        assert!(!waiting.join().unwrap());
        // Called off, not let in when the running one ended.
        assert!(started.elapsed() < Duration::from_secs(2));
        old.join().unwrap();
    }
}
