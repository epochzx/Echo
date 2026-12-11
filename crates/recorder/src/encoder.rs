//! The GPU's hardware video encoder, driven as a Media Foundation transform. Frames go in as
//! NV12 textures that never leave the GPU; compressed frames come out to a callback.
//!
//! Hardware encoders are asynchronous: the transform raises an event each time it can take
//! a frame and each time it has one ready. One thread here reads those events. A request
//! for input becomes a credit that the capture side spends by submitting a frame, so frames
//! are only converted when the encoder can take them and nothing queues up behind it.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use replay_core::config::Codec;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PWSTR, Result};

use crate::com::{Agile, enter_apartment};
use crate::gpu::Gpu;

/// A keyframe this often. A clip can only start on a keyframe, so this is also how far past
/// its nominal length a clip can run.
pub const KEYFRAME_SECONDS: u32 = 1;

/// Textures the encoder may hold at once before frames are dropped.
const INPUT_POOL: u32 = 16;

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
    pub sample: Agile<IMFSample>,
    /// Presentation time in 100 ns units, on the clock the frames were submitted with.
    pub time: i64,
    pub keyframe: bool,
    pub bytes: u32,
}

pub struct Encoder {
    transform: Agile<IMFTransform>,
    allocator: Agile<IMFVideoSampleAllocatorEx>,
    /// Input requests the transform has raised and nobody has answered yet.
    credits: AtomicU32,
    name: String,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Encoder {
    pub fn start(
        gpu: &Gpu,
        settings: EncoderSettings,
        sink: impl FnMut(Encoded) + Send + 'static,
    ) -> Result<Arc<Self>> {
        unsafe {
            let (transform, name) = find_hardware_encoder(settings.codec)?;

            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;

            // An encoder wants its output type before its input type.
            let output = video_type(&subtype(settings.codec), &settings)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, settings.bitrate)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile(settings.codec))?;
            transform.SetOutputType(0, &output, 0)?;
            let input = video_type(&MFVideoFormat_NV12, &settings)?;
            transform.SetInputType(0, &input, 0)?;

            tune(&transform, &settings);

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
                allocator: Agile(allocator),
                credits: AtomicU32::new(0),
                name,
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
            // Spend the credit first: the transform may raise its next request before
            // ProcessInput returns.
            let _ = self
                .credits
                .try_update(Ordering::AcqRel, Ordering::Acquire, |c| c.checked_sub(1));
            self.transform.0.ProcessInput(0, sample, 0)
        }
    }

    /// The compressed stream's type, including the headers a file needs.
    pub fn output_type(&self) -> Result<IMFMediaType> {
        unsafe { self.transform.0.GetOutputCurrentType(0) }
    }

    /// Flushes what is still inside the encoder to the callback, then stops the thread.
    pub fn stop(&self) {
        let Some(handle) = self.thread.lock().unwrap().take() else {
            return;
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
                // Without a drain there is no completion event to wait for; shutting the
                // transform down fails the pending event read instead.
                if let Ok(shutdown) = self.transform.0.cast::<IMFShutdown>() {
                    let _ = shutdown.Shutdown();
                }
            }
        }
        let _ = handle.join();
    }

    fn run(&self, mut sink: impl FnMut(Encoded)) {
        enter_apartment();
        let Ok(events) = self.transform.0.cast::<IMFMediaEventGenerator>() else {
            eprintln!("encoder: no event source");
            return;
        };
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
                match self.take_output() {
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

    fn take_output(&self) -> Result<Option<Encoded>> {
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
            Ok(Some(Encoded {
                time: sample.GetSampleTime()?,
                keyframe: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
                bytes: sample.GetTotalLength()?,
                sample: Agile(sample),
            }))
        }
    }
}

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::H265 => MFVideoFormat_HEVC,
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
unsafe fn tune(transform: &IMFTransform, settings: &EncoderSettings) {
    let Ok(api) = transform.cast::<ICodecAPI>() else {
        eprintln!("encoder: no codec settings interface, using its defaults");
        return;
    };
    // Low latency also means no B-frames and no lookahead, which is what keeps the encoder's
    // own memory small. It is not asked for B-frames separately: NVIDIA's H.265 encoder
    // rejects that setting outright.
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

/// The first hardware encoder that turns NV12 into the codec, and its name.
unsafe fn find_hardware_encoder(codec: Codec) -> Result<(IMFTransform, String)> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype(codec),
        };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let activates: Vec<IMFActivate> = if list.is_null() {
            Vec::new()
        } else {
            let taken = std::slice::from_raw_parts_mut(list, count as usize)
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            CoTaskMemFree(Some(list as _));
            taken
        };
        let Some(activate) = activates.first() else {
            return Err(windows::core::Error::new(
                MF_E_TOPO_CODEC_NOT_FOUND,
                format!("no hardware {codec} encoder on this machine"),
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
