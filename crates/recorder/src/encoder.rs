//! The GPU's hardware video encoder, driven as a Media Foundation transform. Frames go in as
//! NV12 textures that never leave the GPU; compressed frames come out to a callback.
//!
//! Hardware encoders are asynchronous: the transform raises an event each time it can take
//! a frame and each time it has one ready. One thread here reads those events. A request
//! for input becomes a credit that the capture side spends by submitting a frame, so frames
//! are only converted when the encoder can take them and nothing queues up behind it.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use echo_core::config::Codec;
use echo_core::encoders;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PWSTR, Result};

use crate::buffer::Bytes;
use crate::bytes::Blocks;
use crate::com::{Agile, enter_apartment};
use crate::gpu::Gpu;

/// A keyframe this often, by the clock: the frame that ends this long after the last
/// keyframe began is made one, however few frames came between. A clip can only start on a
/// keyframe, so this is also how far past its nominal length a clip can run.
pub const KEYFRAME_SECONDS: u32 = 1;

/// Textures the encoder may hold at once before frames are dropped.
const INPUT_POOL: u32 = 16;

/// How long a stop waits for the encoder to give what it holds before shutting it down.
const DRAIN_PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub codec: Codec,
}

/// One compressed frame.
#[derive(Clone)]
pub struct Encoded {
    pub bytes: Bytes,
    /// Presentation time in 100 ns units, on the clock the frames were submitted with.
    pub time: i64,
    pub keyframe: bool,
}

