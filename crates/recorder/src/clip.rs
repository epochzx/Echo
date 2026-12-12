//! Writes buffered frames to an MP4, picture and sound. The frames are already compressed,
//! so they are copied into the file as they are: nothing is decoded or encoded again.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSinkWriter, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_TRANSCODE_CONTAINERTYPE, MFCreateAttributes, MFCreateSample, MFCreateSinkWriterFromURL,
    MFSampleExtension_CleanPoint, MFTranscodeContainerType_MPEG4,
};
use windows::core::{HSTRING, Result};

use echo_core::library::unfinished;
use echo_core::tracks;

use crate::buffer::Frame;
use crate::com::Agile;

/// One track of a clip: the picture, or one of the sound tracks.
pub struct Stream<'a> {
    /// The encoder's output type, which carries the headers the file needs.
    pub media: &'a IMFMediaType,
    pub frames: &'a [Frame<Agile<IMFSample>>],
    /// How long the final frame lasts, which no later frame can tell us.
    pub last_duration: i64,
}

/// A writer of an MP4 at `path`, whatever the file is called, for frames that are already
/// compressed. Streams are added to it, then `BeginWriting`.
pub fn mp4_writer(path: &Path) -> Result<IMFSinkWriter> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.expect("MFCreateAttributes succeeded without attributes");
        // The extension is not .mp4 while writing, so the container is named outright.
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        // Throttling holds a writer back to the pace of a live source; these frames
        // already exist, or arrive at their own pace.
        attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)
    }
}

/// A sample for a file, made from a buffered frame: at `time` in the file, lasting
/// `duration`. The buffer still owns the original and may be writing another file from
/// it, so the timestamps go on a copy that shares the same bytes.
pub fn stamped(frame: &Frame<Agile<IMFSample>>, time: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample()?;
        for buffer in 0..frame.payload.0.GetBufferCount()? {
            sample.AddBuffer(&frame.payload.0.GetBufferByIndex(buffer)?)?;
        }
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        if frame.keyframe {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        Ok(sample)
    }
}

/// Writes `streams` to `path` as MP4, as tracks in the order given. `start` is the time on
/// the recorder's clock that becomes zero in the file.
///
/// The file is written under a temporary name and renamed when complete, so a half-written
/// clip never appears in the library.
pub fn write_mp4(path: &Path, start: i64, streams: &[Stream]) -> Result<()> {
    let partial = unfinished(path);

    // A file plays back best with its tracks interleaved, so frames are written in the order
    // they happened, whichever track they belong to.
    let mut order: Vec<(i64, usize, usize)> = streams
        .iter()
        .enumerate()
        .flat_map(|(stream, each)| {
            each.frames
                .iter()
                .enumerate()
                .map(move |(position, frame)| (frame.time, stream, position))
        })
        .collect();
    order.sort_unstable();

    let result = (|| unsafe {
        let writer = mp4_writer(&partial)?;
        let mut indexes = Vec::with_capacity(streams.len());
        for stream in streams {
            let index = writer.AddStream(stream.media)?;
            // Input type equal to the stream type means "already encoded, copy it".
            writer.SetInputMediaType(index, stream.media, None)?;
            indexes.push(index);
        }
        writer.BeginWriting()?;

        for (_, stream, position) in order {
            let frames = streams[stream].frames;
            let frame = &frames[position];
            let duration = frames
                .get(position + 1)
                .map_or(streams[stream].last_duration, |next| next.time - frame.time);
            let sample = stamped(frame, frame.time - start, duration)?;
            writer.WriteSample(indexes[stream], &sample)?;
        }
        writer.Finalize()
    })();

    if let Err(e) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    // The clip is whole and plays either way, so a failure here is not a failed save.
    if let Err(e) = tracks::play_first_sound_track_only(&partial) {
        eprintln!("every sound track is marked to play at once: {e}");
    }
    std::fs::rename(&partial, path).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        windows::core::Error::from(e)
    })
}
