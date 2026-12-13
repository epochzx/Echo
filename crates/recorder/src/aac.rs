//! Compresses sound to AAC with the encoder that ships with Windows.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{Error, GUID, Result};

use crate::buffer::Bytes;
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
        mut sink: impl FnMut(Bytes, i64),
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
                    sink(frame, time);
                }
            }
            Ok(())
        }
    }

    /// Has the encoder give up the frames it still holds, for when no more sound is to
    /// come: it keeps the last blocks back until it has seen what follows them. Each goes
    /// to `sink` as from `encode`. The encoder is not given sound again afterwards.
    pub fn finish(&mut self, mut sink: impl FnMut(Bytes, i64)) -> Result<()> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
            while let Some(frame) = self.take()? {
                if let Some(time) = self.pending.pop_front() {
                    sink(frame, time);
                }
            }
            Ok(())
        }
    }

    /// The next compressed frame, if the encoder has one ready.
    unsafe fn take(&mut self) -> Result<Option<Bytes>> {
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
            // as the replay buffer holds it, so it is kept as its own bytes and no more.
            let (mut from, mut length) = (std::ptr::null_mut(), 0);
            self.scratch.Lock(&mut from, None, Some(&mut length))?;
            let frame = Bytes::from(std::slice::from_raw_parts(from, length as usize));
            self.scratch.Unlock()?;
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
    use crate::clip::{Frames, Stream, write_mp4};
    use crate::com::start_media_foundation;

    /// What an encoder holds for as long as it lives, whatever it is given: seven are
    /// made, each given a few blocks, and let go, twenty times over. Prints what the
    /// seven held and what was left once they were gone, which must not climb: the
    /// recorder makes encoders for every clip.
    #[test]
    #[ignore = "makes and lets go of 140 encoders, to print what they hold"]
    fn encoders_let_go_give_their_memory_back() {
        const ROUNDS: usize = 20;
        start_media_foundation();
        let private = crate::memory::private;
        let pcm = [100i16; FRAME * CHANNELS];
        let start = private();
        let (mut held, mut left) = (Vec::new(), Vec::new());
        for _ in 0..ROUNDS {
            let mut encoders: Vec<Aac> = (0..7).map(|_| Aac::new(192_000).unwrap()).collect();
            for block in 0..5 {
                for encoder in &mut encoders {
                    encoder
                        .encode(&pcm, block * FRAME as i64, |_, _| {})
                        .unwrap();
                }
            }
            held.push(private() - start);
            drop(encoders);
            left.push(private() - start);
        }
        println!(
            "seven encoders held {:.1} MB the first time and {:.1} MB the last; once gone \
             they left {:.1} MB the first time, {:.1} MB the last and {:.1} MB at most",
            held[0],
            held[ROUNDS - 1],
            left[0],
            left[ROUNDS - 1],
            left.iter().copied().fold(0.0, f64::max)
        );
        assert!(
            left[ROUNDS - 1] < left[0] + 5.0,
            "encoders let go leave memory behind: {left:?}"
        );
    }

    #[test]
    fn an_encoder_asked_to_finish_gives_a_frame_for_every_block() {
        start_media_foundation();
        let mut encoder = Aac::new(192_000).unwrap();
        let pcm = [100i16; FRAME * CHANNELS];
        let mut times = Vec::new();
        for block in 0..10 {
            encoder
                .encode(&pcm, block * FRAME as i64, |_, time| times.push(time))
                .unwrap();
        }
        // It keeps its last frames back until it has seen what follows them.
        assert!(
            times.len() < 10,
            "{} frames before it was asked",
            times.len()
        );
        encoder.finish(|_, time| times.push(time)).unwrap();
        let blocks: Vec<i64> = (0..10).map(|block| time_of(block * FRAME as i64)).collect();
        assert_eq!(times, blocks);
    }

    /// Writes two seconds of silence with one click in it, for measuring where a decoder
    /// puts the click: `ffmpeg -i <file> -f s16le -` and find the loudest sample. It should
    /// be sample frame `CLICK`. The file's path is printed.
    #[test]
    #[ignore = "writes a file for ffmpeg to measure the encoder's delay"]
    fn a_click_comes_back_where_it_went_in() {
        const CLICK: usize = 48_000;
        start_media_foundation();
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
                        payload: sample,
                    });
                })
                .unwrap();
        }
        let path = std::env::temp_dir().join("echo-click.mp4");
        // The last run's is not written over: it goes, or this one would be " (2)".
        let _ = std::fs::remove_file(&path);
        let stream = encoder.stream().unwrap();
        // Cut the way a clip is: only frames stamped at or after the start are written.
        let start = time_of(FRAME as i64 * 10);
        let frames: Vec<_> = frames.into_iter().filter(|f| f.time >= start).collect();
        let path = write_mp4(
            &path,
            start,
            &[Stream {
                media: &stream,
                frames: Frames::Kept(&frames),
                last_duration: FRAME_TIME,
            }],
            &[],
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