pub struct Encoder {
    transform: Agile<IMFTransform>,
    /// The transform's settings, through which a keyframe is asked for. None where a
    /// driver offers none.
    codec: Option<Agile<ICodecAPI>>,
    allocator: Agile<IMFVideoSampleAllocatorEx>,
    /// Input requests the transform has raised and nobody has answered yet.
    credits: AtomicU32,
    fps: u32,
    /// The time of the last frame a keyframe was asked for with, and of the last keyframe
    /// to come out. The later of the two is where the last keyframe is: output trails
    /// input, and the encoder makes keyframes of its own. `i64::MIN` before the first.
    asked: AtomicI64,
    seen: AtomicI64,
    /// A time from which the first frame is to be a keyframe, whatever the clock says:
    /// see [`Encoder::keyframe_from`]. `i64::MAX` while there is none.
    wanted: AtomicI64,
    /// The driver has refused a request for a keyframe, and is not asked again.
    refused: AtomicBool,
    name: String,
    /// The codec it makes: the one asked for, or the one tried after it.
    kind: Codec,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Encoder {
    pub fn start(
        gpu: &Gpu,
        settings: EncoderSettings,
        sink: impl FnMut(Encoded) + Send + 'static,
    ) -> Result<Arc<Self>> {
        let playable = settings.codec != Codec::H265 || encoders::can_decode(Codec::H265);
        if settings.codec == Codec::H265 && !playable {
            eprintln!("encoder: Windows has no H.265 decoder installed, using H.264");
        }
        let mut tried = codecs_for(settings.codec, playable).iter().peekable();
        let (transform, name, input, settings) = loop {
            let codec = *tried.next().expect("every codec is tried as itself first");
            let settings = EncoderSettings { codec, ..settings };
            match unsafe { open(gpu, &settings) } {
                Ok((transform, name, input)) => break (transform, name, input, settings),
                Err(e) => match tried.peek() {
                    Some(next) => eprintln!("encoder: no {codec} ({e}), trying {next}"),
                    None => return Err(e),
                },
            }
        };
        unsafe {
            let codec = transform.cast::<ICodecAPI>().ok();
            tune(codec.as_ref(), &settings);

            let mut raw = std::ptr::null_mut();
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
            let allocator = IMFVideoSampleAllocatorEx::from_raw(raw);
            allocator.SetDirectXManager(&gpu.manager)?;
            let mut pool = None;
            MFCreateAttributes(&mut pool, 2)?;
            let pool = pool.expect("MFCreateAttributes succeeded without attributes");
            // The video processor renders into these textures.
            pool.SetUINT32(
                &MF_SA_D3D11_BINDFLAGS,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            )?;
            allocator.InitializeSampleAllocatorEx(2, INPUT_POOL, &pool, &input)?;

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let encoder = Arc::new(Self {
                transform: Agile(transform),
                codec: codec.map(Agile),
                allocator: Agile(allocator),
                credits: AtomicU32::new(0),
                fps: settings.fps,
                asked: AtomicI64::new(i64::MIN),
                seen: AtomicI64::new(i64::MIN),
                wanted: AtomicI64::new(i64::MAX),
                refused: AtomicBool::new(false),
                name,
                kind: settings.codec,
                thread: Mutex::new(None),
            });
            let worker = Arc::clone(&encoder);
            let handle = std::thread::Builder::new()
                .name("encoder events".into())
                .spawn(move || worker.run(sink))
                .expect("spawning a thread");
            *encoder.thread.lock().unwrap() = Some(handle);
            Ok(encoder)
        }
    }

    /// The encoder's own name, as the driver registers it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The codec it makes, which is not the one asked for where that one could not be had.
    pub fn codec(&self) -> Codec {
        self.kind
    }

    /// Whether a frame submitted now would be taken.
    pub fn wants_frame(&self) -> bool {
        self.wanted() > 0
    }

    /// How many frames submitted now would be taken.
    pub fn wanted(&self) -> u32 {
        self.credits.load(Ordering::Acquire)
    }

    /// A pooled NV12 texture to render the next frame into, wrapped in the sample that
    /// carries it to the encoder. `None` when the encoder still holds the whole pool.
    pub fn allocate(&self) -> Result<Option<(IMFSample, ID3D11Texture2D)>> {
        unsafe {
            let sample = match self.allocator.0.AllocateSample() {
                Ok(sample) => sample,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => return Ok(None),
                Err(e) => return Err(e),
            };
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut raw = std::ptr::null_mut();
            buffer.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            Ok(Some((sample, ID3D11Texture2D::from_raw(raw))))
        }
    }

    /// Hands a frame to the encoder. `time` and `duration` are in 100 ns units.
    pub fn submit(&self, sample: &IMFSample, time: i64, duration: i64) -> Result<()> {
        unsafe {
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            let last = self
                .asked
                .load(Ordering::Acquire)
                .max(self.seen.load(Ordering::Acquire));
            // One asked for from a time comes with the first frame at or after it.
            let wanted = time >= self.wanted.load(Ordering::Acquire);
            if wanted {
                self.wanted.store(i64::MAX, Ordering::Release);
            }
            if wanted || keyframe_due(last, time, duration, self.fps) {
                self.ask_for_keyframe(time);
            }
            // Spend the credit first: the transform may raise its next request before
            // ProcessInput returns.
            let _ = self
                .credits
                .try_update(Ordering::AcqRel, Ordering::Acquire, |c| c.checked_sub(1));
            self.transform.0.ProcessInput(0, sample, 0)
        }
    }

    /// Whether a keyframe asked for is made. Until the driver refuses one it is taken to
    /// be; after, keyframes come by its count of frames alone.
    pub fn makes_keyframes_asked_for(&self) -> bool {
        !self.refused.load(Ordering::Acquire)
    }

    /// Has the first frame submitted at or after `time` made a keyframe, beside the ones
    /// the clock asks for: something is to start there, and can only start on one. A
    /// driver that refuses leaves it to start on the next keyframe that comes.
    pub fn keyframe_from(&self, time: i64) {
        self.wanted.store(time, Ordering::Release);
    }

    /// Has the next frame submitted, the one stamped `time`, made a keyframe. The encoder
    /// counts frames to its own next keyframe from there. A driver that refuses is asked
    /// once: its keyframes then come by its count of frames alone, further apart than
    /// `KEYFRAME_SECONDS` whenever frames are missed.
    fn ask_for_keyframe(&self, time: i64) {
        let Some(codec) = &self.codec else {
            return;
        };
        if self.refused.load(Ordering::Acquire) {
            return;
        }
        let asked = unsafe {
            codec
                .0
                .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32))
        };
        match asked {
            Ok(()) => self.asked.store(time, Ordering::Release),
            Err(e) => {
                self.refused.store(true, Ordering::Release);
                eprintln!(
                    "encoder: a keyframe cannot be asked for, so they come every {} frames: {e}",
                    self.fps * KEYFRAME_SECONDS
                );
            }
        }
    }

    /// The compressed stream's type, including the headers a file needs.
    pub fn output_type(&self) -> Result<IMFMediaType> {
        unsafe { self.transform.0.GetOutputCurrentType(0) }
    }

    /// Whether the thread reading the encoder's events has ended while it was running: an
    /// error reading a frame ends it, and no frame is asked for again.
    pub fn ended(&self) -> bool {
        self.thread
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
    }

    /// Flushes what is still inside the encoder to the callback, then stops the thread.
    pub fn stop(&self) {
        let Some(handle) = self.thread.lock().unwrap().take() else {
            return;
        };
        let shut_down = || {
            // Fails the pending event read, which ends the thread.
            if let Ok(shutdown) = self.transform.0.cast::<IMFShutdown>() {
                let _ = unsafe { shutdown.Shutdown() };
            }
        };
        unsafe {
            let _ = self
                .transform
                .0
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if self
                .transform
                .0
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .is_err()
            {
                // Without a drain there is no completion event to wait for.
                shut_down();
            }
        }
        // A drain takes milliseconds. One on a card that has stopped working (a driver
        // reset) may never end, and the recording is being stopped to start over.
        let given_up = Instant::now() + DRAIN_PATIENCE;
        while !handle.is_finished() && Instant::now() < given_up {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !handle.is_finished() {
            eprintln!("encoder: it did not finish what it held, and is shut down");
            shut_down();
        }
        let _ = handle.join();
    }

    fn run(&self, mut sink: impl FnMut(Encoded)) {
        enter_apartment();
        let Ok(events) = self.transform.0.cast::<IMFMediaEventGenerator>() else {
            eprintln!("encoder: no event source");
            return;
        };
        // Where the frames are kept: this thread alone writes them.
        let mut blocks = Blocks::default();
        loop {
            let kind = unsafe {
                match events
                    .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .and_then(|event| event.GetType())
                {
                    Ok(kind) => kind,
                    Err(_) => break,
                }
            };
            if kind == METransformNeedInput.0 as u32 {
                self.credits.fetch_add(1, Ordering::AcqRel);
            } else if kind == METransformHaveOutput.0 as u32 {
                match self.take_output(&mut blocks) {
                    Ok(Some(encoded)) => sink(encoded),
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("encoder: reading a frame failed: {e}");
                        break;
                    }
                }
            } else if kind == METransformDrainComplete.0 as u32 {
                break;
            }
        }
    }

    fn take_output(&self, blocks: &mut Blocks) -> Result<Option<Encoded>> {
        unsafe {
            let transform = &self.transform.0;
            let info = transform.GetOutputStreamInfo(0)?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let ours = if info.dwFlags & provides == 0 {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize)?)?;
                Some(sample)
            } else {
                None
            };

            let mut output = MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(ours),
                ..Default::default()
            };
            let mut status = 0;
            let result = transform.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
            let sample = ManuallyDrop::take(&mut output.pSample);
            drop(ManuallyDrop::take(&mut output.pEvents));

            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let next = transform.GetOutputAvailableType(0, 0)?;
                    transform.SetOutputType(0, &next, 0)?;
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(e),
            }
            let Some(sample) = sample else {
                return Ok(None);
            };
            let time = sample.GetSampleTime()?;
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            if keyframe {
                self.seen.fetch_max(time, Ordering::AcqRel);
            }
            // Kept as its bytes alone, in its keyframe interval's block, and the encoder's
            // sample given straight back: the replay buffer holds a frame for half a
            // minute, and holds nothing of the encoder's for it.
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut from, mut length) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut from, None, Some(&mut length))?;
            let bytes = blocks.copy(std::slice::from_raw_parts(from, length as usize), keyframe);
            buffer.Unlock()?;
            Ok(Some(Encoded {
                time,
                keyframe,
                bytes,
            }))
        }
    }
}

