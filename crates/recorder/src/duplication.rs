//! Screen capture through DXGI Desktop Duplication, used on Windows 10 where
//! `Windows.Graphics.Capture` cannot turn off its yellow border.
//!
//! Frames stay on the graphics card: each new desktop frame is copied into a two-texture
//! GPU ring so DXGI's surface is released at once while the newest picture stays valid for
//! the frame pacer. Hardware cursors Windows keeps off the desktop image are uploaded as a
//! tiny GPU texture and blended by the video processor in the same pass as colour
//! conversion.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1,
    IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::{Error, Interface, Result};

use crate::clock;
use crate::com::{Agile, enter_apartment};
use crate::convert::CursorOverlay;
use crate::gpu::Gpu;

/// How long `AcquireNextFrame` waits before checking whether capture is stopping.
const ACQUIRE_WAIT_MS: u32 = 50;
/// How long to keep retrying `DuplicateOutput` after `DXGI_ERROR_ACCESS_LOST` (a UAC
/// prompt, a lock screen, or a game switching fullscreen mode) before giving up so the
/// recorder restarts the pipeline.
const RECOVER_PATIENCE: Duration = Duration::from_secs(5);
const RECOVER_STEP: Duration = Duration::from_millis(100);

/// A display found on its graphics adapter, before Desktop Duplication starts.
pub struct DuplicationTarget {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    pub width: u32,
    pub height: u32,
}

impl DuplicationTarget {
    /// Finds the DXGI adapter and output driving `monitor`.
    pub fn monitor(monitor: HMONITOR) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut adapter_index = 0;
            loop {
                let adapter = match factory.EnumAdapters1(adapter_index) {
                    Ok(adapter) => adapter,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                        return Err(Error::new(
                            DXGI_ERROR_NOT_FOUND,
                            "no graphics output matched the monitor to record",
                        ));
                    }
                    Err(e) => return Err(e),
                };
                adapter_index += 1;
                let mut output_index = 0;
                loop {
                    let output = match adapter.EnumOutputs(output_index) {
                        Ok(output) => output,
                        Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                        Err(e) => return Err(e),
                    };
                    output_index += 1;
                    let desc = output.GetDesc()?;
                    if desc.Monitor == monitor {
                        let output: IDXGIOutput1 = output.cast()?;
                        let rect = desc.DesktopCoordinates;
                        let width = (rect.right - rect.left).max(1) as u32;
                        let height = (rect.bottom - rect.top).max(1) as u32;
                        return Ok(Self {
                            adapter,
                            output,
                            width,
                            height,
                        });
                    }
                }
            }
        }
    }

    pub fn adapter(&self) -> Result<IDXGIAdapter> {
        self.adapter.cast()
    }
}

pub struct Duplication {
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Duplication {
    /// Starts duplicating `target`'s display on `gpu`. `on_frame` gets each new frame's GPU
    /// texture (valid until the frame after next), the hardware cursor overlay if visible,
    /// and its timestamp in 100 ns units on the recorder's clock.
    pub fn start(
        gpu: &Gpu,
        target: DuplicationTarget,
        on_frame: impl FnMut(&ID3D11Texture2D, Option<CursorOverlay>, i64) + Send + 'static,
    ) -> Result<Self> {
        let dupl = unsafe { target.output.DuplicateOutput(&gpu.device)? };
        let copies = [
            frame_texture(&gpu.device, target.width, target.height)?,
            frame_texture(&gpu.device, target.width, target.height)?,
        ];
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let finished = Arc::clone(&ended);
        let worker = Agile(Worker {
            dupl: Some(dupl),
            output: target.output,
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            copies,
            width: target.width,
            height: target.height,
        });
        let thread = std::thread::Builder::new()
            .name("desktop duplication".into())
            .spawn(move || {
                enter_apartment();
                let mut worker = worker;
                worker.0.run(&stopping, on_frame);
                if !stopping.load(Ordering::Acquire) {
                    finished.store(true, Ordering::Release);
                }
            })
            .expect("spawning a thread");
        Ok(Self {
            stop,
            ended,
            thread: Some(thread),
        })
    }

    /// True if the duplication thread exited on its own (resolution change or error).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

impl Drop for Duplication {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Worker {
    /// Held in an `Option` so a lost duplication is released before calling
    /// `DuplicateOutput` again.
    dupl: Option<IDXGIOutputDuplication>,
    output: IDXGIOutput1,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Two textures flipped between frames so the newest frame stays intact for the frame
    /// pacer while the next desktop image copies into the other slot.
    copies: [ID3D11Texture2D; 2],
    width: u32,
    height: u32,
}

/// Releases DXGI's acquired desktop frame on drop, even on early return.
struct ReleaseFrame<'a>(&'a IDXGIOutputDuplication);

impl Drop for ReleaseFrame<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.0.ReleaseFrame() };
    }
}

