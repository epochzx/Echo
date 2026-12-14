//! Turns a captured BGRA frame into the NV12 the encoder takes, on the GPU, through the
//! Direct3D video processor.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CAPS, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ALPHA_STREAM,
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

/// A hardware mouse cursor to blend over the picture during conversion (used by Desktop
/// Duplication, where Windows keeps hardware cursors off the desktop image).
#[derive(Clone)]
pub struct CursorOverlay {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
}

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
    from: (u32, u32),
    to: (u32, u32),
    supports_overlay: bool,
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

            let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
            let supports_overlay = enumerator.GetVideoProcessorCaps(&mut caps).is_ok()
                && caps.MaxStreamStates >= 2
                && (caps.FeatureCaps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ALPHA_STREAM.0 as u32)
                    != 0;
            if supports_overlay {
                context.VideoProcessorSetStreamFrameFormat(
                    &processor,
                    1,
                    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                );
                context.VideoProcessorSetStreamAutoProcessingMode(&processor, 1, false);
                context.VideoProcessorSetStreamColorSpace(
                    &processor,
                    1,
                    &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                        _bitfield: RGB_FULL,
                    },
                );
                context.VideoProcessorSetStreamAlpha(&processor, 1, true, 1.0);
            }

            Ok(Self {
                device,
                context,
                enumerator,
                processor,
                from,
                to,
                supports_overlay,
                inputs: Vec::new(),
                outputs: Vec::new(),
            })
        }
    }

    pub fn convert(
        &mut self,
        source: &ID3D11Texture2D,
        cursor: Option<&CursorOverlay>,
        target: &ID3D11Texture2D,
    ) -> Result<()> {
        let input = self.input_view(source)?;
        let output = self.output_view(target)?;
        let overlay = if self.supports_overlay
            && let Some(cursor) = cursor
            && let Some((src, dest)) = cursor_rects(
                self.from,
                self.to,
                cursor.x,
                cursor.y,
                cursor.width,
                cursor.height,
            )
            && let Ok(view) = self.input_view(&cursor.texture)
        {
            Some((view, src, dest))
        } else {
            None
        };
        if let Some((cursor_view, src, dest)) = overlay {
            let streams = [
                D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(Some(input)),
                    ..Default::default()
                },
                D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(Some(cursor_view)),
                    ..Default::default()
                },
            ];
            let result = unsafe {
                self.context.VideoProcessorSetStreamSourceRect(
                    &self.processor,
                    1,
                    true,
                    Some(&src),
                );
                self.context
                    .VideoProcessorSetStreamDestRect(&self.processor, 1, true, Some(&dest));
                self.context
                    .VideoProcessorBlt(&self.processor, &output, 0, &streams)
            };
            for stream in streams {
                drop(std::mem::ManuallyDrop::into_inner(stream.pInputSurface));
            }
            result
        } else {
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

/// The clipped source rectangle (in cursor texture pixels) and scaled destination rectangle
/// (in output frame pixels) for a cursor of `(width, height)` at `(x, y)` on a screen of
/// size `from` scaled to `to`. `None` when the cursor lies entirely off-screen.
fn cursor_rects(
    from: (u32, u32),
    to: (u32, u32),
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Option<(RECT, RECT)> {
    if from.0 == 0 || from.1 == 0 || to.0 == 0 || to.1 == 0 || width == 0 || height == 0 {
        return None;
    }
    let left = x.max(0);
    let top = y.max(0);
    let right = x.saturating_add(width as i32).min(from.0 as i32);
    let bottom = y.saturating_add(height as i32).min(from.1 as i32);
    if left >= right || top >= bottom {
        return None;
    }
    let src = RECT {
        left: left - x,
        top: top - y,
        right: right - x,
        bottom: bottom - y,
    };
    let scale = |value: i32, out: u32, full: u32| -> i32 {
        (i64::from(value) * i64::from(out) / i64::from(full)) as i32
    };
    let dest = RECT {
        left: scale(left, to.0, from.0),
        top: scale(top, to.1, from.1),
        right: scale(right, to.0, from.0),
        bottom: scale(bottom, to.1, from.1),
    };
    (dest.left < dest.right && dest.top < dest.bottom).then_some((src, dest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_is_clipped_to_the_screen_and_scaled_to_the_output() {
        // Inside a 1440p screen scaled to 720p (half size).
        let (src, dest) = cursor_rects((2560, 1440), (1280, 720), 200, 100, 32, 32).unwrap();
        assert_eq!((src.left, src.top, src.right, src.bottom), (0, 0, 32, 32));
        assert_eq!(
            (dest.left, dest.top, dest.right, dest.bottom),
            (100, 50, 116, 66)
        );
        // Hanging off the top-left corner.
        let (src, dest) = cursor_rects((1920, 1080), (1920, 1080), -10, -4, 32, 32).unwrap();
        assert_eq!((src.left, src.top, src.right, src.bottom), (10, 4, 32, 32));
        assert_eq!(
            (dest.left, dest.top, dest.right, dest.bottom),
            (0, 0, 22, 28)
        );
        // Completely off-screen.
        assert_eq!(
            cursor_rects((1920, 1080), (1920, 1080), 1920, 0, 32, 32),
            None
        );
        assert_eq!(
            cursor_rects((1920, 1080), (1920, 1080), -32, 0, 32, 32),
            None
        );
    }
}
