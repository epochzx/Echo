//! Opens a clip for Windows' media library without shutting others out of its file. Given a
//! path, Windows lets nobody write the file while it is open; read through a stream of
//! ours it can be written, and even replaced, while it plays, which is how a mute is
//! written as it is made (`mutes`). ⚠️ A file replaced goes on being read as it was by
//! whatever had it open.

use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use windows::Win32::Foundation::{
    E_NOTIMPL, E_POINTER, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Media::MediaFoundation::{IMFByteStream, MFCreateMFByteStreamOnStream};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM,
    STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{HRESULT, Ref, Result, implement};

/// Windows' error for a file something else holds open.
pub const SHARING_VIOLATION: i32 = 32;

/// The clip at `path`, for the media library to read. Its file can be written and
/// replaced meanwhile. ⚠️ Deleted as well, unless something keeps it ([`keep`]).
pub fn stream(path: &Path) -> Result<IMFByteStream> {
    let file = open(
        path,
        FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0,
    )?;
    let stream: IStream = Reading {
        file,
        at: Mutex::new(0),
    }
    .into();
    unsafe { MFCreateMFByteStreamOnStream(&stream) }
}

/// Keeps the file at `path` from being deleted, moved or replaced for as long as what is
/// given back is held: the recorder deletes the oldest clips past the storage limit, and
/// passes over one it cannot. It can still be written.
pub fn keep(path: &Path) -> io::Result<File> {
    open(path, FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
}

/// Opens a file to read, tried for a moment where something has it to itself: its sound
/// tracks may be changing places (`echo_core::tracks::lead`), which takes a millisecond.
fn open(path: &Path, share: u32) -> io::Result<File> {
    const TRIES: u32 = 10;
    const WAIT: Duration = Duration::from_millis(5);
    let mut tried = 1;
    loop {
        match File::options().read(true).share_mode(share).open(path) {
            Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) && tried < TRIES => {
                std::thread::sleep(WAIT);
                tried += 1;
            }
            opened => return opened,
        }
    }
}

/// A file being read, and where in it.
#[implement(IStream)]
struct Reading {
    file: File,
    at: Mutex<u64>,
}

impl ISequentialStream_Impl for Reading_Impl {
    fn Read(&self, into: *mut core::ffi::c_void, count: u32, read: *mut u32) -> HRESULT {
        if into.is_null() {
            return E_POINTER;
        }
        let into = unsafe { std::slice::from_raw_parts_mut(into.cast::<u8>(), count as usize) };
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        let mut done = 0;
        let mut failed = None;
        while done < into.len() {
            match self.file.seek_read(&mut into[done..], *at) {
                Ok(0) => break,
                Ok(more) => {
                    done += more;
                    *at += more as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    failed = Some(windows::core::Error::from(e).code());
                    break;
                }
            }
        }
        if !read.is_null() {
            unsafe { *read = done as u32 };
        }
        match failed {
            Some(code) => code,
            None if done < into.len() => S_FALSE,
            None => S_OK,
        }
    }

    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for Reading_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let mut at = self.at.lock().unwrap_or_else(|e| e.into_inner());
        let from = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.file.metadata()?.len(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *at = from
            .checked_add_signed(by)
            .ok_or(windows::core::Error::from(STG_E_INVALIDFUNCTION))?;
        if !now.is_null() {
            unsafe { *now = *at };
        }
        Ok(())
    }

    fn Stat(&self, details: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if details.is_null() {
            return Err(E_POINTER.into());
        }
        let said = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.file.metadata()?.len(),
            ..Default::default()
        };
        unsafe { details.write(said) };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}
