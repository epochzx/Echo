use std::path::{Path, PathBuf};

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaBuffer_Impl, IMFMediaType, IMFSample, IMFSinkWriter,
    MF_SINK_WRITER_ALL_STREAMS, MF_SINK_WRITER_STATISTICS, MFCreateSample,
    MFSampleExtension_CleanPoint,
};
use windows::core::{Result, implement};

use echo_core::library::{complete, unfinished};
use echo_core::writer::{add_copied, mp4_writer};
use echo_core::{mp4, tracks};

use crate::buffer::{Bytes, Frame};
use crate::spill::Held;

pub struct Stream<'a> {
    pub media: &'a IMFMediaType,
    pub frames: Frames<'a>,
    // fallback duration for final frame
    pub last_duration: i64,
}

#[derive(Clone, Copy)]
pub enum Frames<'a> {
    Kept(&'a [Frame<Bytes>]),
    Held(&'a [Frame<Held>]),
}

impl Frames<'_> {
    fn len(self) -> usize {
        match self {
            Self::Kept(frames) => frames.len(),
            Self::Held(frames) => frames.len(),
        }
    }

    fn time(self, index: usize) -> i64 {
        match self {
            Self::Kept(frames) => frames[index].time,
            Self::Held(frames) => frames[index].time,
        }
    }

    fn frame(self, index: usize) -> Result<Frame<Bytes>> {
        match self {
            Self::Kept(frames) => Ok(frames[index].clone()),
            Self::Held(frames) => {
                let frame = &frames[index];
                Ok(Frame {
                    time: frame.time,
                    keyframe: frame.keyframe,
                    payload: frame.payload.bytes().map_err(windows::core::Error::from)?,
                })
            }
        }
    }
}

// zero-copy media foundation buffer wrapper around shared frame bytes
#[implement(IMFMediaBuffer)]
struct Shared(Bytes);

impl Shared {
    fn length(&self) -> u32 {
        u32::try_from(self.0.len()).expect("a compressed frame is far under 4 GB")
    }
}

impl IMFMediaBuffer_Impl for Shared_Impl {
    fn Lock(&self, bytes: *mut *mut u8, most: *mut u32, current: *mut u32) -> Result<()> {
        if bytes.is_null() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            *bytes = self.0.as_ptr().cast_mut();
            if !most.is_null() {
                *most = self.length();
            }
            if !current.is_null() {
                *current = self.length();
            }
        }
        Ok(())
    }

    fn Unlock(&self) -> Result<()> {
        Ok(())
    }

    fn GetCurrentLength(&self) -> Result<u32> {
        Ok(self.length())
    }

    // immutable view, length cannot change
    fn SetCurrentLength(&self, length: u32) -> Result<()> {
        if length == self.length() {
            Ok(())
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn GetMaxLength(&self) -> Result<u32> {
        Ok(self.length())
    }
}

// wraps shared frame bytes in fresh media foundation sample
pub fn stamped(frame: &Frame<Bytes>, time: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample()?;
        let bytes: IMFMediaBuffer = Shared(Bytes::clone(&frame.payload)).into();
        sample.AddBuffer(&bytes)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        if frame.keyframe {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        Ok(sample)
    }
}

// max bytes queued in sink writer before backpressure
const QUEUED_MOST: u32 = 64 << 20;

// backpressure for disk-backed frames so sink writer does not buffer whole clip in ram
fn keep_up(writer: &IMFSinkWriter) -> Result<()> {
    const STUCK: std::time::Duration = std::time::Duration::from_secs(10);
    let mut written = None;
    let mut since = std::time::Instant::now();
    loop {
        let mut statistics = MF_SINK_WRITER_STATISTICS {
            cb: size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
            ..Default::default()
        };
        unsafe { writer.GetStatistics(MF_SINK_WRITER_ALL_STREAMS.0, &mut statistics)? };
        if statistics.dwByteCountQueued <= QUEUED_MOST {
            return Ok(());
        }
        if written != Some(statistics.qwByteCountProcessed) {
            written = Some(statistics.qwByteCountProcessed);
            since = std::time::Instant::now();
        } else if since.elapsed() > STUCK {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

// writes temp mp4 rebased to start then marks sounds and atomically renames
pub fn write_mp4(path: &Path, start: i64, streams: &[Stream], held: &[u8]) -> Result<PathBuf> {
    let partial = unfinished(path);

    // interleave all tracks by timestamp
    let mut order: Vec<(i64, usize, usize)> = streams
        .iter()
        .enumerate()
        .flat_map(|(stream, each)| {
            (0..each.frames.len())
                .map(move |position| (each.frames.time(position), stream, position))
        })
        .collect();
    order.sort_unstable();

    let result = (|| unsafe {
        let writer = mp4_writer(&partial)?;
        let mut indexes = Vec::with_capacity(streams.len());
        for stream in streams {
            indexes.push(add_copied(&writer, stream.media)?);
        }
        writer.BeginWriting()?;

        for (_, stream, position) in order {
            let frames = streams[stream].frames;
            if matches!(frames, Frames::Held(_)) {
                keep_up(&writer)?;
            }
            let frame = frames.frame(position)?;
            let duration = if position + 1 < frames.len() {
                frames.time(position + 1) - frame.time
            } else {
                streams[stream].last_duration
            };
            let sample = stamped(&frame, frame.time - start, duration)?;
            writer.WriteSample(indexes[stream], &sample)?;
        }
        writer.Finalize()
    })();

    if let Err(e) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    tracks::settle(&partial);
    if !held.is_empty()
        && let Err(e) = mp4::mark_sounds(&partial, held)
    {
        // clip still playable without track sound marks
        eprintln!("what the clip's sound tracks hold was not written into it: {e}");
    }
    complete(path).map_err(|e| {
        eprintln!("the clip is whole, and is kept as {}", partial.display());
        windows::core::Error::from(e)
    })
}
