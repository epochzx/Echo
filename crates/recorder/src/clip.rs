//! Writes buffered frames to an MP4, picture and sound. The frames are already compressed,
//! so they are copied into the file as they are: nothing is decoded or encoded again.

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

/// One track of a clip: the picture, or one of the sound tracks.
pub struct Stream<'a> {
    /// The encoder's output type, which carries the headers the file needs.
    pub media: &'a IMFMediaType,
    pub frames: Frames<'a>,
    /// How long the final frame lasts, which no later frame can tell us.
    pub last_duration: i64,
}

/// A track's frames: in memory, or the replay buffer's, some of which may be on the drive
/// and are read as they are written.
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

    /// The frame at `index` with its bytes, read from the drive if it is there.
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

/// A buffered frame's bytes as Media Foundation reads them, without a copy: the replay
/// buffer and every file being written from it share the one allocation. A file's writer
/// only reads a frame it is given to copy into the file as it is.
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

    /// The bytes are the frame, whole: there is no shorter or longer one to make of them.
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

/// A sample for a file, made from a buffered frame: at `time` in the file, lasting
/// `duration`. The buffer still owns the frame and may be writing another file from it,
/// so the sample is new and only shares the bytes.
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

/// The most bytes a file's writer is let hold waiting to be written.
const QUEUED_MOST: u32 = 64 << 20;

/// Waits while `writer` has more than [`QUEUED_MOST`] waiting to be written. It takes
/// frames as fast as it is given them and writes them when it can. Frames read from the
/// drive are each memory of their own, so without this a long clip could be in memory
/// whole.
///
/// A writer that has written nothing for [`STUCK`] is waited for no more: the next sample
/// it is given says what is wrong, or is written when it can be.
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

/// Writes `streams` to `path` as MP4, as tracks in the order given. `start` is the time on
/// the recorder's clock that becomes zero in the file. `held` is what each sound track
/// holds, a bit for each sound, written into the file; nothing for a file not to say it.
///
/// The file is written under a temporary name and renamed when complete, so a half-written
/// clip never appears in the library, nor one without its marks. The name is never taken
/// from a file already there (`library::complete`): gives the one it got. A clip that
/// cannot be given one stays under its temporary name, whole.
pub fn write_mp4(path: &Path, start: i64, streams: &[Stream], held: &[u8]) -> Result<PathBuf> {
    let partial = unfinished(path);

    // A file plays back best with its tracks interleaved, so frames are written in the order
    // they happened, whichever track they belong to.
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
        // The clip is whole and plays; only muting one of its sounds is lost.
        eprintln!("what the clip's sound tracks hold was not written into it: {e}");
    }
    complete(path).map_err(|e| {
        eprintln!("the clip is whole, and is kept as {}", partial.display());
        windows::core::Error::from(e)
    })
}
