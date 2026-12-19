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

// one held as latest frame, one incoming
const POOL_FRAMES: i32 = 2;

pub enum Capture {
    Wgc {
        session: GraphicsCaptureSession,
        pool: Direct3D11CaptureFramePool,
        token: i64,
        // set when captured display closes
        closed: Arc<AtomicBool>,
    },
    Duplication(Duplication),
}

pub struct Source {
    item: GraphicsCaptureItem,
    // true for monitor, false for window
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

    // captures window at current size, later resizes are cropped or padded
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
    // times in 100 ns qpc units, texture stays valid until next callback, fails if border cannot hide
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

        // required before windows honors borderless flag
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
        // older windows 10 lacks cursor capture setter
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetMinUpdateInterval(TimeSpan {
            duration: min_interval,
        });

        let state = Mutex::new((on_frame, None::<Direct3D11CaptureFrame>));
        let token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            windows::core::IInspectable,
        >::new(move |pool, _| {
            let Some(pool) = pool.as_ref() else {
                return Ok(());
            };
            // must drain pool or windows stalls delivery
            let frame = pool.TryGetNextFrame()?;
            // drop frame if previous callback still running
            let Ok(mut state) = state.try_lock() else {
                return frame.Close();
            };
            let (on_frame, held) = &mut *state;
            let time = frame.SystemRelativeTime()?.duration;
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            on_frame(&texture, time);
            // keep previous frame open until next arrives so texture stays valid
            match held.replace(frame) {
                Some(previous) => previous.Close(),
                None => Ok(()),
            }
        }))?;

        // closed event distinguishes removed display from still screen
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

    // dxgi desktop duplication fallback for windows 10 without borderless wgc
    pub fn start_duplication(
        gpu: &Gpu,
        target: DuplicationTarget,
        on_frame: impl FnMut(&ID3D11Texture2D, Option<CursorOverlay>, i64) + Send + 'static,
    ) -> Result<Self> {
        Ok(Self::Duplication(Duplication::start(
            gpu, target, on_frame,
        )?))
    }

    // true when backend stopped on display removal or mode change
    pub fn ended(&self) -> bool {
        match self {
            Self::Wgc { closed, .. } => closed.load(Ordering::Acquire),
            Self::Duplication(duplication) => duplication.ended(),
        }
    }

    // true on dxgi duplication resolution or rotation change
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
