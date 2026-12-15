//! Turns a captured BGRA frame into the NV12 the encoder takes, on the GPU, through the
//! Direct3D video processor.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CAPS,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ALPHA_STREAM, D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_ROTATION, D3D11_VIDEO_PROCESSOR_ROTATION_90,
    D3D11_VIDEO_PROCESSOR_ROTATION_180, D3D11_VIDEO_PROCESSOR_ROTATION_270,
    D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, Result};

use crate::gpu::Gpu;

/// A hardware mouse cursor to blend over the picture during conversion (used by Desktop
/// Duplication, where Windows keeps hardware cursors off the desktop image). It is placed
/// on the picture as it stands upright, whichever way the display is turned.
#[derive(Clone)]
pub struct CursorOverlay {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
}

/// How far a captured picture is turned, clockwise, to stand upright: Desktop Duplication
/// hands over the picture of a display turned on its side as the display's own panel holds
/// it, not as it is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Turn {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Turn {
    /// The size a picture of `size` has once turned.
    pub fn stood(self, size: (u32, u32)) -> (u32, u32) {
        match self {
            Self::None | Self::Half => size,
            Self::Quarter | Self::ThreeQuarters => (size.1, size.0),
        }
    }

    fn rotation(self) -> D3D11_VIDEO_PROCESSOR_ROTATION {
        match self {
            Self::None => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
            Self::Quarter => D3D11_VIDEO_PROCESSOR_ROTATION_90,
            Self::Half => D3D11_VIDEO_PROCESSOR_ROTATION_180,
            Self::ThreeQuarters => D3D11_VIDEO_PROCESSOR_ROTATION_270,
        }
    }
}

/// A cursor's picture, `pixels` of BGRA with alpha, as a texture the video processor
/// takes. ⚠️ The processor takes no texture made to be read by shaders alone, nor one that
/// cannot be written (`CreateVideoProcessorInputView`): it is made as a captured frame is.
pub fn cursor_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: width * 4,
        SysMemSlicePitch: 0,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut texture))? };
    Ok(texture.expect("CreateTexture2D succeeded without a texture"))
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
    /// The captured picture's size once it stands upright, which a cursor is placed on.
    from: (u32, u32),
    to: (u32, u32),
    supports_overlay: bool,
    /// Whether the card's video processor turns a picture as it converts it.
    turns: bool,
    /// Whether a cursor the processor would not take has been said, so it is said once.
    cursor_refused: bool,
    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
}

impl Converter {
    /// Whether the card's video processor can turn a picture of `size` as it converts it
    /// (`Converter::turn`), asked before the encoder is given the picture's size.
    pub fn can_turn(gpu: &Gpu, size: (u32, u32)) -> bool {
        Self::new(gpu, size, size, 60).is_ok_and(|converter| converter.turns)
    }