/// Whether the frame at `time`, lasting `duration`, is to be a keyframe: it ends
/// `KEYFRAME_SECONDS` or more after the last keyframe, at `last`, began. That time is
/// counted as its frames at the full rate, as the stamps are, so that 60 frames a second
/// come to a keyframe every 59 and a missed frame at the mark still leaves the two a
/// second apart.
fn keyframe_due(last: i64, time: i64, duration: i64, fps: u32) -> bool {
    (time + duration).saturating_sub(last) >= duration * i64::from(fps * KEYFRAME_SECONDS)
}

/// The codecs tried for the one asked for, in order. A card too old for H.265, one whose
/// H.265 encoder refuses the picture, or a Windows install without an H.265 decoder
/// records in H.264 instead.
fn codecs_for(asked: Codec, h265_playable: bool) -> &'static [Codec] {
    match asked {
        Codec::H265 if h265_playable => &[Codec::H265, Codec::H264],
        Codec::H265 | Codec::H264 => &[Codec::H264],
    }
}

/// The card's encoder for the settings' codec, set to take its frames, with its name and
/// the type of frame it takes.
unsafe fn open(
    gpu: &Gpu,
    settings: &EncoderSettings,
) -> Result<(IMFTransform, String, IMFMediaType)> {
    unsafe {
        let (transform, name) = find_hardware_encoder(settings.codec, gpu.adapter)?;

        let attributes = transform.GetAttributes()?;
        attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;

        // An encoder wants its output type before its input type.
        let output = video_type(&encoders::subtype(settings.codec), settings)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, settings.bitrate)?;
        output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile(settings.codec))?;
        transform.SetOutputType(0, &output, 0)?;
        let input = video_type(&MFVideoFormat_NV12, settings)?;
        transform.SetInputType(0, &input, 0)?;
        Ok((transform, name, input))
    }
}

