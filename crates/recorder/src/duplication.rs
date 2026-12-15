//! Screen capture through DXGI Desktop Duplication, used on Windows 10 where
//! `Windows.Graphics.Capture` cannot turn off its yellow border.
//!
//! Frames stay on the graphics card: each new desktop frame is copied into a two-texture
//! GPU ring so DXGI's surface is released at once while the newest picture stays valid for
//! the frame pacer. Hardware cursors Windows keeps off the desktop image are uploaded as a
//! tiny GPU texture and blended by the video processor in the same pass as colour
//! conversion.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
    DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
    DXGI_OUTPUT_DESC, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, HMONITOR,
};
use windows::core::{Error, HRESULT, Interface, PCWSTR, Result};

use crate::clock;
use crate::com::{Agile, enter_apartment};
use crate::convert::{CursorOverlay, Turn, cursor_texture};
use crate::gpu::Gpu;

/// How long `AcquireNextFrame` waits before checking whether capture is stopping.
const ACQUIRE_WAIT_MS: u32 = 50;
/// How long to keep retrying `DuplicateOutput` after `DXGI_ERROR_ACCESS_LOST` (a game
/// switching fullscreen mode) before giving up so the recorder restarts the pipeline. The
/// time the desktop is out of reach (`out_of_reach`) is not counted.
const RECOVER_PATIENCE: Duration = Duration::from_secs(5);
const RECOVER_STEP: Duration = Duration::from_millis(100);
/// How often a display is asked for again once it has been out of reach for longer than
/// [`RECOVER_PATIENCE`]: a PC left locked is asked for hours.
const RECOVER_SLOW_STEP: Duration = Duration::from_millis(500);

/// Whether `DuplicateOutput` refusing with `code` is the desktop being out of reach for
/// now, not a fault: the lock screen or a UAC prompt is showing, or the PC is used from
/// afar and nobody is connected. It is back when the user is, however long that takes, so
/// it is waited for and the recording, its buffer with it, is kept.
fn out_of_reach(code: HRESULT) -> bool {
    code == E_ACCESSDENIED || code == DXGI_ERROR_SESSION_DISCONNECTED
}

/// Why the duplication's thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// It was told to.
    Stopped,
    /// The display hands over another picture than the recording was begun for: its
    /// resolution changed, or it was turned.
    Changed,
    Failed,
}

/// `Duplication::ended`'s states.
const RUNNING: u8 = 0;
const FAILED: u8 = 1;
const CHANGED: u8 = 2;

/// A display's picture as Desktop Duplication hands it over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    /// Its size, in the display's own pixels and as the display's panel holds it: a
    /// display turned to portrait hands its picture over on its side.
    pub size: (u32, u32),
    /// How far it is turned, clockwise, to stand as the desktop does.
    pub turn: Turn,
}

impl Held {
    /// What `output` hands over now.
    ///
    /// ⚠️ Never sized from the output's `DesktopCoordinates`: those are in the recorder's
    /// own units, which are not pixels on a display Windows scales (only the tray's thread
    /// is DPI aware), and frames of another size than the one asked for are all refused.
    /// The display's mode is in pixels whatever the process has told Windows about scaling.
    fn of(desc: &DXGI_OUTPUT_DESC) -> Self {
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let read = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(desc.DeviceName.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
        };
        let desktop = if read.as_bool() && mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0 {
            (mode.dmPelsWidth, mode.dmPelsHeight)
        } else {
            let rect = desc.DesktopCoordinates;
            (
                (rect.right - rect.left).max(1) as u32,
                (rect.bottom - rect.top).max(1) as u32,
            )
        };
        Self::turned(desktop, desc.Rotation)
    }