    /// Has the picture turned as it is converted, so that a display on its side is recorded
    /// upright: `to` is then the size of the picture turned. Nothing is turned where the
    /// card's video processor cannot (`can_turn`).
    pub fn turn(&mut self, turn: Turn) {
        if turn == Turn::None || !self.turns {
            return;
        }
        unsafe {
            self.context
                .VideoProcessorSetStreamRotation(&self.processor, 0, true, turn.rotation());
        }
        self.from = turn.stood(self.from);
    }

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
            let known = enumerator.GetVideoProcessorCaps(&mut caps).is_ok();
            let can = |feature: i32| known && caps.FeatureCaps & feature as u32 != 0;
            // Two streams in one pass, each with settings of its own.
            let supports_overlay = caps.MaxInputStreams >= 2
                && caps.MaxStreamStates >= 2
                && can(D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ALPHA_STREAM.0);
            let turns = can(D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION.0);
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
                turns,
                cursor_refused: false,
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
            ) {
            match self.input_view(&cursor.texture) {
                Ok(view) => Some((view, src, dest)),
                Err(e) => {
                    if !self.cursor_refused {
                        self.cursor_refused = true;
                        eprintln!("the mouse pointer is left out of the picture: {e}");
                    }
                    None
                }
            }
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
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;

    use super::*;

    /// A texture as the encoder's pool gives them, or one of it to be read back.
    fn nv12(gpu: &Gpu, (width, height): (u32, u32), read: bool) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if read {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: if read {
                0
            } else {
                D3D11_BIND_RENDER_TARGET.0 as u32
            },
            CPUAccessFlags: if read {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .unwrap();
        }
        texture.unwrap()
    }

    /// A captured frame, as capture gives them, of these BGRA pixels.
    fn frame(gpu: &Gpu, (width, height): (u32, u32), pixels: &[u8]) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut texture))
                .unwrap();
        }
        texture.unwrap()
    }

    /// How bright each pixel of a converted picture is, row by row.
    fn brightness(gpu: &Gpu, converted: &ID3D11Texture2D, size: (u32, u32)) -> Vec<Vec<u8>> {
        let read = nv12(gpu, size, true);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            gpu.context.CopyResource(&read, converted);
            gpu.context
                .Map(&read, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let rows = (0..size.1 as usize)
                .map(|row| {
                    let start = mapped
                        .pData
                        .cast::<u8>()
                        .add(row * mapped.RowPitch as usize);
                    std::slice::from_raw_parts(start, size.0 as usize).to_vec()
                })
                .collect();
            gpu.context.Unmap(&read, 0);
            rows
        }
    }

    /// `width` by `height` pixels, each what `pixel` gives for its place.
    fn pixels(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| pixel(x, y))
            .collect()
    }

    const WHITE: [u8; 4] = [255; 4];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const CLEAR: [u8; 4] = [0; 4];

    /// A cursor is in the converted picture where it is, its clear part letting the
    /// picture through: the only check of the cursor's blend, which Windows 11 never uses.
    #[test]
    #[ignore = "converts a made-up picture on the graphics card"]
    fn a_cursor_is_blended_over_the_picture() {
        let gpu = Gpu::new().unwrap();
        let size = (64, 64);
        let mut converter = Converter::new(&gpu, size, size, 60).unwrap();
        println!("two streams with alpha: {}", converter.supports_overlay);
        let picture = frame(&gpu, size, &pixels(64, 64, |_, _| BLACK));
        // Its left half white, its right half clear.
        let shape = pixels(16, 16, |x, _| if x < 8 { WHITE } else { CLEAR });
        let cursor = CursorOverlay {
            texture: cursor_texture(&gpu.device, 16, 16, &shape).unwrap(),
            width: 16,
            height: 16,
            x: 8,
            y: 8,
        };
        let target = nv12(&gpu, size, false);
        converter.convert(&picture, Some(&cursor), &target).unwrap();
        let bright = brightness(&gpu, &target, size);
        println!(
            "cursor {}, its clear half {}, the picture {}",
            bright[12][11], bright[12][20], bright[40][40]
        );
        assert!(!converter.cursor_refused, "the processor took no cursor");
        assert!(converter.supports_overlay);
        assert!(bright[12][11] > 200, "no cursor in the picture");
        assert!(bright[12][20] < 40, "the cursor's clear part is not clear");
        assert!(bright[40][40] < 40);
        // Without one the picture is as it was.
        converter.convert(&picture, None, &target).unwrap();
        assert!(brightness(&gpu, &target, size)[12][11] < 40);
    }

    /// The panel of a display turned to portrait holds the picture on its side, and a
    /// quarter turn clockwise stands it up: what was on the panel's left is at the top.
    #[test]
    #[ignore = "converts a made-up picture on the graphics card"]
    fn a_picture_on_its_side_is_stood_up() {
        let gpu = Gpu::new().unwrap();
        let (held, stood) = ((64, 32), (32, 64));
        assert!(Converter::can_turn(&gpu, held), "this card turns nothing");
        let mut converter = Converter::new(&gpu, held, stood, 60).unwrap();
        converter.turn(Turn::Quarter);
        assert_eq!(converter.from, stood);
        let picture = frame(
            &gpu,
            held,
            &pixels(64, 32, |x, _| if x < 32 { WHITE } else { BLACK }),
        );
        let target = nv12(&gpu, stood, false);
        converter.convert(&picture, None, &target).unwrap();
        let bright = brightness(&gpu, &target, stood);
        println!("top {}, bottom {}", bright[10][16], bright[54][16]);
        assert!(bright[10][16] > 200);
        assert!(bright[54][16] < 40);
        // A cursor is placed on the picture as it stands: near its foot here.
        let cursor = CursorOverlay {
            texture: cursor_texture(&gpu.device, 8, 8, &pixels(8, 8, |_, _| WHITE)).unwrap(),
            width: 8,
            height: 8,
            x: 4,
            y: 50,
        };
        converter.convert(&picture, Some(&cursor), &target).unwrap();
        let bright = brightness(&gpu, &target, stood);
        assert!(bright[54][8] > 200, "no cursor where the picture stands");
        assert!(bright[54][24] < 40);
    }

    #[test]
    fn a_turn_swaps_the_sides_of_a_picture_on_its_side() {
        assert_eq!(Turn::None.stood((1920, 1080)), (1920, 1080));
        assert_eq!(Turn::Half.stood((1920, 1080)), (1920, 1080));
        assert_eq!(Turn::Quarter.stood((1920, 1080)), (1080, 1920));
        assert_eq!(Turn::ThreeQuarters.stood((1920, 1080)), (1080, 1920));
    }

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
