//! Writes buffered frames to an MP4. The frames are already compressed, so they are copied
//! into the file as they are: nothing is decoded or encoded again.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, MF_SINK_WRITER_DISABLE_THROTTLING, MF_TRANSCODE_CONTAINERTYPE,
    MFCreateAttributes, MFCreateSample, MFCreateSinkWriterFromURL, MFSampleExtension_CleanPoint,
    MFTranscodeContainerType_MPEG4,
};
use windows::core::{HSTRING, Result};

use crate::buffer::Frame;
use crate::com::Agile;

pub struct Written {
    /// Length of the clip in 100 ns units.
    pub duration: i64,
    pub frames: usize,
}

/// Writes `frames` to `path` as MP4. `stream` is the encoder's output type; `last_duration`
/// is how long the final frame is shown, which no later frame can tell us.
///
/// The file is written under a temporary name and renamed when complete, so a half-written
/// clip never appears in the library.
pub fn write_mp4(
    path: &Path,
    stream: &IMFMediaType,
    frames: &[Frame<Agile<IMFSample>>],
    last_duration: i64,
) -> Result<Written> {
    let Some(first) = frames.first() else {
        return Ok(Written {
            duration: 0,
            frames: 0,
        });
    };
    let start = first.time;
    let partial = path.with_extension("mp4.partial");

    let result = (|| unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.expect("MFCreateAttributes succeeded without attributes");
        // The extension is not .mp4 while writing, so the container is named outright.
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        // Throttling paces writes for live capture; these frames already exist.
        attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;

        let writer =
            MFCreateSinkWriterFromURL(&HSTRING::from(partial.as_os_str()), None, &attributes)?;
        let index = writer.AddStream(stream)?;
        // Input type equal to the stream type means "already encoded, copy it".
        writer.SetInputMediaType(index, stream, None)?;
        writer.BeginWriting()?;

        for (position, frame) in frames.iter().enumerate() {
            let duration = frames
                .get(position + 1)
                .map_or(last_duration, |next| next.time - frame.time);
            // The buffer still owns the original sample and may be writing another clip
            // from it, so the timestamps go on a copy that shares the same bytes.
            let sample = MFCreateSample()?;
            for buffer in 0..frame.payload.0.GetBufferCount()? {
                sample.AddBuffer(&frame.payload.0.GetBufferByIndex(buffer)?)?;
            }
            sample.SetSampleTime(frame.time - start)?;
            sample.SetSampleDuration(duration)?;
            if frame.keyframe {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            writer.WriteSample(index, &sample)?;
        }
        writer.Finalize()
    })();

    if let Err(e) = result {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    std::fs::rename(&partial, path).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        windows::core::Error::from(e)
    })?;

    let last = frames.last().expect("frames is not empty");
    Ok(Written {
        duration: last.time - start + last_duration,
        frames: frames.len(),
    })
}
