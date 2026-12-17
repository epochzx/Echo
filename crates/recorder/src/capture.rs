//! Screen capture through Windows.Graphics.Capture. Windows composes the monitor's picture,
//! cursor included, and hands over each new frame as a GPU texture. Nothing runs inside the
//! game being shown.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess,
    GraphicsCaptureAccessKind, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, Result, factory};

use crate::convert::CursorOverlay;
use crate::duplication::{Duplication, DuplicationTarget};
use crate::gpu::Gpu;

/// Frames Windows may have out at once. One kept as the newest picture and one arriving.
const POOL_FRAMES: i32 = 2;

pub enum Capture {
    Wgc {
        session: GraphicsCaptureSession,
        pool: Direct3D11CaptureFramePool,
        token: i64,
        /// Set once Windows says the display captured has gone.
        closed: Arc<AtomicBool>,
    },
    Duplication(Duplication),
}

/// A monitor or a window that can be captured, before capture starts.
pub struct Source {
    item: GraphicsCaptureItem,
    /// Whether it is a whole display. A window that closes is the game's to follow.
    display: bool,
    pub width: u32,
    pub height: u32,
}

impl Source {
    pub fn monitor(monitor: HMONITOR) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor)? };
        let size = item.Size()?;
        Ok(Self {
            item,
            display: true,
            width: size.Width as u32,
            height: size.Height as u32,
        })
    }

    /// One window alone, whatever is in front of it. The picture is the size the window is
    /// now; a window that changes size afterwards is cut or padded to it.
    pub fn window(window: HWND) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(window)? };
        let size = item.Size()?;
        Ok(Self {
            item,
            display: false,
            width: size.Width as u32,
            height: size.Height as u32,
        })
    }
}

impl Capture {
    /// Starts capturing. `on_frame` gets each frame's texture and its time in 100 ns units
    /// on the system's monotonic clock. The texture keeps that picture until the next call,
    /// so it can be kept and shown again while the screen stands still.
    ///
    /// `min_interval` (100 ns units) asks Windows not to deliver frames closer together
    /// than that; older Windows ignores it and delivers every frame.
    ///
    /// Fails rather than show the yellow capture border, which would sit over the game and
    /// in anything else recording the screen.
    pub fn start(
        gpu: &Gpu,
        source: &Source,
        min_interval: i64,
        on_frame: impl FnMut(&ID3D11Texture2D, i64) + Send + 'static,
    ) -> Result<Self> {
        let size = source.item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &gpu.winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL_FRAMES,
            size,
        )?;
        let session = pool.CreateCaptureSession(&source.item)?;

        // Windows only honours the request to drop the border after this access call.
        let _ = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless)
            .and_then(|request| request.join());
        let _ = session.SetIsBorderRequired(false);
        if session.IsBorderRequired().unwrap_or(true) {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_ACCESSDENIED,
                "Windows would draw its capture border around the screen and this version \
                 cannot turn it off",
            ));
        }
        // Cursor capture is on by default; Windows 10 older than 2004 lacks this setter.
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetMinUpdateInterval(TimeSpan {
            duration: min_interval,
        });

        // The callback, and the frame whose texture it was last given.
        let state = Mutex::new((on_frame, None::<Direct3D11CaptureFrame>));
        let token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            windows::core::IInspectable,
        >::new(move |pool, _| {
            let Some(pool) = pool.as_ref() else {
                return Ok(());
            };
            // Always take the frame, or the pool fills and Windows stops delivering.
            let frame = pool.TryGetNextFrame()?;
            // If the previous frame is still being handled, this one is dropped.
            let Ok(mut state) = state.try_lock() else {
                return frame.Close();
            };
            let (on_frame, held) = &mut *state;
            let time = frame.SystemRelativeTime()?.duration;
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            on_frame(&texture, time);
            // Windows reuses a frame's texture once the frame is closed. Closing the one
            // before only now is what keeps the newest texture good until the next arrives.
            match held.replace(frame) {
                Some(previous) => previous.Close(),
                None => Ok(()),
            }
        }))?;

        // A display that goes sends no more frames, which is also how a still screen looks.
        let closed = Arc::new(AtomicBool::new(false));
        if source.display {
            let gone = Arc::clone(&closed);
            let _ = source.item.Closed(&TypedEventHandler::<
                GraphicsCaptureItem,
                windows::core::IInspectable,
            >::new(move |_, _| {
                gone.store(true, Ordering::Release);
                Ok(())
            }));
        }

        session.StartCapture()?;
        Ok(Self::Wgc {
            session,
            pool,
            token,
            closed,
        })
    }

    /// Starts capturing a display through DXGI Desktop Duplication (used on Windows 10,
    /// where `Windows.Graphics.Capture` cannot turn off its yellow capture border).
    pub fn start_duplication(
        gpu: &Gpu,
        target: DuplicationTarget,
        on_frame: impl FnMut(&ID3D11Texture2D, Option<CursorOverlay>, i64) + Send + 'static,
    ) -> Result<Self> {
        Ok(Self::Duplication(Duplication::start(
            gpu, target, on_frame,
        )?))
    }

    /// True when the capture backend stopped on its own (for example, the display captured
    /// has gone, or a display mode change under Desktop Duplication).
    pub fn ended(&self) -> bool {
        match self {
            Self::Wgc { closed, .. } => closed.load(Ordering::Acquire),
            Self::Duplication(duplication) => duplication.ended(),
        }
    }

    /// True when it stopped because the display's resolution changed or the display was
    /// turned, under Desktop Duplication.
    pub fn display_changed(&self) -> bool {
        match self {
            Self::Wgc { .. } => false,
            Self::Duplication(duplication) => duplication.display_changed(),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Self::Wgc {
            session,
            pool,
            token,
            ..
        } = self
        {
            let _ = pool.RemoveFrameArrived(*token);
            let _ = session.Close();
            let _ = pool.Close();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;
    use std::time::Duration;

    use echo_core::displays;

    use super::*;
    use crate::com::enter_apartment;

    #[test]
    #[ignore = "captures the main display for 2 s, keeping nothing"]
    fn a_display_that_stays_is_not_taken_for_gone() {
        enter_apartment();
        let gpu = Gpu::new().unwrap();
        let display = displays::current(0).unwrap();
        let source = Source::monitor(HMONITOR(display.handle as _)).unwrap();
        let frames = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&frames);
        let capture = Capture::start(&gpu, &source, 0, move |_, _| {
            counted.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        std::thread::sleep(Duration::from_secs(2));
        assert!(!capture.ended());
        assert_eq!(displays::current(0), Some(display));
        assert!(frames.load(Ordering::Relaxed) > 0, "no frame came");
    }
}
