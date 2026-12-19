use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSinkWriter, MF_SINK_WRITER_DISABLE_THROTTLING, MF_TRANSCODE_CONTAINERTYPE,
    MFCreateAttributes, MFCreateSinkWriterFromURL, MFTranscodeContainerType_MPEG4,
};
use windows::core::{HSTRING, Result};

pub fn mp4_writer(path: &Path) -> Result<IMFSinkWriter> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.expect("MFCreateAttributes succeeded without attributes");
        // explicit container type needed for non-mp4 partial extension
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        // frames are pre-encoded or externally paced
        attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)
    }
}

pub fn add_copied(writer: &IMFSinkWriter, kind: &IMFMediaType) -> Result<u32> {
    unsafe {
        let index = writer.AddStream(kind)?;
        // matching input and output media types enables passthrough copy
        writer.SetInputMediaType(index, kind, None)?;
        Ok(index)
    }
}
