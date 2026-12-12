//! Takes sound from Windows on time.
//!
//! Windows keeps about 30 ms of a program's sound (a process loopback) for whoever reads
//! it, whatever it is asked to keep, and says nothing of what it lets go: a reader that
//! comes back later than that has a hole in its sound. A device's own stream keeps the
//! half second asked for. The sound thread opens devices, looks for Discord and gives
//! files their tracks, any of which can keep it longer than 30 ms, and with every
//! processor busy it is kept waiting longer still. So one thread does nothing but copy
//! what every open stream holds into memory, every 5 ms and ahead of anything that is not
//! sound, for the sound thread to take when it gets to it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::thread::Thread;
use std::time::Duration;

use windows::Win32::Media::Audio::{AUDCLNT_BUFFERFLAGS_SILENT, IAudioCaptureClient};
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
    THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::core::{Error, Result, w};

use crate::com::{Agile, enter_apartment};
use crate::timeline::CHANNELS;

/// How often the streams are read: a program's sound comes 10 ms at a time and Windows
/// keeps three or four of those.
const EVERY: Duration = Duration::from_millis(5);
/// Packets kept for a sound thread that is not taking them, which is 5 s of a stream.
/// Past that the newest are let go, so a sound thread that has stopped costs no memory.
const KEPT: usize = 500;

/// One packet of a stream as Windows gave it: its flags, its stamp, and its samples copied
/// out, which are silence for a packet Windows marks silent.
pub struct Packet {
    pub flags: u32,
    pub stamp: u64,
    pub samples: Vec<i16>,
}

/// A stream being read. Dropped, it is read no more.
pub struct Listening {
    key: u64,
    packets: Receiver<Result<Packet>>,
}

/// A stream as the reader holds it.
struct Stream {
    key: u64,
    capture: Agile<IAudioCaptureClient>,
    to: SyncSender<Result<Packet>>,
    /// The stream gave out and is read no more.
    over: bool,
    /// Why it gave out, until the sound thread has been told.
    failed: Option<Error>,
}

/// The streams being read. The sound thread adds and takes away; the reader reads.
static STREAMS: Mutex<Vec<Stream>> = Mutex::new(Vec::new());
/// The one thread that reads them, started with the first stream.
static READER: OnceLock<Thread> = OnceLock::new();
/// The next stream's key.
static KEYS: AtomicU64 = AtomicU64::new(0);

impl Listening {
    /// Has the reader take what `capture`'s stream holds, from now on.
    pub fn to(capture: &IAudioCaptureClient) -> Self {
        let (to, packets) = mpsc::sync_channel(KEPT);
        let key = KEYS.fetch_add(1, Ordering::Relaxed);
        STREAMS.lock().unwrap().push(Stream {
            key,
            capture: Agile(capture.clone()),
            to,
            over: false,
            failed: None,
        });
        READER
            .get_or_init(|| {
                std::thread::Builder::new()
                    .name("sound reader".into())
                    .spawn(run)
                    .expect("spawning a thread")
                    .thread()
                    .clone()
            })
            .unpark();
        Self { key, packets }
    }

    /// The oldest packet read that has not been taken yet, or why the stream gave out.
    pub fn next(&self) -> Option<Result<Packet>> {
        self.packets.try_recv().ok()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        // The reader holds the list only while it reads, so this waits a moment at most,
        // and the stream is not touched again once it returns.
        STREAMS
            .lock()
            .unwrap()
            .retain(|stream| stream.key != self.key);
    }
}

fn run() {
    enter_apartment();
    hurry();
    loop {
        // Never waited for: the sound thread holds the list only to add a stream or take
        // one away, and a look that finds it held is made up for 5 ms later.
        if let Ok(mut streams) = STREAMS.try_lock() {
            if streams.is_empty() {
                drop(streams);
                // Nothing is recorded: asleep until a stream is opened.
                std::thread::park();
                continue;
            }
            for stream in streams.iter_mut() {
                stream.read();
            }
        }
        std::thread::sleep(EVERY);
    }
}

/// Puts the calling thread ahead of everything that is not sound: in Windows' own class
/// for threads that play and record it, or, where Windows will not have that, at the
/// highest priority an ordinary program's thread has. It runs for microseconds at a time.
fn hurry() {
    unsafe {
        let mut task = 0;
        if AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task).is_err() {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }
    }
}

impl Stream {
    fn read(&mut self) {
        if !self.over
            && let Err(e) = unsafe { self.take() }
        {
            self.over = true;
            self.failed = Some(e);
        }
        // Said until it is heard: a full queue must not hide that the stream gave out.
        if let Some(e) = self.failed.take()
            && let Err(TrySendError::Full(Err(e))) = self.to.try_send(Err(e))
        {
            self.failed = Some(e);
        }
    }

    /// Copies out every packet Windows holds for the stream.
    unsafe fn take(&mut self) -> Result<()> {
        let capture = &self.capture.0;
        unsafe {
            while capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags, mut stamp) = (0, 0, 0);
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut stamp))?;
                let count = frames as usize * CHANNELS;
                let silent = data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let samples = if silent {
                    vec![0; count]
                } else {
                    std::slice::from_raw_parts(data.cast::<i16>(), count).to_vec()
                };
                capture.ReleaseBuffer(frames)?;
                // Never waited for either: with the queue full, this packet is let go.
                let _ = self.to.try_send(Ok(Packet {
                    flags,
                    stamp,
                    samples,
                }));
            }
        }
        Ok(())
    }
}