impl Worker {
    fn run(
        &mut self,
        stop: &AtomicBool,
        mut on_frame: impl FnMut(&ID3D11Texture2D, Option<CursorOverlay>, i64),
    ) {
        let mut current = 0usize;
        let mut has_frame = false;
        let mut pointer_shape: Option<(ID3D11Texture2D, u32, u32)> = None;
        let mut pointer_pos = (0i32, 0i32);
        let mut pointer_visible = false;
        let mut shape_bytes = Vec::new();

        while !stop.load(Ordering::Acquire) {
            let Some(dupl) = self.dupl.as_ref() else {
                return;
            };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let acquired =
                unsafe { dupl.AcquireNextFrame(ACQUIRE_WAIT_MS, &mut info, &mut resource) };
            match acquired {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    if !self.recover(stop) {
                        return;
                    }
                    pointer_shape = None;
                    pointer_visible = false;
                    continue;
                }
                Err(e) => {
                    eprintln!("desktop duplication stopped: {e}");
                    return;
                }
                Ok(()) => {}
            }

            let guard = ReleaseFrame(dupl);
            if info.LastMouseUpdateTime != 0 {
                pointer_visible = info.PointerPosition.Visible.as_bool();
                pointer_pos = (
                    info.PointerPosition.Position.x,
                    info.PointerPosition.Position.y,
                );
                if info.PointerShapeBufferSize > 0
                    && let Some(shape) = read_pointer_shape(
                        dupl,
                        &self.device,
                        info.PointerShapeBufferSize,
                        &mut shape_bytes,
                    )
                {
                    pointer_shape = Some(shape);
                }
            }

            let mut deliver_time = None;
            if info.LastPresentTime != 0
                && let Some(resource) = resource
                && let Ok(desktop) = resource.cast::<ID3D11Texture2D>()
            {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { desktop.GetDesc(&mut desc) };
                if desc.Width != self.width || desc.Height != self.height {
                    drop(guard);
                    return;
                }
                let next = current ^ 1;
                unsafe { self.context.CopyResource(&self.copies[next], &desktop) };
                current = next;
                has_frame = true;
                deliver_time = Some(clock::from_qpc(info.LastPresentTime));
            } else if info.LastMouseUpdateTime != 0 && has_frame {
                deliver_time = Some(clock::from_qpc(info.LastMouseUpdateTime));
            }

            // Release DXGI's desktop buffer before running the conversion and encode path.
            drop(guard);

            if let Some(time) = deliver_time {
                let cursor = pointer_visible.then_some(()).and_then(|()| {
                    pointer_shape
                        .as_ref()
                        .map(|(texture, width, height)| CursorOverlay {
                            texture: texture.clone(),
                            width: *width,
                            height: *height,
                            x: pointer_pos.0,
                            y: pointer_pos.1,
                        })
                });
                on_frame(&self.copies[current], cursor, time);
            }
        }
    }

    /// Re-acquires Desktop Duplication after `DXGI_ERROR_ACCESS_LOST`. Returns `false` if
    /// the display changed size or could not be duplicated again within [`RECOVER_PATIENCE`].
    fn recover(&mut self, stop: &AtomicBool) -> bool {
        // Release the lost duplication first, or Windows can refuse the replacement.
        self.dupl = None;
        let deadline = Instant::now() + RECOVER_PATIENCE;
        while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(RECOVER_STEP);
            if let Ok(desc) = unsafe { self.output.GetDesc() } {
                let rect = desc.DesktopCoordinates;
                let width = (rect.right - rect.left).max(1) as u32;
                let height = (rect.bottom - rect.top).max(1) as u32;
                if width != self.width || height != self.height {
                    return false;
                }
            }
            if let Ok(dupl) = unsafe { self.output.DuplicateOutput(&self.device) } {
                self.dupl = Some(dupl);
                return true;
            }
        }
        false
    }
}

/// Allocates one GPU texture in the desktop's size and format for the ring buffer.
fn frame_texture(device: &ID3D11Device, width: u32, height: u32) -> Result<ID3D11Texture2D> {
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
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    Ok(texture.expect("CreateTexture2D succeeded without a texture"))
}

