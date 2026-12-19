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

pub struct Control {
    pub clip: HANDLE,
    pub stop: HANDLE,
    pub reload: HANDLE,
    pub switch: HANDLE,
    pub record: HANDLE,
    // shared status memory, freed on exit
    status: *mut u8,
    // shared memory for requested switch pid
    wanted: *mut u8,
    // held during shutdown until exit
    stopping: Option<HANDLE>,
    _instance: HANDLE,
}

impl Control {
    // none if recorder already running
    pub fn claim() -> Result<Option<Self>> {
        unsafe {
            let instance = CreateMutexW(None, true, &HSTRING::from(INSTANCE))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                return Ok(None);
            }
            Self::hold(instance)
        }
    }

    // stops running recorder and takes over, none if cancelled or another already waiting
    pub fn replace() -> Result<Option<Self>> {
        match take_place(INSTANCE, REPLACE_CALLED_OFF, STOP, REPLACING)? {
            Some(instance) => unsafe { Self::hold(instance) },
            None => Ok(None),
        }
    }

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
            // auto-reset, one signal per request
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

    // lets viewer opened after exit wait for teardown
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
            // drop instance mutex before stopping marker so viewer sees recorder gone
            let _ = CloseHandle(self._instance);
            if let Some(stopping) = self.stopping.take() {
                let _ = CloseHandle(stopping);
            }
        }
    }
}

impl Control {
    // pid last requested by switch event
    pub fn wanted(&self) -> u32 {
        unsafe { (*self.wanted.cast::<AtomicU32>()).load(Ordering::Acquire) }
    }

    // seqlock write, odd counter while updating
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
        // wake open viewer immediately
        let _ = signal(VIEWER_LOOK);
    }
}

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
        // manual-reset so early cancel stays visible
        let called_off = CreateEventW(None, true, false, &HSTRING::from(called_off))?;
        let instance = CreateMutexW(None, true, &HSTRING::from(instance))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            signal(stop)?;
            // abandoned means prior process exited without releasing mutex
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

// false if named event does not exist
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

    fn names(test: &str) -> [String; 4] {
        let id = std::process::id();
        ["Instance", "CalledOff", "Stop", "Waiting"]
            .map(|name| format!("Local\\Echo.Test.{test}.{name}.{id}"))
    }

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
        assert!(started.elapsed() < Duration::from_secs(2));
        old.join().unwrap();
    }
}
