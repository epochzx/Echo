//! Turns a captured BGRA frame into the NV12 the encoder takes, on the GPU, through the
//! Direct3D video processor.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;
use windows::core::{Interface, Result};

use crate::gpu::Gpu;

/// Full-range RGB in.
const RGB_FULL: u32 = 0;
/// BT.709 matrix (bit 2), studio range 16-235 (bits 4-5 = 1) out. The encoder's media type
/// says the same, so players decode what was written.
const YUV_709_STUDIO: u32 = (1 << 2) | (1 << 4);

/// How many views to remember before starting over. The capture pool and the encoder's
/// sample pool both recycle a handful of textures.
const VIEW_CACHE: usize = 64;

pub struct Converter {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
}

impl Converter {
    /// `from` is the size of the captured picture and `to` the size the encoder takes. Where
    /// they differ the video processor scales as it converts, in the same pass.
    pub fn new(gpu: &Gpu, from: (u32, u32), to: (u32, u32), fps: u32) -> Result<Self> {
        unsafe {
            let device: ID3D11VideoDevice = gpu.device.cast()?;
            let context: ID3D11VideoContext = gpu.context.cast()?;
            let rate = DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            };
            let enumerator =
                device.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: rate,
                    InputWidth: from.0,
                    InputHeight: from.1,
                    OutputFrameRate: rate,
                    OutputWidth: to.0,
                    OutputHeight: to.1,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                })?;
            let processor = device.CreateVideoProcessor(&enumerator, 0)?;

            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // Driver "enhancements" (denoise, sharpening) would change the picture.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamColorSpace(
                &processor,
                0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: RGB_FULL,
                },
            );
            context.VideoProcessorSetOutputColorSpace(
                &processor,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: YUV_709_STUDIO,
                },
            );

            Ok(Self {
                device,
                context,
                enumerator,
                processor,
                inputs: Vec::new(),
                outputs: Vec::new(),
            })
        }
    }

    pub fn convert(&mut self, source: &ID3D11Texture2D, target: &ID3D11Texture2D) -> Result<()> {
        let input = self.input_view(source)?;
        let output = self.output_view(target)?;
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(input)),
            ..Default::default()
        };
        let result = unsafe {
            self.context.VideoProcessorBlt(
                &self.processor,
                &output,
                0,
                std::slice::from_ref(&stream),
            )
        };
        drop(std::mem::ManuallyDrop::into_inner(stream.pInputSurface));
        result
    }

    fn input_view(&mut self, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        if let Some((_, view)) = self.inputs.iter().find(|(t, _)| t == texture) {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut view = None;
        unsafe {
            self.device.CreateVideoProcessorInputView(
                texture,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )?;
        }
        let view = view.expect("CreateVideoProcessorInputView succeeded without a view");
        if self.inputs.len() >= VIEW_CACHE {
            self.inputs.clear();
        }
        self.inputs.push((texture.clone(), view.clone()));
        Ok(view)
    }

    fn output_view(&mut self, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView> {
        if let Some((_, view)) = self.outputs.iter().find(|(t, _)| t == texture) {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut view = None;
        unsafe {
            self.device.CreateVideoProcessorOutputView(
                texture,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )?;
        }
        let view = view.expect("CreateVideoProcessorOutputView succeeded without a view");
        if self.outputs.len() >= VIEW_CACHE {
            self.outputs.clear();
        }
        self.outputs.push((texture.clone(), view.clone()));
        Ok(view)
    }
}