/// Reads the current hardware cursor shape from DXGI and uploads it as a tiny immutable
/// BGRA texture for the video processor.
fn read_pointer_shape(
    dupl: &IDXGIOutputDuplication,
    device: &ID3D11Device,
    size: u32,
    scratch: &mut Vec<u8>,
) -> Option<(ID3D11Texture2D, u32, u32)> {
    scratch.resize(size as usize, 0);
    let mut required = 0u32;
    let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
    let ok = unsafe {
        dupl.GetFramePointerShape(
            size,
            scratch.as_mut_ptr().cast(),
            &mut required,
            &mut shape_info,
        )
    };
    if ok.is_err() {
        return None;
    }
    let (width, height, pixels) = cursor_bgra(
        shape_info.Type,
        &scratch[..required.min(size) as usize],
        shape_info.Width,
        shape_info.Height,
        shape_info.Pitch,
    )?;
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
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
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
        device
            .CreateTexture2D(&desc, Some(&init), Some(&mut texture))
            .ok()?
    };
    Some((texture?, width, height))
}

/// Turns DXGI's hardware cursor shape bytes into packed 32-bit BGRA pixels with alpha.
fn cursor_bgra(
    kind: u32,
    bytes: &[u8],
    width: u32,
    height: u32,
    pitch: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, pitch) = (width as usize, pitch as usize);
    if w == 0 || height == 0 || pitch == 0 {
        return None;
    }
    if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        let h = height as usize;
        if bytes.len() < h.checked_mul(pitch)? || pitch < w.checked_mul(4)? {
            return None;
        }
        let mut out = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            out.extend_from_slice(&bytes[row * pitch..row * pitch + w * 4]);
        }
        return Some((width, height, out));
    }
    if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        let h = height as usize;
        if bytes.len() < h.checked_mul(pitch)? || pitch < w.checked_mul(4)? {
            return None;
        }
        let mut out = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            let line = &bytes[row * pitch..row * pitch + w * 4];
            for pixel in line.as_chunks::<4>().0 {
                if pixel[3] == 0 {
                    out.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                } else if (pixel[0] | pixel[1] | pixel[2]) == 0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    out.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
                }
            }
        }
        return Some((width, height, out));
    }
    if kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        // Monochrome shapes store the 1-bit AND mask in the top half and the XOR mask in
        // the bottom half.
        let h = (height / 2) as usize;
        if h == 0 || bytes.len() < (h * 2).checked_mul(pitch)? || pitch < w.div_ceil(8) {
            return None;
        }
        let mut out = Vec::with_capacity(w * h * 4);
        for row in 0..h {
            let and_row = &bytes[row * pitch..(row + 1) * pitch];
            let xor_row = &bytes[(row + h) * pitch..(row + h + 1) * pitch];
            for col in 0..w {
                let shift = 7 - (col & 7);
                let and = (and_row[col / 8] >> shift) & 1;
                let xor = (xor_row[col / 8] >> shift) & 1;
                let pixel = match (and, xor) {
                    (0, 0) => [0, 0, 0, 255],
                    (0, 1) => [255, 255, 255, 255],
                    (1, 0) => [0, 0, 0, 0],
                    _ => [200, 200, 200, 255],
                };
                out.extend_from_slice(&pixel);
            }
        }
        return Some((width, h as u32, out));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_cursor_copies_packed_rows() {
        // 2x2 color cursor with 4 bytes of row padding (pitch = 12).
        let mut raw = vec![0u8; 24];
        raw[0..8].copy_from_slice(&[1, 2, 3, 255, 4, 5, 6, 128]);
        raw[12..20].copy_from_slice(&[7, 8, 9, 0, 10, 11, 12, 255]);
        let (w, h, bgra) = cursor_bgra(
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            &raw,
            2,
            2,
            12,
        )
        .unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            bgra,
            [1, 2, 3, 255, 4, 5, 6, 128, 7, 8, 9, 0, 10, 11, 12, 255]
        );
    }

    #[test]
    fn masked_color_cursor_turns_mask_byte_into_alpha() {
        let raw = [
            10, 20, 30, 0, // opaque color
            0, 0, 0, 255, // transparent XOR zero
            50, 60, 70, 255, // non-zero XOR drawn opaque
        ];
        let (w, h, bgra) = cursor_bgra(
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32,
            &raw,
            3,
            1,
            12,
        )
        .unwrap();
        assert_eq!((w, h), (3, 1));
        assert_eq!(bgra, [10, 20, 30, 255, 0, 0, 0, 0, 50, 60, 70, 255]);
    }

    #[test]
    fn monochrome_cursor_decodes_and_xor_masks() {
        // 4x1 monochrome cursor (Height = 2):
        // bits: (0,0)=black, (0,1)=white, (1,0)=transparent, (1,1)=inverted
        let raw = [0b0011_0000, 0b0101_0000];
        let (w, h, bgra) = cursor_bgra(
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            &raw,
            4,
            2,
            1,
        )
        .unwrap();
        assert_eq!((w, h), (4, 1));
        assert_eq!(
            bgra,
            [
                0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 200, 200, 200, 255,
            ]
        );
    }
}
