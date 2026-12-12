//! How the running recorder is told to do things from outside, and how it says what it is
//! doing: named Windows events and a block of shared memory. `replay-recorder clip`,
//! `record` and `stop` set the events, the viewer sets them too, and the hotkeys set the
//! clip and record events, so there is one path for every trigger. The names are in
//! `replay_core`.

use std::sync::atomic::{AtomicU32, Ordering};

pub use replay_core::control::{CLIP, RECORD, STOP};
use replay_core::control::{
    INSTANCE, RELOAD, STATUS, STATUS_HEADER, STATUS_SIZE, SWITCH, Status, WANTED, WANTED_SIZE,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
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
                _instance: instance,
            }))
        }
    }

    /// The process id of the game last asked for with the switch event.
    pub fn wanted(&self) -> u32 {
        unsafe { (*self.wanted.cast::<AtomicU32>()).load(Ordering::Acquire) }
    }

    /// Replaces the status anyone can read. The counter at the front is odd while the text
    /// is being changed, so a reader that catches it mid-write knows to look again.
    pub fn publish(&self, status: &Status) {
        let Some(text) = status.encode() else {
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