fn profile(codec: Codec) -> u32 {
    match codec {
        Codec::H264 => eAVEncH264VProfile_High.0 as u32,
        Codec::H265 => eAVEncH265VProfile_Main_420_8.0 as u32,
    }
}

/// A progressive, square-pixel, BT.709 studio-range video type of the given format.
unsafe fn video_type(format: &GUID, settings: &EncoderSettings) -> Result<IMFMediaType> {
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, format)?;
        media.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (settings.width as u64) << 32 | settings.height as u64,
        )?;
        media.SetUINT64(&MF_MT_FRAME_RATE, (settings.fps as u64) << 32 | 1)?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(media)
    }
}

/// Rate control and frame structure. Each is a request a driver may refuse; a refusal
/// leaves that encoder's default in place and is reported, not fatal.
///
/// ⚠️ An encoder may also say yes and change nothing. NVIDIA's takes the bitrate here, but
/// rate control and low latency only before its output type is set: it runs at a constant
/// bitrate with low latency off. Low latency that took would make each frame cost it over
/// twice as much.
unsafe fn tune(api: Option<&ICodecAPI>, settings: &EncoderSettings) {
    let Some(api) = api else {
        eprintln!("encoder: no codec settings interface, using its defaults");
        return;
    };
    // Low latency also means no B-frames and no lookahead, which keeps an encoder's own
    // memory small. B-frames are not asked about separately: NVIDIA's H.265 encoder rejects
    // that setting outright.
    let requests: [(&str, GUID, VARIANT); 4] = [
        (
            "rate control",
            CODECAPI_AVEncCommonRateControlMode,
            VARIANT::from(eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32),
        ),
        (
            "bitrate",
            CODECAPI_AVEncCommonMeanBitRate,
            VARIANT::from(settings.bitrate),
        ),
        // By the count of frames, which is the encoder's own way and only as long as
        // `KEYFRAME_SECONDS` at the full rate. `submit` asks for the ones the clock wants.
        (
            "keyframe interval",
            CODECAPI_AVEncMPVGOPSize,
            VARIANT::from(settings.fps * KEYFRAME_SECONDS),
        ),
        (
            "low latency",
            CODECAPI_AVLowLatencyMode,
            VARIANT::from(true),
        ),
    ];
    for (what, key, value) in &requests {
        if let Err(e) = unsafe { api.SetValue(key, value) } {
            eprintln!("encoder: {what} not accepted: {e}");
        }
    }
}

