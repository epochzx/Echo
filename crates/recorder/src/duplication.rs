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

// acquire wait timeout ms
const ACQUIRE_WAIT_MS: u32 = 50;
// retry budget after access lost, excludes lock/uac time
const RECOVER_PATIENCE: Duration = Duration::from_secs(5);
const RECOVER_STEP: Duration = Duration::from_millis(100);
// slow retry interval while desktop stays out of reach
const RECOVER_SLOW_STEP: Duration = Duration::from_millis(500);

// lock screen, uac, or disconnected rdp; wait indefinitely to keep buffer
fn out_of_reach(code: HRESULT) -> bool {
    code == E_ACCESSDENIED || code == DXGI_ERROR_SESSION_DISCONNECTED
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Stopped,
    // display resolution or rotation changed
    Changed,
    Failed,
}

const RUNNING: u8 = 0;
const FAILED: u8 = 1;
const CHANGED: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    // physical panel pixels before rotation
    pub size: (u32, u32),
    // clockwise turn to desktop orientation
    pub turn: Turn,
}

impl Held {
    // query display mode for physical pixels; desktop coordinates are dpi-scaled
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

    fn turned(desktop: (u32, u32), rotation: DXGI_MODE_ROTATION) -> Self {
        let turn = match rotation {
            DXGI_MODE_ROTATION_ROTATE90 => Turn::Quarter,
            DXGI_MODE_ROTATION_ROTATE180 => Turn::Half,
            DXGI_MODE_ROTATION_ROTATE270 => Turn::ThreeQuarters,
            _ => Turn::None,
        };
        Self {
            // swap sides for quarter turns to get unrotated panel size
            size: turn.stood(desktop),
            turn,
        }
    }
}

pub struct DuplicationTarget {
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    pub held: Held,
}

impl DuplicationTarget {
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
    ended: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

impl Duplication {
    // texture valid until frame after next; timestamp in 100 ns units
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

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire) != RUNNING
    }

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
    // option so lost duplication drops before reacquiring
    dupl: Option<IDXGIOutputDuplication>,
    output: IDXGIOutput1,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    // two-slot gpu ring so pacer keeps last frame while next copies
    copies: [ID3D11Texture2D; 2],
    // panel mode ring is sized for
    held: Held,
}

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

            // release dxgi surface before convert and encode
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

    // retries after access lost; waits indefinitely while desktop is out of reach
    fn recover(&mut self, stop: &AtomicBool) -> std::result::Result<(), End> {
        // drop old duplication first or windows may reject replacement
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
                // pause retry budget while desktop is out of reach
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
        // top half 1-bit and mask, bottom half xor mask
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
        assert!(out_of_reach(E_ACCESSDENIED));
        assert!(out_of_reach(DXGI_ERROR_SESSION_DISCONNECTED));
        assert!(!out_of_reach(DXGI_ERROR_NOT_FOUND));
        assert!(!out_of_reach(DXGI_ERROR_ACCESS_LOST));
        assert!(!out_of_reach(DXGI_ERROR_DEVICE_REMOVED));
        assert!(!out_of_reach(DXGI_ERROR_UNSUPPORTED));
    }

    #[test]
    fn a_display_on_its_side_hands_its_picture_over_unturned() {
        assert_eq!(
            Held::turned((2560, 1440), DXGI_MODE_ROTATION_IDENTITY),
            Held {
                size: (2560, 1440),
                turn: Turn::None
            }
        );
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
        assert_eq!(
            Held::turned((1920, 1080), DXGI_MODE_ROTATION_ROTATE180),
            Held {
                size: (1920, 1080),
                turn: Turn::Half
            }
        );
        let held = Held::turned((1080, 1920), DXGI_MODE_ROTATION_ROTATE90);
        assert_eq!(held.turn.stood(held.size), (1080, 1920));
    }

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
        let raw = [10, 20, 30, 0, 0, 0, 0, 255, 50, 60, 70, 255];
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
        // (and, xor): 00 black, 01 white, 10 clear, 11 inverted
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
