//! How every MP4 this app writes itself is begun, the recorder's clips and recordings and
//! the viewer's cuts alike: a writer for frames that are already compressed, and each
//! track added to it to be copied as it is.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSinkWriter, MF_SINK_WRITER_DISABLE_THROTTLING, MF_TRANSCODE_CONTAINERTYPE,
    MFCreateAttributes, MFCreateSinkWriterFromURL, MFTranscodeContainerType_MPEG4,
};
use windows::core::{HSTRING, Result};

/// A writer of an MP4 at `path`, whatever the file is called, for frames that are already
/// compressed. Tracks are added to it (`add_copied`), then `BeginWriting`.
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

/// Adds a track of `kind` to `writer`, its frames to be copied as they are. Gives the
/// number the writer knows the track by.
pub fn add_copied(writer: &IMFSinkWriter, kind: &IMFMediaType) -> Result<u32> {
    unsafe {
        let index = writer.AddStream(kind)?;
        // Input type equal to the stream type means "already encoded, copy it".
        writer.SetInputMediaType(index, kind, None)?;
        Ok(index)
    }
}
