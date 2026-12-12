//! Small helpers around COM.

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

/// Lets a Media Foundation object cross threads. Media Foundation's samples, buffers, media
/// types and transforms are free-threaded, but the bindings do not mark them `Send`.
#[derive(Clone)]
pub struct Agile<T>(pub T);

unsafe impl<T> Send for Agile<T> {}
unsafe impl<T> Sync for Agile<T> {}

/// Puts the calling thread in the multithreaded apartment. Every thread that touches COM
/// calls this first.
pub fn enter_apartment() {
    // Already-initialised is a success code; a different apartment on a thread we made
    // ourselves cannot happen.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Readies a test's thread for Media Foundation, as the recorder readies its own when
/// it starts.
#[cfg(test)]
pub fn start_media_foundation() {
    use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFStartup};
    enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap() };
}