/// The first hardware encoder on the graphics card `adapter` that turns NV12 into the
/// codec, and its name. Another card's encoder cannot take this card's textures.
unsafe fn find_hardware_encoder(codec: Codec, adapter: LUID) -> Result<(IMFTransform, String)> {
    unsafe {
        let activates = encoders::hardware(codec, adapter)?;
        let Some(activate) = activates.first() else {
            return Err(windows::core::Error::new(
                MF_E_TOPO_CODEC_NOT_FOUND,
                format!("no hardware {codec} encoder on the graphics card"),
            ));
        };

        let mut text = PWSTR::null();
        let mut length = 0;
        let name =
            match activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length)
            {
                Ok(()) => {
                    let name = text.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(text.0 as _));
                    name
                }
                Err(_) => "unnamed encoder".to_owned(),
            };
        Ok((activate.ActivateObject()?, name))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::clock::SECOND;
    use crate::com::start_media_foundation;

    const FPS: u32 = 60;
    const SLOT: i64 = SECOND / FPS as i64;

    /// The slots the rule makes keyframes of, given the slots that hold a frame.
    fn due(slots: &[i64]) -> Vec<i64> {
        let mut last = i64::MIN;
        slots
            .iter()
            .copied()
            .filter(|slot| {
                let due = keyframe_due(last, slot * SLOT, SLOT, FPS);
                if due {
                    last = slot * SLOT;
                }
                due
            })
            .collect()
    }

    /// The furthest apart two keyframes in a row are, in slots.
    fn widest(keyframes: &[i64]) -> i64 {
        keyframes
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
            .unwrap_or(0)
    }

    /// Three frames in four, as a game drawing 45 a second leaves them.
    fn three_in_four(slots: std::ops::Range<i64>) -> Vec<i64> {
        slots.filter(|slot| slot % 4 != 3).collect()
    }

    #[test]
    fn the_first_frame_is_a_keyframe() {
        assert_eq!(due(&[7, 8, 9]), [7]);
    }

    #[test]
    fn every_frame_there_gives_a_keyframe_just_under_a_second_apart() {
        let slots: Vec<i64> = (0..240).collect();
        assert_eq!(due(&slots), [0, 59, 118, 177, 236]);
    }

    #[test]
    fn missed_frames_leave_keyframes_a_second_apart_not_a_count_of_frames() {
        // By the count of frames these would be 80 slots apart, 1.33 s.
        let keyframes = due(&three_in_four(0..600));
        assert_eq!(&keyframes[..4], [0, 60, 120, 180]);
        assert_eq!(widest(&keyframes), 60);
    }

    #[test]
    fn a_hole_over_the_mark_puts_the_keyframe_on_the_first_frame_after_it() {
        let slots: Vec<i64> = (0..200).filter(|slot| !(55..70).contains(slot)).collect();
        assert_eq!(due(&slots), [0, 70, 129, 188]);
    }

    #[test]
    fn h265_falls_back_to_h264_and_h264_to_nothing() {
        assert_eq!(codecs_for(Codec::H265, true), [Codec::H265, Codec::H264]);
        assert_eq!(codecs_for(Codec::H265, false), [Codec::H264]);
        assert_eq!(codecs_for(Codec::H264, true), [Codec::H264]);
        assert_eq!(codecs_for(Codec::H264, false), [Codec::H264]);
    }

    /// The card's own encoder is found, and none for a card that is not there: a list
    /// that ignored the card would give this one's for any.
    #[test]
    #[ignore = "starts the GPU's encoder"]
    fn only_the_cards_own_encoder_is_found() {
        start_media_foundation();
        let gpu = Gpu::new().unwrap();
        let none = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        unsafe {
            assert!(find_hardware_encoder(Codec::H264, gpu.adapter).is_ok());
            assert!(find_hardware_encoder(Codec::H264, none).is_err());
        }
    }

    /// What the card's encoder reads back of the settings asked of it, before they are
    /// asked for and after: one it took reads as asked.
    #[test]
    #[ignore = "opens the GPU's encoder and gives it nothing"]
    fn what_the_encoder_takes_of_its_settings() {
        start_media_foundation();
        let settings = EncoderSettings {
            width: 2560,
            height: 1440,
            fps: FPS,
            bitrate: 50_000_000,
            codec: Codec::H265,
        };
        let gpu = Gpu::new().unwrap();
        let (transform, name, _) = unsafe { open(&gpu, &settings).unwrap() };
        let api = transform.cast::<ICodecAPI>().unwrap();
        let read = |when: &str| {
            for (what, key) in [
                ("rate control", CODECAPI_AVEncCommonRateControlMode),
                ("bitrate", CODECAPI_AVEncCommonMeanBitRate),
                ("keyframe interval", CODECAPI_AVEncMPVGOPSize),
                ("low latency", CODECAPI_AVLowLatencyMode),
                ("speed", CODECAPI_AVEncCommonQualityVsSpeed),
            ] {
                println!("{when}, {what}: {:?}", unsafe { api.GetValue(&key) });
            }
        };
        println!("{name}");
        read("before");
        unsafe { tune(Some(&api), &settings) };
        read("after");
    }

    /// Gives the GPU's encoder a blank frame for each of `slots` and says which came out
    /// as keyframes, and how many frames came out.
    fn encoded(slots: &[i64], codec: Codec) -> (Vec<i64>, usize) {
        start_media_foundation();
        let settings = EncoderSettings {
            width: 1280,
            height: 720,
            fps: FPS,
            bitrate: 20_000_000,
            codec,
        };
        let gpu = Gpu::new().unwrap();
        let out = Arc::new(Mutex::new(Vec::new()));
        let encoder = {
            let out = Arc::clone(&out);
            Encoder::start(&gpu, settings, move |frame| {
                out.lock().unwrap().push((frame.time, frame.keyframe));
            })
            .unwrap()
        };
        assert_eq!(
            encoder.codec(),
            codec,
            "{} is not the one asked for",
            encoder.name()
        );
        assert!(
            encoder.codec.is_some(),
            "{} has no settings",
            encoder.name()
        );
        for slot in slots {
            let asked = Instant::now();
            let sample = loop {
                if encoder.wants_frame()
                    && let Some((sample, _)) = encoder.allocate().unwrap()
                {
                    break sample;
                }
                assert!(
                    asked.elapsed() < Duration::from_secs(5),
                    "the encoder stopped taking frames at slot {slot}"
                );
                std::thread::sleep(Duration::from_millis(1));
            };
            encoder.submit(&sample, slot * SLOT, SLOT).unwrap();
        }
        encoder.stop();
        assert!(
            !encoder.refused.load(Ordering::Acquire),
            "{} would not be asked for a keyframe",
            encoder.name()
        );
        let out = out.lock().unwrap();
        let keyframes = out
            .iter()
            .filter(|(_, keyframe)| *keyframe)
            .map(|(time, _)| time / SLOT)
            .collect();
        (keyframes, out.len())
    }

    /// The driver makes a keyframe of each frame it is asked to and of no other: one that
    /// ignored the request, or went on counting frames from its own last keyframe, would
    /// give others.
    #[test]
    #[ignore = "starts the GPU's encoder and gives it blank frames, for a few seconds"]
    fn the_encoder_makes_keyframes_of_the_frames_asked_for() {
        let every: Vec<i64> = (0..300).collect();
        let mut fewer = three_in_four(0..600);
        // A hitch over a mark, and one clear of any.
        fewer.retain(|slot| !(176..185).contains(slot) && !(400..410).contains(slot));
        for (codec, slots) in [Codec::H265, Codec::H264]
            .into_iter()
            .flat_map(|codec| [(codec, every.clone()), (codec, fewer.clone())])
        {
            let (keyframes, frames) = encoded(&slots, codec);
            println!(
                "{codec}: {} frames in, {frames} out, keyframes at slots {keyframes:?}, {} apart at most",
                slots.len(),
                widest(&keyframes)
            );
            assert_eq!(frames, slots.len());
            assert_eq!(keyframes, due(&slots));
        }
    }
}
