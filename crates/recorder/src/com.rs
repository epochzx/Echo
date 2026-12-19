use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

// marks free-threaded media foundation objects send and sync
#[derive(Clone)]
pub struct Agile<T>(pub T);

unsafe impl<T> Send for Agile<T> {}
unsafe impl<T> Sync for Agile<T> {}

pub fn enter_apartment() {
    // ignore already-initialized status
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

#[cfg(test)]
pub fn start_media_foundation() {
    use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFStartup};
    enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap() };
}
