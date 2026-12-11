//! Compresses sound to AAC with the encoder that ships with Windows.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{Error, GUID, Result};

use crate::timeline::{CHANNELS, RATE, time_of};

/// Sample frames in one compressed frame. Sound goes in in blocks of exactly this.
pub const FRAME: usize = 1024;

/// How long one compressed frame plays, in 100 ns units.
pub const FRAME_TIME: i64 = 213_334;

/// Windows' AAC encoder (`CLSID_AACMFTEncoder`). Asked for by identity: a search by format
/// could return any encoder another program has installed.
const ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

const BYTES_PER_FRAME: u32 = (CHANNELS * size_of::<i16>()) as u32;

pub struct Aac {
    transform: IMFTransform,
    /// The encoder writes each frame here before it is copied to a buffer of its own size.
    scratch: IMFMediaBuffer,
    /// When each block that went in started. One compressed frame comes out per block, in
    /// order, though not always at once.
    pending: VecDeque<i64>,
}

impl Aac {
    /// An encoder for 48 kHz stereo at `bitrate` bits a second.
    pub fn new(bitrate: u32) -> Result<Self> {
        unsafe {
            let transform: IMFTransform = CoCreateInstance(&ENCODER, None, CLSCTX_INPROC_SERVER)?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, BYTES_PER_FRAME)?;
            input.SetUINT32(
                &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                RATE as u32 * BYTES_PER_FRAME,
            )?;
            input.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
            // This encoder offers its output types only once it knows its input.
            transform.SetInputType(0, &input, 0)?;
            transform.SetOutputType(0, &output_type(&transform, bitrate)?, 0)?;

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let size = transform.GetOutputStreamInfo(0)?.cbSize.max(8192);
            Ok(Self {
                transform,
                scratch: MFCreateMemoryBuffer(size)?,
                pending: VecDeque::new(),
            })
        }
    }

    /// The compressed stream's type, including the header a file needs.
    pub fn stream(&self) -> Result<IMFMediaType> {
        unsafe { self.transform.GetOutputCurrentType(0) }
    }

    /// Compresses one block of `FRAME` sample frames that starts at sample frame `position`
    /// on the clock. Each compressed frame that comes out is passed to `sink` with its time.
    ///
    /// A frame is stamped with the time of the block it was made from. The encoder gives
    /// frames back two blocks late, but a decoder then plays each sample exactly where its
    /// stamp says: the ignored test below measures it, and the offset is zero.
    pub fn encode(
        &mut self,
        pcm: &[i16],
        position: i64,
        mut sink: impl FnMut(IMFSample, i64),
    ) -> Result<()> {
        unsafe {
            let time = time_of(position);
            let bytes = size_of_val(pcm) as u32;
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), data, bytes as usize);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(FRAME_TIME)?;
            self.transform.ProcessInput(0, &sample, 0)?;
            self.pending.push_back(time);

            while let Some(frame) = self.take()? {
                if let Some(time) = self.pending.pop_front() {
                    frame.SetSampleTime(time)?;
                    frame.SetSampleDuration(FRAME_TIME)?;
                    sink(frame, time);
                }
            }
            Ok(())
        }
    }

    /// The next compressed frame, if the encoder has one ready.
    unsafe fn take(&mut self) -> Result<Option<IMFSample>> {
        unsafe {
            self.scratch.SetCurrentLength(0)?;
            let holder = MFCreateSample()?;
            holder.AddBuffer(&self.scratch)?;
            let mut output = MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(Some(holder)),
                ..Default::default()
            };
            let mut status = 0;
            let result =
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
            drop(ManuallyDrop::take(&mut output.pSample));
            drop(ManuallyDrop::take(&mut output.pEvents));
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(e),
            }

            // The scratch buffer is sized for the worst case. The frame is kept for as long
            // as the replay buffer holds it, so it gets a buffer of exactly its own size.
            let length = self.scratch.GetCurrentLength()?;
            let exact = MFCreateMemoryBuffer(length)?;
            let (mut from, mut to) = (std::ptr::null_mut(), std::ptr::null_mut());
            self.scratch.Lock(&mut from, None, None)?;
            exact.Lock(&mut to, None, None)?;
            std::ptr::copy_nonoverlapping(from, to, length as usize);
            exact.Unlock()?;
            self.scratch.Unlock()?;
            exact.SetCurrentLength(length)?;
            let frame = MFCreateSample()?;
            frame.AddBuffer(&exact)?;
            Ok(Some(frame))
        }
    }
}

/// The encoder's own output type for raw AAC at this bitrate. Taken from its list, not
/// built by hand, so it carries the stream header exactly as the encoder writes it.
unsafe fn output_type(transform: &IMFTransform, bitrate: u32) -> Result<IMFMediaType> {
    unsafe {
        for index in 0.. {
            let candidate = match transform.GetOutputAvailableType(0, index) {
                Ok(candidate) => candidate,
                Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
                Err(e) => return Err(e),
            };
            let value = |key| candidate.GetUINT32(key).unwrap_or(0);
            if value(&MF_MT_AUDIO_SAMPLES_PER_SECOND) == RATE as u32
                && value(&MF_MT_AUDIO_NUM_CHANNELS) == CHANNELS as u32
                && value(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND) == bitrate / 8
                && value(&MF_MT_AAC_PAYLOAD_TYPE) == 0
            {
                return Ok(candidate);
            }
        }
        Err(Error::new(
            MF_E_INVALIDMEDIATYPE,
            format!(
                "the AAC encoder has no {} kbps stereo setting",
                bitrate / 1000
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Frame;
    use crate::clip::{Stream, write_mp4};
    use crate::com::{Agile, enter_apartment};

    /// Writes two seconds of silence with one click in it, for measuring where a decoder
    /// puts the click: `ffmpeg -i <file> -f s16le -` and find the loudest sample. It should
    /// be sample frame `CLICK`. The file's path is printed.
    #[test]
    #[ignore = "writes a file for ffmpeg to measure the encoder's delay"]
    fn a_click_comes_back_where_it_went_in() {
        const CLICK: usize = 48_000;
        enter_apartment();
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap() };
        let mut encoder = Aac::new(192_000).unwrap();
        let mut frames = Vec::new();
        for block in 0..100 {
            let mut pcm = [0i16; FRAME * CHANNELS];
            if let Some(at) = CLICK.checked_sub(block * FRAME).filter(|at| *at < FRAME) {
                pcm[at * CHANNELS..(at + 1) * CHANNELS].fill(i16::MAX);
            }
            encoder
                .encode(&pcm, (block * FRAME) as i64, |sample, time| {
                    frames.push(Frame {
                        time,
                        keyframe: true,
                        payload: Agile(sample),
                    });
                })
                .unwrap();
        }
        let path = std::env::temp_dir().join("replay-click.mp4");
        let stream = encoder.stream().unwrap();
        // Cut the way a clip is: only frames stamped at or after the start are written.
        let start = time_of(FRAME as i64 * 10);
        let frames: Vec<_> = frames.into_iter().filter(|f| f.time >= start).collect();
        write_mp4(
            &path,
            start,
            &[Stream {
                media: &stream,
                frames: &frames,
                last_duration: FRAME_TIME,
            }],
        )
        .unwrap();
        println!(
            "{} holds {} frames; the click belongs at sample frame {}",
            path.display(),
            frames.len(),
            CLICK - FRAME * 10
        );
    }
}
