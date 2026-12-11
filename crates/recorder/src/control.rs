//! How the running recorder is told to do things from outside: two named Windows events.
//! `replay-recorder clip` and `replay-recorder stop` set them, and the hotkey sets the clip
//! event too, so there is one path for every trigger.

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
};
use windows::core::{HSTRING, Result};

const INSTANCE: &str = "Local\\Replay.Recorder";
pub const CLIP: &str = "Local\\Replay.Recorder.Clip";
pub const STOP: &str = "Local\\Replay.Recorder.Stop";

/// Held by the one running recorder for as long as it lives.
pub struct Control {
    pub clip: HANDLE,
    pub stop: HANDLE,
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
            // Auto-reset: each signal is one request.
            Ok(Some(Self {
                clip: CreateEventW(None, false, false, &HSTRING::from(CLIP))?,
                stop: CreateEventW(None, false, false, &HSTRING::from(STOP))?,
                _instance: instance,
            }))
        }
    }
}

/// Signals the running recorder. False if none is running.
pub fn signal(event: &str) -> Result<bool> {
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(event)) {
            Ok(handle) => {
                SetEvent(handle)?;
                Ok(true)
            }
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Ok(false),
            Err(e) => Err(e),
        }
    }
}