    /// What a display whose desktop is `desktop` pixels, turned by `rotation`, hands over.
    /// ⚠️ Which way a quarter turn goes is read off Microsoft's Desktop Duplication sample
    /// and has been seen on no display turned to portrait.
    fn turned(desktop: (u32, u32), rotation: DXGI_MODE_ROTATION) -> Self {
        let turn = match rotation {
            DXGI_MODE_ROTATION_ROTATE90 => Turn::Quarter,
            DXGI_MODE_ROTATION_ROTATE180 => Turn::Half,
            DXGI_MODE_ROTATION_ROTATE270 => Turn::ThreeQuarters,
            _ => Turn::None,
        };
        Self {
            // The desktop's sides are the picture's, swapped by a quarter turn either way.
            size: turn.stood(desktop),
            turn,
        }
    }
}

/// A display found on its graphics adapter, before Desktop Duplication starts.
pub struct DuplicationTarget {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    pub held: Held,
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
                        return Ok(Self {
                            adapter,
                            output,
                            held: Held::of(&desc),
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
    /// `RUNNING`, or why the thread ended on its own.
    ended: Arc<AtomicU8>,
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
        let (width, height) = target.held.size;
        let copies = [
            frame_texture(&gpu.device, width, height)?,
            frame_texture(&gpu.device, width, height)?,
        ];
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicU8::new(RUNNING));
        let stopping = Arc::clone(&stop);
        let finished = Arc::clone(&ended);
        let worker = Agile(Worker {
            dupl: Some(dupl),
            output: target.output,
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            copies,
            held: target.held,
        });
        let thread = std::thread::Builder::new()
            .name("desktop duplication".into())
            .spawn(move || {
                enter_apartment();
                let mut worker = worker;
                match worker.0.run(&stopping, on_frame) {
                    End::Stopped => {}
                    End::Changed => finished.store(CHANGED, Ordering::Release),
                    End::Failed => finished.store(FAILED, Ordering::Release),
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
        self.ended.load(Ordering::Acquire) != RUNNING
    }

    /// True if it exited because the display's resolution changed or the display was
    /// turned: nothing is wrong, and a recording begun now gets the display as it is.
    pub fn display_changed(&self) -> bool {
        self.ended.load(Ordering::Acquire) == CHANGED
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
    /// What the display handed over when the recording began, which the ring is sized for.
    held: Held,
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
    ) -> End {
        let mut current = 0usize;
        let mut has_frame = false;
        let mut pointer_shape: Option<(ID3D11Texture2D, u32, u32)> = None;
        let mut pointer_pos = (0i32, 0i32);
        let mut pointer_visible = false;
        let mut shape_bytes = Vec::new();

        while !stop.load(Ordering::Acquire) {
            let Some(dupl) = self.dupl.as_ref() else {
                return End::Failed;
            };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let acquired =
                unsafe { dupl.AcquireNextFrame(ACQUIRE_WAIT_MS, &mut info, &mut resource) };
            match acquired {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    if let Err(end) = self.recover(stop) {
                        return end;
                    }
                    pointer_shape = None;
                    pointer_visible = false;
                    continue;
                }
                Err(e) => {
                    eprintln!("desktop duplication stopped: {e}");
                    return End::Failed;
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
                if (desc.Width, desc.Height) != self.held.size {
                    eprintln!(
                        "desktop duplication stopped: the display hands over {}x{} where {}x{} was expected",
                        desc.Width, desc.Height, self.held.size.0, self.held.size.1
                    );
                    drop(guard);
                    return End::Changed;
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
        End::Stopped
    }

    /// Re-acquires Desktop Duplication after `DXGI_ERROR_ACCESS_LOST`, or says why the
    /// thread ends: the display hands over another picture now, or it could not be
    /// duplicated again within [`RECOVER_PATIENCE`]. A desktop out of reach (`out_of_reach`)
    /// is waited for without end: meanwhile the frame pacer repeats the last picture, so
    /// the recording runs on and what its buffer holds is kept.
    fn recover(&mut self, stop: &AtomicBool) -> std::result::Result<(), End> {
        // Release the lost duplication first, or Windows can refuse the replacement.
        self.dupl = None;
        let began = Instant::now();
        let mut deadline = began + RECOVER_PATIENCE;
        while !stop.load(Ordering::Acquire) {
            std::thread::sleep(if began.elapsed() < RECOVER_PATIENCE {
                RECOVER_STEP
            } else {
                RECOVER_SLOW_STEP
            });
            if let Ok(desc) = unsafe { self.output.GetDesc() }
                && Held::of(&desc) != self.held
            {
                return Err(End::Changed);
            }
            match unsafe { self.output.DuplicateOutput(&self.device) } {
                Ok(dupl) => {
                    self.dupl = Some(dupl);
                    return Ok(());
                }
                // Patience is for the time it is refused for anything else.
                Err(e) if out_of_reach(e.code()) => deadline = Instant::now() + RECOVER_PATIENCE,
                Err(e) if Instant::now() >= deadline => {
                    eprintln!("desktop duplication stopped: the display is not given back: {e}");
                    return Err(End::Failed);
                }
                Err(_) => {}
            }
        }
        Err(End::Stopped)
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

/// Reads the current hardware cursor shape from DXGI and uploads it as a tiny BGRA texture
/// for the video processor.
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
    let texture = cursor_texture(device, width, height, &pixels).ok()?;
    Some((texture, width, height))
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
    use std::sync::atomic::AtomicU32;

    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_IDENTITY;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_UNSUPPORTED};
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};

    use super::*;

    #[test]
    fn a_locked_pc_is_waited_for_and_a_fault_is_not() {
        // The lock screen or a UAC prompt, and nobody connected from afar.
        assert!(out_of_reach(E_ACCESSDENIED));
        assert!(out_of_reach(DXGI_ERROR_SESSION_DISCONNECTED));
        // A display that is gone, a driver that reset: the recording starts over.
        assert!(!out_of_reach(DXGI_ERROR_NOT_FOUND));
        assert!(!out_of_reach(DXGI_ERROR_ACCESS_LOST));
        assert!(!out_of_reach(DXGI_ERROR_DEVICE_REMOVED));
        assert!(!out_of_reach(DXGI_ERROR_UNSUPPORTED));
    }

    #[test]
    fn a_display_on_its_side_hands_its_picture_over_unturned() {
        // Landscape: the desktop's own size.
        assert_eq!(
            Held::turned((2560, 1440), DXGI_MODE_ROTATION_IDENTITY),
            Held {
                size: (2560, 1440),
                turn: Turn::None
            }
        );
        // Portrait: the desktop is 1080 wide, and the panel still holds 1920 across.
        assert_eq!(
            Held::turned((1080, 1920), DXGI_MODE_ROTATION_ROTATE90),
            Held {
                size: (1920, 1080),
                turn: Turn::Quarter
            }
        );
        assert_eq!(
            Held::turned((1080, 1920), DXGI_MODE_ROTATION_ROTATE270),
            Held {
                size: (1920, 1080),
                turn: Turn::ThreeQuarters
            }
        );
        // Upside down keeps its sides.
        assert_eq!(
            Held::turned((1920, 1080), DXGI_MODE_ROTATION_ROTATE180),
            Held {
                size: (1920, 1080),
                turn: Turn::Half
            }
        );
        // What stands upright is the desktop again.
        let held = Held::turned((1080, 1920), DXGI_MODE_ROTATION_ROTATE90);
        assert_eq!(held.turn.stood(held.size), (1080, 1920));
    }

    /// The primary display hands over frames of the size it was found to have: a frame of
    /// another size ends the capture, which is what a wrongly sized display did.
    #[test]
    #[ignore = "duplicates the primary display for a moment, on the graphics card alone"]
    fn a_display_hands_over_frames_of_the_size_found() {
        let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let target = DuplicationTarget::monitor(monitor).unwrap();
        let held = target.held;
        println!("held {held:?}");
        let gpu = Gpu::on_adapter(Some(&target.adapter().unwrap())).unwrap();
        let frames = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&frames);
        let duplication = Duplication::start(&gpu, target, move |texture, _, _| {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            assert_eq!((desc.Width, desc.Height), held.size);
            seen.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while frames.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!duplication.ended(), "the display's frames were refused");
        assert!(frames.load(Ordering::Relaxed) > 0, "no frame in 3 s");
    }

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
