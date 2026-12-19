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

// poll interval for ~30 ms process loopback buffer
const EVERY: Duration = Duration::from_millis(5);
// max queued packets (~5 s), newest dropped when full
const KEPT: usize = 500;

// silent packets arrive zero-filled
pub struct Packet {
    pub flags: u32,
    pub stamp: u64,
    pub samples: Vec<i16>,
}

pub struct Listening {
    key: u64,
    packets: Receiver<Result<Packet>>,
}

struct Stream {
    key: u64,
    capture: Agile<IAudioCaptureClient>,
    to: SyncSender<Result<Packet>>,
    over: bool,
    // pending error until channel accepts it
    failed: Option<Error>,
}

static STREAMS: Mutex<Vec<Stream>> = Mutex::new(Vec::new());
static READER: OnceLock<Thread> = OnceLock::new();
static KEYS: AtomicU64 = AtomicU64::new(0);

impl Listening {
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

    pub fn next(&self) -> Option<Result<Packet>> {
        self.packets.try_recv().ok()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        // guarantees reader stops touching stream before return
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
        // try lock to avoid blocking on stream add/remove
        if let Ok(mut streams) = STREAMS.try_lock() {
            if streams.is_empty() {
                drop(streams);
                // park until stream opens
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

// raise thread to mmcss audio or time-critical priority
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
        // retain error until channel has space
        if let Some(e) = self.failed.take()
            && let Err(TrySendError::Full(Err(e))) = self.to.try_send(Err(e))
        {
            self.failed = Some(e);
        }
    }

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
                // drop packet if queue full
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
