//! Plays a clip inside the window. GPUI has no video element on Windows, so Windows' own
//! media engine does the playing, and draws into a small window of ours laid over the part
//! of the viewer kept for the picture. The engine decodes on the GPU and paints its frames
//! itself; nothing of the picture passes through this program.
//!
//! Nothing the viewer draws can lie over that window, so the crop's frame is a see-through
//! window of its own over it, drawn here, and the clip plays on under it. It is not inside
//! the viewer's window but owned by it: the viewer's window is drawn by composition alone,
//! which leaves a see-through window inside it unseen.

use std::cell::Cell;
use std::path::Path;

use futures::channel::mpsc::UnboundedSender;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, ClientToScreen,
    CombineRgn, CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, RGN_DIFF, SelectObject, SetWindowRgn,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory, IMFMediaEngineEx,
    IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, MF_MEDIA_ENGINE_EVENT_LOADEDDATA,
    MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_EVENT_PAUSE,
    MF_MEDIA_ENGINE_EVENT_PLAYING, MF_MEDIA_ENGINE_EVENT_SEEKED, MF_MEDIA_ENGINE_EVENT_TIMEUPDATE,
    MF_MEDIA_ENGINE_PLAYBACK_HWND, MF_MEDIA_ENGINE_REAL_TIME_MODE, MF_VERSION, MFCreateAttributes,
    MFSTARTUP_FULL, MFShutdown, MFStartup, MFVideoNormalizedRect,
};
use windows::Win32::Media::MediaFoundation::{MF_MT_MAJOR_TYPE, MFMediaType_Audio};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Variant::VT_CLSID;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HTTRANSPARENT, IsIconic, RegisterClassW,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos,
    ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NCHITTEST,
    WM_WINDOWPOSCHANGED, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BSTR, Error, Interface, Result, implement, w};

use crate::crop::{self, Frame};
use crate::sharing;

/// What the engine says has happened. It says so on a thread of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Happened {
    /// The clip's length and size are known.
    Loaded,
    /// The clip can be played from its start.
    Ready,
    /// The engine has the clip's first picture ready to paint: from here its window
    /// shows the clip, and is shown.
    FirstFrame,
    Playing,
    Paused,
    /// Play reached the end of the clip.
    Ended,
    /// Play moved on.
    Moved,
    /// A seek landed.
    Sought,
    Failed,
}

pub struct Video {
    engine: IMFMediaEngine,
    window: HWND,
    /// Where the window was last put: left, top, width, height.
    placed: Cell<(i32, i32, i32, i32)>,
    /// The part of each frame shown: left, top, right and bottom, each from 0 to 1. None
    /// until the picture is first zoomed: the engine then shows the frame as it chooses.
    part: Cell<Option<(f32, f32, f32, f32)>>,
    /// The part of the parent window the picture is left out of, if any.
    hole: Cell<Option<Hole>>,
    /// Whether the picture is on the parent window.
    shown: Cell<bool>,
    /// The see-through window over the picture that the crop's frame is drawn in, unless
    /// Windows refused it, and the frame, while the crop is open.
    shade: Option<Box<Shade>>,
    frame: Cell<Option<Frame>>,
    closed: Cell<bool>,
}

/// A part of the parent window: left, top, right and bottom in the screen's own pixels,
/// and how round its corners are in them.
pub type Hole = ((i32, i32, i32, i32), i32);

#[implement(IMFMediaEngineNotify)]
struct Notify(UnboundedSender<Happened>);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        let event = event as i32;
        let happened = [
            (MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, Happened::Loaded),
            (MF_MEDIA_ENGINE_EVENT_LOADEDDATA, Happened::Ready),
            (MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, Happened::FirstFrame),
            (MF_MEDIA_ENGINE_EVENT_PLAYING, Happened::Playing),
            (MF_MEDIA_ENGINE_EVENT_PAUSE, Happened::Paused),
            (MF_MEDIA_ENGINE_EVENT_ENDED, Happened::Ended),
            (MF_MEDIA_ENGINE_EVENT_TIMEUPDATE, Happened::Moved),
            (MF_MEDIA_ENGINE_EVENT_SEEKED, Happened::Sought),
            (MF_MEDIA_ENGINE_EVENT_ERROR, Happened::Failed),
        ]
        .into_iter()
        .find(|(code, _)| code.0 == event);
        if let Some((_, happened)) = happened {
            let _ = self.0.unbounded_send(happened);
        }
        Ok(())
    }
}

impl Video {
    /// Opens `clip`, paused at its start, in a window inside `parent`. What happens to it
    /// from then on is sent to `events`. The window has no size until it is placed, and
    /// is not on the parent until it is shown (`show`).
    /// `volume` is how loud it plays, from 0 to 1.
    pub fn open(
        parent: HWND,
        clip: &Path,
        muted: bool,
        volume: f64,
        events: UnboundedSender<Happened>,
    ) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let window = match picture_window(
                parent,
                WINDOW_EX_STYLE::default(),
                WS_CHILD | WS_CLIPSIBLINGS,
            ) {
                Ok(window) => window,
                Err(e) => {
                    let _ = MFShutdown();
                    return Err(e);
                }
            };
            // Without it the clip plays and the crop has no frame.
            let shade = Shade::open(parent)
                .inspect_err(|e| eprintln!("no window for the crop's frame: {e}"))
                .ok();
            let engine = (|| {
                let mut attributes = None;
                MFCreateAttributes(&mut attributes, 2)?;
                let attributes =
                    attributes.expect("MFCreateAttributes succeeded without attributes");
                let notify: IMFMediaEngineNotify = Notify(events).into();
                attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
                attributes.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, window.0 as u64)?;
                let factory: IMFMediaEngineClassFactory =
                    CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
                // In its real-time mode a change of sound track holds play up far less.
                let engine =
                    factory.CreateInstance(MF_MEDIA_ENGINE_REAL_TIME_MODE.0 as u32, &attributes)?;
                // Before the clip is given, so not one sample of it is heard.
                engine.SetMuted(muted)?;
                engine.SetVolume(volume.clamp(0., 1.))?;
                // Through a stream of ours, so that the clip's file can be written while it
                // plays. ⚠️ `Load` is not called: the engine loads what it is given by
                // itself, and told to, drops the stream and opens the name in its place.
                // The name only says what kind of file it is.
                engine
                    .cast::<IMFMediaEngineEx>()?
                    .SetSourceFromByteStream(&sharing::stream(clip)?, &BSTR::from("clip.mp4"))?;
                Ok(engine)
            })();
            match engine {
                Ok(engine) => Ok(Self {
                    engine,
                    window,
                    placed: Cell::new((0, 0, 0, 0)),
                    part: Cell::new(None),
                    hole: Cell::new(None),
                    shown: Cell::new(false),
                    shade,
                    frame: Cell::new(None),
                    closed: Cell::new(false),
                }),
                Err(e) => {
                    if let Some(shade) = &shade {
                        shade.close();
                    }
                    let _ = DestroyWindow(window);
                    let _ = MFShutdown();
                    Err(e)
                }
            }
        }
    }

    /// Takes the picture off the window, or puts it back. It is a window of its own over
    /// the viewer's, so anything the viewer draws there is under it until it is hidden.
    /// The clip goes on playing. The crop's frame goes with it.
    pub fn show(&self, shown: bool) {
        unsafe {
            let _ = ShowWindow(self.window, if shown { SW_SHOWNA } else { SW_HIDE });
        }
        if self.shown.replace(shown) != shown {
            self.draw_frame();
        }
    }

    /// Draws the crop's frame over the picture, or with `None` takes it away.
    pub fn frame(&self, frame: Option<Frame>) {
        if self.frame.replace(frame) != frame {
            self.draw_frame();
        }
    }

    /// Draws the crop's frame in its window over the picture, wherever the picture is,
    /// leaving the picture's hole clear for what shows through it. With no frame, or the
    /// picture off the window, the frame's window is hidden.
    fn draw_frame(&self) {
        let _ = self.try_draw_frame();
    }

    fn try_draw_frame(&self) -> Result<()> {
        let Some(shade) = &self.shade else {
            return Ok(());
        };
        let placed @ (left, top, width, height) = self.placed.get();
        let frame = self
            .frame
            .get()
            .filter(|_| self.shown.get() && width > 0 && height > 0);
        let Some(frame) = frame else {
            unsafe {
                let _ = ShowWindow(shade.window, SW_HIDE);
            }
            return Ok(());
        };
        let holes = match self.hole.get() {
            Some((hole, corner)) if hole_in(placed, hole).is_some() => rounded(
                (hole.0 - left, hole.1 - top, hole.2 - left, hole.3 - top),
                corner,
            ),
            _ => Vec::new(),
        };
        let pixels = crop::shade((width, height), frame, &holes);
        let margin = frame.margin();
        let size = (width + 2 * margin, height + 2 * margin);
        shade.at.set((left - margin, top - margin));
        unsafe {
            let at = shade.on_screen();
            paint_layered(shade.window, &pixels, size, at)
                .inspect_err(|e| eprintln!("the crop's frame was not drawn: {e}"))?;
            // Owned, it lies over the viewer's window without being put there.
            SetWindowPos(
                shade.window,
                None,
                at.x,
                at.y,
                size.0,
                size.1,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            )
        }
    }

    /// Puts the picture at this place in the parent window, in the screen's own pixels.
    pub fn place(&self, left: i32, top: i32, width: i32, height: i32) {
        let place = (left, top, width.max(0), height.max(0));
        if self.placed.replace(place) != place {
            unsafe {
                let _ = SetWindowPos(
                    self.window,
                    None,
                    place.0,
                    place.1,
                    place.2,
                    place.3,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            // The engine does not notice its window changing size: told nothing, it goes
            // on painting at the size the window had when the clip was opened.
            let _ = self.update_stream();
            // A hole is kept where it is in the parent, wherever the picture has moved.
            if self.hole.get().is_some() {
                self.shape();
            }
            self.draw_frame();
        }
    }

    /// Has the engine paint the picture again where it is, as after a move: a clip
    /// standing still is painted once, and that may have been before its window showed.
    pub fn paint_again(&self) {
        let (_, _, width, height) = self.placed.get();
        if width > 0 && height > 0 {
            let _ = self.update_stream();
        }
    }

    /// Shows only this part of each frame (left, top, right and bottom, each from 0 to
    /// 1), filling the whole window: the picture zoomed in. All of it is `(0, 0, 1, 1)`.
    pub fn show_part(&self, part: (f32, f32, f32, f32)) {
        if self.part.replace(Some(part)) != Some(part) {
            let _ = self.update_stream();
        }
    }

    /// Tells the engine what part of each frame to show, and the size of its window. A
    /// clip never zoomed names no part, and the engine shows the frame as it chooses.
    fn update_stream(&self) -> Result<()> {
        let (_, _, width, height) = self.placed.get();
        let source = self
            .part
            .get()
            .map(|(left, top, right, bottom)| MFVideoNormalizedRect {
                left,
                top,
                right,
                bottom,
            });
        let whole = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        unsafe {
            self.engine.cast::<IMFMediaEngineEx>()?.UpdateVideoStream(
                source.as_ref().map(|source| source as *const _),
                Some(&whole),
                None,
            )
        }
    }

    /// Leaves the picture out of one part of the parent window (left, top, right and
    /// bottom, in the screen's own pixels, and how round its corners are in them), so that
    /// what the viewer draws there shows through: a menu that hangs over the picture, with
    /// the clip showing round its corners. `None` makes the picture whole again. The
    /// picture goes on showing everywhere else.
    pub fn cut(&self, hole: Option<Hole>) {
        if self.hole.replace(hole) != hole {
            self.shape();
            self.draw_frame();
        }
    }

    /// Gives the picture's window its shape: all of it, or all but the hole. The hole is
    /// rounded where it lies whole and then cut off at the picture's edges, so a corner of
    /// it is round only where it is the hole's own.
    fn shape(&self) {
        let placed = self.placed.get();
        let hole = self
            .hole
            .get()
            .filter(|&(hole, _)| hole_in(placed, hole).is_some());
        unsafe {
            let Some(((left, top, right, bottom), corner)) = hole else {
                let _ = SetWindowRgn(self.window, None, true);
                return;
            };
            let shape = CreateRectRgn(0, 0, placed.2, placed.3);
            let (x, y) = (placed.0, placed.1);
            for (left, top, right, bottom) in
                rounded((left - x, top - y, right - x, bottom - y), corner)
            {
                let out = CreateRectRgn(left, top, right, bottom);
                CombineRgn(Some(shape), Some(shape), Some(out), RGN_DIFF);
                let _ = DeleteObject(out.into());
            }
            // Windows keeps a shape it has taken; one it refused is still ours.
            if SetWindowRgn(self.window, Some(shape), true) == 0 {
                let _ = DeleteObject(shape.into());
            }
        }
    }

    pub fn play(&self) {
        unsafe {
            let _ = self.engine.Play();
        }
    }

    pub fn pause(&self) {
        unsafe {
            let _ = self.engine.Pause();
        }
    }

    /// Moves to `seconds` from the start of the clip.
    pub fn seek(&self, seconds: f64) {
        unsafe {
            let _ = self.engine.SetCurrentTime(seconds.max(0.));
        }
    }

    /// How far into the clip it is, in seconds.
    pub fn position(&self) -> f64 {
        unsafe { self.engine.GetCurrentTime() }
    }

    /// How long the clip is, in seconds, once that is known.
    pub fn length(&self) -> Option<f64> {
        let length = unsafe { self.engine.GetDuration() };
        (length.is_finite() && length > 0.).then_some(length)
    }

    /// The picture's width and height, once known.
    pub fn size(&self) -> Option<(u32, u32)> {
        let (mut width, mut height) = (0, 0);
        unsafe {
            self.engine
                .GetNativeVideoSize(Some(&mut width), Some(&mut height))
                .ok()?;
        }
        (width > 0 && height > 0).then_some((width, height))
    }

    /// Each of the clip's tracks, in the file's order: whether it is sound, and whether it
    /// is switched on.
    pub fn tracks(&self) -> Vec<(bool, bool)> {
        let Ok(engine) = self.engine.cast::<IMFMediaEngineEx>() else {
            return Vec::new();
        };
        unsafe {
            (0..engine.GetNumberOfStreams().unwrap_or(0))
                .map(|track| {
                    let mut kind = engine
                        .GetStreamAttribute(track, &MF_MT_MAJOR_TYPE)
                        .unwrap_or_default();
                    let held = &kind.Anonymous.Anonymous;
                    let sound = held.vt == VT_CLSID
                        && !held.Anonymous.puuid.is_null()
                        && *held.Anonymous.puuid == MFMediaType_Audio;
                    let _ = PropVariantClear(&mut kind);
                    let on = engine
                        .GetStreamSelection(track)
                        .is_ok_and(|on| on.as_bool());
                    (sound, on)
                })
                .collect()
        }
    }

    /// Switches on one sound track alone, as [`Video::play_sound_tracks`] does.
    #[cfg(test)]
    pub fn play_sound_track(&self, wanted: usize) {
        self.play_sound_tracks(&[wanted]);
    }

    /// Switches on these sound tracks together and no other, counted among the sound
    /// tracks from 0, once the clip is loaded. The engine plays them mixed, each as loud
    /// as it is alone. ⚠️ Left to itself the engine does not go by which track the file
    /// marks to play: of three alike it takes the last, which in a clip of ours is the
    /// microphone by itself.
    pub fn play_sound_tracks(&self, wanted: &[usize]) {
        let Ok(engine) = self.engine.cast::<IMFMediaEngineEx>() else {
            return;
        };
        let (mut seen, mut changed) = (0, false);
        for (track, (sound, on)) in self.tracks().into_iter().enumerate() {
            if !sound {
                continue;
            }
            let this = wanted.contains(&seen);
            seen += 1;
            if on != this {
                unsafe {
                    let _ = engine.SetStreamSelection(track as u32, this);
                }
                changed = true;
            }
        }
        if changed {
            unsafe {
                let _ = engine.ApplyStreamSelections();
            }
        }
    }

    /// Plays with no sound, or with it again.
    pub fn mute(&self, muted: bool) {
        unsafe {
            let _ = self.engine.SetMuted(muted);
        }
    }

    /// Plays this loud from here on, from 0 to 1. Unlike a change of sound track it can
    /// be asked while the clip stands still: moves made after it are kept.
    pub fn volume(&self, volume: f64) {
        unsafe {
            let _ = self.engine.SetVolume(volume.clamp(0., 1.));
        }
    }

    /// What went wrong, as the engine numbers it, after `Happened::Failed`.
    pub fn error(&self) -> Option<u16> {
        unsafe { self.engine.GetError().ok().map(|e| e.GetErrorCode()) }
    }
}

impl Video {
    /// Stops for good, takes the picture off the screen and lets go of the clip's file, so
    /// it can be replaced or deleted. Nothing else does anything after this.
    pub fn close(&self) {
        if !self.closed.replace(true) {
            unsafe {
                let _ = self.engine.Shutdown();
                if let Some(shade) = &self.shade {
                    shade.close();
                }
                let _ = DestroyWindow(self.window);
                let _ = MFShutdown();
            }
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        self.close();
    }
}

/// The crop's frame's window: see-through, passing the mouse to what is under it, and
/// owned by the viewer's window, so it stays over it and goes with it when it is
/// minimised. The viewer's window is heard moving (`follow`), and this one moves with it.
struct Shade {
    owner: HWND,
    window: HWND,
    /// Where its corner is in the owner's client area, in the screen's own pixels.
    at: Cell<(i32, i32)>,
}

impl Shade {
    /// Makes it, hidden, and listens to `owner` move. Boxed, as `follow` is given where it is.
    unsafe fn open(owner: HWND) -> Result<Box<Self>> {
        unsafe {
            let window = picture_window(
                owner,
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                WS_POPUP,
            )?;
            let shade = Box::new(Self {
                owner,
                window,
                at: Cell::new((0, 0)),
            });
            if !SetWindowSubclass(owner, Some(follow), shade.id(), shade.id()).as_bool() {
                let e = Error::from_thread();
                let _ = DestroyWindow(window);
                return Err(e);
            }
            Ok(shade)
        }
    }

    /// What `follow` is given, and knows it by: where it is.
    fn id(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    /// Where its corner is on the screen.
    fn on_screen(&self) -> POINT {
        let (x, y) = self.at.get();
        let mut at = POINT { x, y };
        unsafe {
            let _ = ClientToScreen(self.owner, &mut at);
        }
        at
    }

    /// Stops listening to the owner and takes the window away.
    fn close(&self) {
        unsafe {
            let _ = RemoveWindowSubclass(self.owner, Some(follow), self.id());
            let _ = DestroyWindow(self.window);
        }
    }
}

/// Hears every message to the viewer's window, and keeps the crop's frame's window over
/// the picture as the viewer's moves. `shade` is the `Shade`, kept until it stops this.
unsafe extern "system" fn follow(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    shade: usize,
) -> LRESULT {
    unsafe {
        // Hidden or not, as Windows may show it again with the owner, wherever it was.
        if message == WM_WINDOWPOSCHANGED && !IsIconic(window).as_bool() {
            let shade = &*(shade as *const Shade);
            let at = shade.on_screen();
            let _ = SetWindowPos(
                shade.window,
                None,
                at.x,
                at.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

/// The part of a picture that a hole in its parent window takes out of it, as left, top,
/// right and bottom from the picture's own corner. `placed` is the picture's left, top,
/// width and height in the parent, `hole` the hole's left, top, right and bottom there.
/// `None` where the hole misses the picture.
fn hole_in(
    placed: (i32, i32, i32, i32),
    hole: (i32, i32, i32, i32),
) -> Option<(i32, i32, i32, i32)> {
    let (left, top, width, height) = placed;
    let cut = (
        (hole.0 - left).max(0),
        (hole.1 - top).max(0),
        (hole.2 - left).min(width),
        (hole.3 - top).min(height),
    );
    (cut.0 < cut.2 && cut.1 < cut.3).then_some(cut)
}

/// A hole (left, top, right and bottom) with its corners rounded `corner` pixels, as the
/// rows a window's shape is made of: its middle whole, and each row of its rounded top
/// and bottom alone. A pixel is in it when its centre is. A window's shape has no
/// shading, so the corner is a staircase where GPUI's are smooth.
fn rounded(hole: (i32, i32, i32, i32), corner: i32) -> Vec<(i32, i32, i32, i32)> {
    let (left, top, right, bottom) = hole;
    let corner = corner
        .min((right - left) / 2)
        .min((bottom - top) / 2)
        .max(0);
    let mut rows = vec![(left, top + corner, right, bottom - corner)];
    let round = corner as f32;
    for row in 0..corner {
        let up = round - (row as f32 + 0.5);
        let inset = (round - (round * round - up * up).sqrt() - 0.5)
            .ceil()
            .max(0.) as i32;
        rows.push((left + inset, top + row, right - inset, top + row + 1));
        rows.push((left + inset, bottom - row - 1, right - inset, bottom - row));
    }
    rows
}

/// Puts `pixels` (blue first, each colour already multiplied by how solid the pixel is,
/// rows from the top) on a see-through window as all of it, `size` big, at `at` on the
/// screen, letting what is under it through as much as each pixel is clear.
unsafe fn paint_layered(window: HWND, pixels: &[u32], size: (i32, i32), at: POINT) -> Result<()> {
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.0,
                // Rows from the top.
                biHeight: -size.1,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        std::ptr::copy_nonoverlapping(
            pixels.as_ptr(),
            bits.cast::<u32>(),
            pixels.len().min((size.0 * size.1) as usize),
        );
        let drawn = CreateCompatibleDC(None);
        let before = SelectObject(drawn, bitmap.into());
        let whole = SIZE {
            cx: size.0,
            cy: size.1,
        };
        let from = POINT::default();
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let painted = UpdateLayeredWindow(
            window,
            None,
            Some(&raw const at),
            Some(&raw const whole),
            Some(drawn),
            Some(&raw const from),
            COLORREF(0),
            Some(&raw const blend),
            ULW_ALPHA,
        );
        SelectObject(drawn, before);
        let _ = DeleteDC(drawn);
        let _ = DeleteObject(bitmap.into());
        painted
    }
}

/// A window of `parent`'s with no size yet and not shown, that the mouse passes through
/// and that paints nothing of its own: the one inside it that the engine paints in, which
/// has nothing of the clip to show until the engine has the first picture
/// (`Happened::FirstFrame`), and the crop's frame's, see-through and owned by it. The
/// viewer draws what is around and under them.
unsafe fn picture_window(
    parent: HWND,
    extended: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
) -> Result<HWND> {
    unsafe extern "system" fn handle(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // The mouse passes through to the viewer under it, which is what takes clicks.
        if message == WM_NCHITTEST {
            return LRESULT(HTTRANSPARENT as isize);
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    unsafe {
        let program = GetModuleHandleW(None)?;
        let class = w!("EchoPicture");
        // Registering a second time fails harmlessly: the class is already there.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(handle),
            hInstance: program.into(),
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            extended,
            class,
            w!(""),
            style,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(program.into()),
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use futures::channel::mpsc;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;

    use super::*;

    /// The crop's frame's window is made, listening to its owner, and painted, all of it
    /// never shown.
    #[test]
    fn the_crops_frame_is_painted_on_a_see_through_window() {
        use crate::crop::Area;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

        unsafe {
            let program = GetModuleHandleW(None).unwrap();
            // As GPUI's window is.
            let parent = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                640,
                360,
                None,
                None,
                Some(program.into()),
                None,
            )
            .unwrap();
            // As a clip is opened: the picture's window first.
            let picture = picture_window(
                parent,
                WINDOW_EX_STYLE::default(),
                WS_CHILD | WS_CLIPSIBLINGS,
            )
            .unwrap();
            let shade = Shade::open(parent).unwrap();
            let frame = Frame::of(
                Area {
                    left: 100,
                    top: 50,
                    width: 400,
                    height: 200,
                },
                (640, 360),
                1.5,
            );
            let margin = frame.margin();
            let size = (640 + 2 * margin, 360 + 2 * margin);
            let pixels = crop::shade((640, 360), frame, &[(0, 320, 640, 360)]);
            shade.at.set((20 - margin, 30 - margin));
            let at = shade.on_screen();
            assert_eq!((at.x, at.y), (20 - margin, 30 - margin));
            paint_layered(shade.window, &pixels, size, at).unwrap();
            // The owner moved, the frame's window moves with it.
            let corner = |window| {
                let mut placed = RECT::default();
                windows::Win32::UI::WindowsAndMessaging::GetWindowRect(window, &mut placed)
                    .unwrap();
                (placed.left, placed.top)
            };
            assert_eq!(corner(shade.window), (20 - margin, 30 - margin));
            SetWindowPos(
                parent,
                None,
                300,
                200,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
            assert_eq!(corner(shade.window), (320 - margin, 230 - margin));
            assert!(!IsWindowVisible(shade.window).as_bool());
            shade.close();
            let _ = DestroyWindow(picture);
            let _ = DestroyWindow(parent);
        }
    }

    #[test]
    fn a_hole_with_square_corners_is_all_of_its_box() {
        // The full screen bar's.
        assert_eq!(
            rounded((0, 1032, 1920, 1080), 0),
            vec![(0, 1032, 1920, 1080)]
        );
    }

    /// How long a clip takes to open, and where the time goes: what the player reads of
    /// its file, the engine being made, the engine saying the clip is loaded and then
    /// that its first picture is ready, which is what the player waits for before it
    /// shows the picture's window, and the engine being closed. Six times over, the
    /// first three played as soon as they are ready, as the player plays a clip, and the
    /// rest left standing still, as a clip opened again after a save is. Nothing shows,
    /// plays or is heard: `ECHO_TEST_CLIP=<silent pattern> cargo test -p echo-viewer
    /// how_long_opening_takes -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ECHO_TEST_CLIP, a silent test pattern"]
    fn how_long_opening_takes() {
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        for round in 0..6 {
            let played = round < 3;
            let since = Instant::now();
            let _ = echo_core::mp4::about(&clip);
            let _ = echo_core::mp4::streams(&clip);
            let _ = echo_core::mp4::bookmarks(&clip);
            let read = since.elapsed();
            let (events, mut happened) = mpsc::unbounded();
            let since = Instant::now();
            let video = Video::open(HWND_MESSAGE, &clip, true, 0., events).unwrap();
            let made = since.elapsed();
            let (mut loaded, mut ready, mut first) = (None, None, None);
            while first.is_none() && since.elapsed() < Duration::from_secs(10) {
                match happened.try_recv() {
                    Ok(Happened::Loaded) => loaded = Some(since.elapsed()),
                    Ok(Happened::Ready) => {
                        ready = Some(since.elapsed());
                        if played {
                            video.play();
                        }
                    }
                    Ok(Happened::FirstFrame) => first = Some(since.elapsed()),
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
            let closing = Instant::now();
            video.close();
            let closed = closing.elapsed();
            println!(
                "{}: its file read in {read:.1?}, the engine made in {made:.1?}, loaded \
                 at {loaded:.0?}, ready at {ready:.0?}, its first picture at {first:.0?}, \
                 closed in {closed:.1?}",
                if played { "played" } else { "standing still" },
            );
            // The player shows the picture when it hears of the first one.
            assert!(first.is_some(), "no first picture was reported");
            assert!(ready <= first, "{ready:?} {first:?}");
        }
    }

    /// The clip named by `ECHO_TEST_CLIP`, open at `volume` with no window on screen, and
    /// what the engine reports of it from then on.
    fn opened(volume: f64) -> (PathBuf, Video, mpsc::UnboundedReceiver<Happened>) {
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("ECHO_TEST_CLIP"));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let (events, happened) = mpsc::unbounded();
        let video = Video::open(HWND_MESSAGE, &clip, true, volume, events).unwrap();
        (clip, video, happened)
    }

    /// Everything the engine reports until `wanted`, or in the time given.
    fn reported(
        happened: &mut mpsc::UnboundedReceiver<Happened>,
        wanted: Option<Happened>,
        at_most: Duration,
    ) -> Vec<Happened> {
        let (since, mut seen) = (Instant::now(), Vec::new());
        while since.elapsed() < at_most {
            match happened.try_recv() {
                Ok(event) => {
                    seen.push(event);
                    if Some(event) == wanted {
                        break;
                    }
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        seen
    }

    /// The engine counts a clip's sound tracks in the file's order, also once a mute has
    /// moved one of them before the others (`echo_core::tracks::lead`). The tracks are told
    /// apart by their sample rates. Nothing shows, plays or is heard:
    /// `cargo test -p echo-viewer counts_tracks -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn the_engine_counts_tracks_in_the_files_order_after_a_mute() {
        use std::os::windows::process::CommandExt;

        use echo_core::mp4::{self, Muted};
        use echo_core::tracks::{self, DISCORD, MIC, PC};
        use windows::Win32::Media::MediaFoundation::MF_MT_AUDIO_SAMPLES_PER_SECOND;
        use windows::Win32::System::Variant::VT_UI4;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let rates = [48_000, 44_100, 32_000, 24_000];
        let clip = std::env::temp_dir().join("echo-engine-order.mp4");
        let mut made = std::process::Command::new(crate::compress::program().expect("ffmpeg"));
        made.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(["-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=3"]);
        for rate in rates {
            made.args(["-f", "lavfi", "-t", "3", "-i"])
                .arg(format!("anullsrc=r={rate}:cl=stereo"));
        }
        made.args(["-map", "0:v", "-map", "1:a", "-map", "2:a"])
            .args(["-map", "3:a", "-map", "4:a", "-c:v", "libx264"])
            .args(["-pix_fmt", "yuv420p", "-c:a", "aac"]);
        let made = made
            .arg(&clip)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(made.success());
        tracks::settle(&clip);
        mp4::mark_sounds(&clip, &tracks::layout(PC | MIC | DISCORD)).unwrap();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // The sample rate of each sound track, as the engine counts them.
        let counted = || -> Vec<u32> {
            let (events, mut happened) = mpsc::unbounded();
            let video = Video::open(HWND_MESSAGE, &clip, true, 0., events).unwrap();
            let seen = reported(
                &mut happened,
                Some(Happened::Ready),
                Duration::from_secs(10),
            );
            assert!(seen.contains(&Happened::Ready), "not ready: {seen:?}");
            let engine = video.engine.cast::<IMFMediaEngineEx>().unwrap();
            let sounds = video.tracks().into_iter().enumerate();
            let found = sounds
                .filter(|(_, (sound, _))| *sound)
                .map(|(track, _)| unsafe {
                    let said = engine
                        .GetStreamAttribute(track as u32, &MF_MT_AUDIO_SAMPLES_PER_SECOND)
                        .unwrap();
                    assert_eq!(said.Anonymous.Anonymous.vt, VT_UI4);
                    said.Anonymous.Anonymous.Anonymous.ulVal
                })
                .collect();
            video.close();
            found
        };
        assert_eq!(counted(), rates);
        for (muted, expected) in [
            (MIC | DISCORD, [44_100, 48_000, 32_000, 24_000]),
            (PC | MIC, [24_000, 44_100, 48_000, 32_000]),
            (0, [48_000, 24_000, 44_100, 32_000]),
        ] {
            mp4::mark_muted(&clip, Muted::from_byte(muted)).unwrap();
            assert_eq!(tracks::lead(&clip).unwrap(), tracks::Lead::First);
            let now = counted();
            println!("muted {muted:03b}: the engine counts {now:?}");
            assert_eq!(now, expected);
        }
        std::fs::remove_file(&clip).unwrap();
    }

    /// A clip of 20 minutes goes on playing, to wherever it is moved and to its end, with
    /// all that its file says of where its frames are wiped under it and then the file
    /// itself replaced: the engine reads that once, as it opens the clip, which is what
    /// lets a mute be written while the clip plays. Nothing shows and nothing is heard:
    /// `cargo test -p echo-viewer written_under_it -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn a_clip_plays_on_with_its_file_written_under_it() {
        use std::os::windows::fs::FileExt;
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let folder = std::env::temp_dir().join("echo-written-under");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("clip.mp4");
        let mut made = std::process::Command::new(crate::compress::program().expect("ffmpeg"));
        made.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(["-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=1200"])
            .args(["-f", "lavfi", "-t", "1200", "-i", "sine=f=440:r=48000"])
            .args(["-f", "lavfi", "-t", "1200", "-i", "sine=f=880:r=48000"])
            .args(["-map", "0:v", "-map", "1:a", "-map", "2:a"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "30"])
            .args(["-pix_fmt", "yuv420p", "-c:a", "aac"]);
        let done = made.arg(&clip).creation_flags(CREATE_NO_WINDOW).status();
        assert!(done.unwrap().success());
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let (events, mut happened) = mpsc::unbounded();
        let kept = sharing::keep(&clip).unwrap();
        let video = Video::open(HWND_MESSAGE, &clip, true, 0., events).unwrap();
        let seen = reported(
            &mut happened,
            Some(Happened::Ready),
            Duration::from_secs(10),
        );
        assert!(seen.contains(&Happened::Ready), "not ready: {seen:?}");

        // Where the `moov` box is, and how long.
        let bytes = std::fs::read(&clip).unwrap();
        let (mut at, mut moov) = (0, None);
        while at + 8 <= bytes.len() {
            let mut size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            if size == 1 {
                size = u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize;
            }
            if &bytes[at + 4..at + 8] == b"moov" {
                moov = Some((at, size));
            }
            at += size;
        }
        let (at, size) = moov.unwrap();
        println!(
            "{} bytes, of which {size} say where its frames are",
            bytes.len()
        );
        let written = std::fs::File::options().write(true).open(&clip).unwrap();
        let mut wiped = 8;
        while wiped < size {
            let part = (size - wiped).min(1 << 20);
            wiped += written
                .seek_write(&vec![0; part], (at + wiped) as u64)
                .unwrap();
        }
        drop(written);

        let mut to = |video: &Video, seconds: f64| {
            video.seek(seconds);
            let seen = reported(
                &mut happened,
                Some(Happened::Sought),
                Duration::from_secs(5),
            );
            assert!(seen.contains(&Happened::Sought), "{seconds}: {seen:?}");
            std::thread::sleep(Duration::from_millis(700));
            let now = video.position();
            println!("moved to {seconds}, {now:.2} after 0.7 s of play");
            assert!(now > seconds + 0.2 && now < seconds + 2., "{now}");
        };
        video.play();
        for seconds in [900., 60., 1100., 400.] {
            to(&video, seconds);
        }
        video.play_sound_track(1);
        to(&video, 700.);
        video.play_sound_track(0);

        // Kept, it can be neither deleted nor replaced; let go of, it is replaced.
        assert!(std::fs::remove_file(&clip).is_err());
        let other = folder.join("other.mp4");
        std::fs::write(&other, b"not a clip").unwrap();
        assert!(std::fs::rename(&other, &clip).is_err());
        drop(kept);
        std::fs::rename(&other, &clip).unwrap();
        assert_eq!(std::fs::read(&clip).unwrap(), b"not a clip");
        for seconds in [200., 1000., 10.] {
            to(&video, seconds);
        }
        // ⚠️ With more than one sound track the engine, however it is given the clip, runs
        // on past the end and says nothing of it. The player stops it there itself.
        video.seek(1198.);
        let seen = reported(&mut happened, None, Duration::from_secs(3));
        assert!(!seen.contains(&Happened::Failed));
        assert!(video.position() > 1199.9, "{}", video.position());
        video.close();
        // Nothing holds it once the clip is closed.
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_hole_is_cut_where_it_lies_over_the_picture() {
        // The picture at 100, 50 in the window, 800 wide and 450 high.
        let placed = (100, 50, 800, 450);
        // Wholly inside it.
        assert_eq!(
            hole_in(placed, (300, 100, 500, 200)),
            Some((200, 50, 400, 150))
        );
        // Hanging over its top right corner: only what lies on the picture.
        assert_eq!(
            hole_in(placed, (700, 20, 950, 130)),
            Some((600, 0, 800, 80))
        );
        // Beside it, above it, or touching its edge: nothing to cut.
        assert_eq!(hole_in(placed, (910, 100, 990, 200)), None);
        assert_eq!(hole_in(placed, (300, 0, 500, 50)), None);
        // A picture not yet placed has no size.
        assert_eq!(hole_in((0, 0, 0, 0), (300, 100, 500, 200)), None);
    }

    #[test]
    fn a_hole_has_round_corners() {
        // Square corners: the hole whole.
        assert_eq!(rounded((10, 20, 110, 70), 0), vec![(10, 20, 110, 70)]);
        // Corners of 8: the middle whole, then the rounded rows in pairs, top and bottom.
        let rows = rounded((10, 20, 110, 70), 8);
        assert_eq!(rows[0], (10, 28, 110, 62));
        assert_eq!(rows.len(), 1 + 2 * 8);
        // Every row of the hole once, and none outside it.
        let mut tops: Vec<_> = rows.iter().flat_map(|row| row.1..row.3).collect();
        tops.sort_unstable();
        assert_eq!(tops, (20..70).collect::<Vec<_>>());
        let insets: Vec<_> = rows[1..].chunks(2).map(|pair| pair[0].0 - 10).collect();
        // The top and bottom alike, each row the same in from both sides.
        for pair in rows[1..].chunks(2) {
            assert_eq!((pair[0].0, pair[0].2), (pair[1].0, pair[1].2));
            assert_eq!(pair[0].0 - 10, 110 - pair[0].2);
        }
        // Farthest in at the edge, and none in at the row next to the middle.
        assert_eq!(insets, vec![5, 3, 2, 1, 1, 0, 0, 0]);
        // A corner rounder than half the hole is half of it.
        assert_eq!(rounded((0, 0, 20, 10), 100)[0], (0, 5, 20, 5));
    }

    /// Changes which sound track plays while a clip plays, and prints what the engine
    /// does about it: where play is, what it reports and which tracks are on.
    /// `ECHO_TEST_CLIP=<silent clip with three, four or seven sound tracks> cargo test -p echo-viewer
    /// changing_the_sound_track -- --ignored --nocapture`. Nothing shows and nothing is
    /// heard: the picture's window hangs off no window on screen, and the engine is muted.
    #[test]
    #[ignore = "needs a silent clip named by ECHO_TEST_CLIP"]
    fn changing_the_sound_track_leaves_play_where_it_was() {
        let (clip, video, mut happened) = opened(1.);
        let mut wait = |wanted, at_most| reported(&mut happened, wanted, at_most);
        let sound_on = |video: &Video| -> Vec<bool> {
            let sound = video.tracks().into_iter().filter(|(sound, _)| *sound);
            sound.map(|(_, on)| on).collect()
        };

        let loading = wait(Some(Happened::Ready), Duration::from_secs(10));
        assert!(loading.contains(&Happened::Ready), "not ready: {loading:?}");
        println!("as loaded: {:?}", sound_on(&video));
        // Three sound tracks, or four or seven with Discord's: only `track` of them on.
        let sounds = sound_on(&video).len();
        assert!(sounds >= 3, "{sounds} sound tracks");
        let only = |track: usize| (0..sounds).map(|n| n == track).collect::<Vec<_>>();
        // Where the player changes tracks below, a clip of four is given several at once,
        // as a mute makes it play the sounds left together; others one.
        let set = |track: usize| -> Vec<usize> {
            match (sounds, track) {
                (4, 0) => vec![1, 2],
                (4, 2) => vec![1, 2, 3],
                (4, 3) => vec![2, 3],
                _ => vec![track],
            }
        };
        let on = |tracks: &[usize]| (0..sounds).map(|n| tracks.contains(&n)).collect::<Vec<_>>();
        // Whether the clip's file can be written to while it is open here, as a mute
        // being remembered needs.
        let written = std::fs::OpenOptions::new().write(true).open(&clip);
        println!("opened to write while playing: {:?}", written.map(|_| ()));
        video.play_sound_tracks(&set(0));
        assert_eq!(sound_on(&video), on(&set(0)));
        // Whether the first move after the change made on loading is kept.
        video.seek(2.0);
        let reported = wait(Some(Happened::Sought), Duration::from_secs(2));
        println!(
            "loaded, changed, moved to 2.0 s: at {:.3} s; reported {reported:?}",
            video.position()
        );
        video.play();
        wait(None, Duration::from_secs(1));
        // What 1.5 s of play left alone moves by, to hold the changes against.
        let before = video.position();
        wait(None, Duration::from_millis(1500));
        println!("left alone: {:.3} s", video.position() - before);

        for track in (1..sounds).chain([0]) {
            let before = video.position();
            let asked = Instant::now();
            video.play_sound_track(track);
            let took = asked.elapsed();
            let just_after = video.position();
            let reported = wait(None, Duration::from_millis(1500));
            let after = video.position();
            println!(
                "track {track}: asked at {before:.3} s, took {took:?}, then {just_after:.3} s, \
                 {after:.3} s after 1.5 s more; reported {reported:?}; on {:?}",
                sound_on(&video)
            );
            assert_eq!(sound_on(&video), only(track));
            // Still playing from where it was, neither started again nor stood still.
            assert!(after - before > 1.0 && after - before < 2.0);
            assert!(!reported.contains(&Happened::Loaded));
            assert!(!reported.contains(&Happened::Failed));
        }

        let settle = Duration::from_millis(500);
        let a_while = Duration::from_millis(1500);
        let length = video.length().unwrap();

        // Playing, a move made straight after a change is kept.
        video.play_sound_track(1);
        video.seek(8.0);
        wait(None, a_while);
        let at = video.position();
        println!("playing, changed, moved to 8.0 s: at {at:.3} s after 1.5 s");
        assert!(at > 9.0 && at < 9.7);

        // What the player does with a change made while the clip stands still: nothing
        // until it plays again, and then the change. Play starts where it was sent, and a
        // move made after it, paused, is kept.
        video.pause();
        wait(None, settle);
        video.seek(3.0);
        video.play();
        let reported = wait(Some(Happened::Playing), Duration::from_secs(2));
        assert!(reported.contains(&Happened::Playing), "{reported:?}");
        video.play_sound_tracks(&set(2));
        wait(None, a_while);
        let at = video.position();
        println!("paused, moved to 3.0 s, played, then changed: at {at:.3} s after 1.5 s");
        assert_eq!(sound_on(&video), on(&set(2)));
        assert!(at > 4.0 && at < 4.8);
        video.pause();
        wait(None, settle);
        video.seek(6.0);
        wait(None, settle);
        let at = video.position();
        println!("then paused and moved to 6.0 s: at {at:.3} s");
        assert!((at - 6.0).abs() < 0.1);

        // The same after the clip has played out.
        video.seek(length - 1.0);
        video.play();
        let reported = wait(Some(Happened::Ended), Duration::from_secs(5));
        assert!(reported.contains(&Happened::Ended), "{reported:?}");
        wait(None, settle);
        video.seek(1.0);
        video.play();
        let reported = wait(Some(Happened::Playing), Duration::from_secs(2));
        assert!(reported.contains(&Happened::Playing), "{reported:?}");
        video.play_sound_tracks(&set(3));
        wait(None, a_while);
        let at = video.position();
        println!("played out, moved to 1.0 s, played, then changed: at {at:.3} s after 1.5 s");
        assert_eq!(sound_on(&video), on(&set(3)));
        assert!(at > 2.0 && at < 2.8);

        // A pause and a move made straight after a change, before it has settled, as
        // play reaching the end handle does.
        video.seek(2.0);
        video.play();
        wait(None, a_while);
        video.play_sound_tracks(&set(0));
        video.pause();
        video.seek(7.0);
        wait(None, settle);
        let at = video.position();
        println!("playing, changed, paused and moved to 7.0 s at once: at {at:.3} s");
        assert!((at - 7.0).abs() < 0.1);
        video.seek(5.0);
        video.play();
        wait(None, a_while);
        let at = video.position();
        println!("then moved to 5.0 s and played: at {at:.3} s after 1.5 s");
        assert!(at > 6.0 && at < 6.8);

        // ⚠️ Why the player waits: a change made while the clip stands still moves
        // nothing, but the engine then drops moves asked of it. It answers, and stays.
        video.pause();
        wait(None, settle);
        let before = video.position();
        video.play_sound_track(1);
        let reported = wait(None, settle);
        let after = video.position();
        println!("paused: {before:.3} s, then {after:.3} s; reported {reported:?}");
        assert_eq!(sound_on(&video), only(1));
        assert!((after - before).abs() < 0.05);
        assert!(!reported.contains(&Happened::Loaded));
        video.seek(8.0);
        let reported = wait(Some(Happened::Sought), Duration::from_secs(2));
        println!(
            "paused, changed, moved to 8.0 s: at {:.3} s; reported {reported:?}",
            video.position()
        );
        video.close();
    }

    /// How long a change of sound track holds a playing clip up: the longest that play
    /// stood still after each change, the longest that no new frame was drawn, and how far
    /// play fell behind the clock. `ECHO_TEST_CLIP=<silent clip with three, four or seven
    /// sound tracks, 25 s or more; four are switched on several at once> cargo test -p echo-viewer holds_play_up -- --ignored
    /// --nocapture`. Nothing shows and nothing is heard. `ECHO_TEST_NOT_REAL_TIME` in the
    /// environment takes the engine out of its real-time mode first, for what the mode
    /// saves, and `ECHO_TEST_NOT_MUTED` plays the clip's sound as the player does, which
    /// is for a clip of silence only. ⚠️ The engine starts its count of frames again at a change and posts it a
    /// few frames at a time, so four or five fewer drawn after a change is the count.
    #[test]
    #[ignore = "needs a silent clip named by ECHO_TEST_CLIP"]
    fn a_change_of_sound_track_holds_play_up() {
        use windows::Win32::Media::MediaFoundation::{
            MF_MEDIA_ENGINE_STATISTIC_FRAMES_DROPPED, MF_MEDIA_ENGINE_STATISTIC_FRAMES_RENDERED,
        };
        use windows::Win32::System::Variant::{VT_I4, VT_UI4};

        let (_, video, mut happened) = opened(1.);
        let mut wait = |wanted, at_most| reported(&mut happened, wanted, at_most);
        let engine = video.engine.cast::<IMFMediaEngineEx>().unwrap();
        // A count the engine keeps, or nothing where it keeps none of this kind.
        let count = |which| unsafe {
            let mut held = engine.GetStatistics(which).ok()?;
            let inner = &held.Anonymous.Anonymous;
            let count = (inner.vt == VT_UI4 || inner.vt == VT_I4).then(|| inner.Anonymous.ulVal);
            let _ = PropVariantClear(&mut held);
            count
        };
        let drawn = || count(MF_MEDIA_ENGINE_STATISTIC_FRAMES_RENDERED);
        let dropped = || count(MF_MEDIA_ENGINE_STATISTIC_FRAMES_DROPPED);

        if std::env::var_os("ECHO_TEST_NOT_REAL_TIME").is_some() {
            println!("real-time mode off: {:?}", unsafe {
                engine.SetRealTimeMode(false)
            });
        }
        println!("real-time mode: {:?}", unsafe {
            engine.GetRealTimeMode().map(|on| on.as_bool())
        });
        let loading = wait(Some(Happened::Ready), Duration::from_secs(10));
        assert!(loading.contains(&Happened::Ready), "not ready: {loading:?}");
        let sounds = video.tracks().iter().filter(|(sound, _)| *sound).count();
        video.play_sound_track(0);
        // As the player has it. ⚠️ Only ever on a clip of silence.
        if std::env::var_os("ECHO_TEST_NOT_MUTED").is_some() {
            video.mute(false);
        }
        video.play();
        wait(None, Duration::from_secs(2));
        println!(
            "frames drawn so far: {:?}, dropped {:?}",
            drawn(),
            dropped()
        );

        // Play watched every few milliseconds for two seconds: the longest it stood
        // still, the longest no frame was drawn, and what of the two seconds it covered.
        let watch = |change: Option<&[usize]>| {
            let (began, from) = (Instant::now(), video.position());
            let (frames, lost) = (drawn(), dropped());
            if let Some(tracks) = change {
                video.play_sound_tracks(tracks);
            }
            let (mut at, mut moved) = (from, Instant::now());
            let (mut frame, mut framed) = (frames, Instant::now());
            let (mut stood, mut blank, mut back) = (Duration::ZERO, Duration::ZERO, 0f64);
            let mut frames_drawn = 0;
            while began.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(4));
                let now = video.position();
                if now != at {
                    stood = stood.max(moved.elapsed());
                    back = back.max(at - now);
                    (at, moved) = (now, Instant::now());
                }
                // The engine starts its count again at a change: only a count gone up
                // is a frame drawn.
                let seen = drawn();
                if seen > frame {
                    blank = blank.max(framed.elapsed());
                    frames_drawn += seen.unwrap_or(0) - frame.unwrap_or(0);
                    framed = Instant::now();
                }
                frame = seen;
            }
            println!(
                "{}: stood still {:.0} ms, no frame for {:.0} ms, went back {:.0} ms, {:.3} s \
                 of play in {:.3} s; drew {frames_drawn}, dropped {:?}",
                change.map_or("left alone".to_owned(), |tracks| format!(
                    "tracks {tracks:?}"
                )),
                stood.max(moved.elapsed()).as_secs_f64() * 1000.,
                blank.max(framed.elapsed()).as_secs_f64() * 1000.,
                back * 1000.,
                video.position() - from,
                began.elapsed().as_secs_f64(),
                dropped()
                    .zip(lost)
                    .map(|(now, then)| i64::from(now) - i64::from(then)),
            );
        };
        watch(None);
        // Four tracks are the mix and each sound alone, which play together; three and
        // seven hold every choice ready made, one at a time.
        let changes: Vec<Vec<usize>> = if sounds == 4 {
            vec![
                vec![1, 2],
                vec![1, 2, 3],
                vec![0],
                vec![2, 3],
                vec![3],
                vec![0],
            ]
        } else {
            (1..sounds)
                .chain([0])
                .take(6)
                .map(|track| vec![track])
                .collect()
        };
        for tracks in &changes {
            watch(Some(tracks));
        }
        watch(None);
        video.close();
    }

    /// Switches on more than one sound track at once and records what this test plays, to
    /// tell whether the engine mixes them. The clip's sound tracks are a tone each, of
    /// 300, 440, 1000 and 2500 Hz: `ffmpeg -f lavfi -i testsrc2=s=320x180:r=30:d=20 -f lavfi
    /// -i sine=f=300:d=20 -f lavfi -i sine=f=440:d=20 -f lavfi -i sine=f=1000:d=20 -f lavfi
    /// -i sine=f=2500:d=20 -map 0:v -map 1:a -map 2:a -map 3:a -map 4:a -c:v libx264
    /// -pix_fmt yuv420p -c:a aac -ac 2 four-tones.mp4`, then `ECHO_TEST_CLIP=four-tones.mp4
    /// cargo test -p echo-viewer play_together -- --ignored --nocapture`. Nothing is heard:
    /// the engine is muted throughout, and what is recorded is this test's own sound.
    /// Muted, the engine's sound session is active and the recording runs its full length,
    /// every sample of it nothing: Windows records the sound after the mute.
    /// ⚠️ `ECHO_TEST_NOT_MUTED` plays the tones on the speakers instead, at
    /// `ECHO_TEST_VOLUME` (from 0 to 1, 1 otherwise).
    #[test]
    #[ignore = "needs a clip of one tone a sound track named by ECHO_TEST_CLIP"]
    fn sound_tracks_play_together() {
        use std::sync::Mutex;
        use std::sync::mpsc as sync;

        use windows::Win32::Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
            AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
            IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
            IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
        };
        use windows::Win32::Media::Audio::{
            IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
            eConsole, eRender,
        };
        use windows::Win32::System::Com::CLSCTX_ALL;
        use windows_core::Ref;

        const RATE: usize = 48_000;
        const TONES: [f32; 4] = [300., 440., 1000., 2500.];

        #[implement(IActivateAudioInterfaceCompletionHandler)]
        struct Ready(Mutex<sync::Sender<()>>);
        impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
            fn ActivateCompleted(
                &self,
                _: Ref<IActivateAudioInterfaceAsyncOperation>,
            ) -> Result<()> {
                let _ = self.0.lock().unwrap().send(());
                Ok(())
            }
        }
        #[repr(C)]
        struct Block {
            kind: u16,
            reserved: [u16; 3],
            bytes: u32,
            data: *const std::ffi::c_void,
        }

        let volume = std::env::var("ECHO_TEST_VOLUME")
            .ok()
            .and_then(|volume| volume.parse().ok())
            .unwrap_or(1.);
        let (_, video, mut happened) = opened(volume);
        let mut wait = |wanted, at_most| reported(&mut happened, wanted, at_most);
        let loading = wait(Some(Happened::Ready), Duration::from_secs(10));
        assert!(loading.contains(&Happened::Ready), "not ready: {loading:?}");
        assert!(unsafe { video.engine.GetMuted() }.as_bool(), "not muted");
        let engine = video.engine.cast::<IMFMediaEngineEx>().unwrap();
        let sounds: Vec<u32> = (0u32..)
            .zip(video.tracks())
            .filter(|(_, (sound, _))| *sound)
            .map(|(track, _)| track)
            .collect();
        assert_eq!(sounds.len(), TONES.len(), "sound tracks");

        // What this test plays, as Windows mixes it, 48 kHz stereo in floats, so that a
        // tone played very quietly is still more than a step or two of the samples.
        let capture = unsafe {
            let wanted = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: std::process::id(),
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            };
            let block = Block {
                kind: 65, // VT_BLOB
                reserved: [0; 3],
                bytes: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                data: (&raw const wanted).cast(),
            };
            let (ready, readied) = sync::channel();
            let handler: IActivateAudioInterfaceCompletionHandler = Ready(Mutex::new(ready)).into();
            let asked = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some((&raw const block).cast()),
                &handler,
            )
            .unwrap();
            readied.recv_timeout(Duration::from_secs(3)).unwrap();
            let (mut outcome, mut made) = (windows::core::HRESULT(0), None);
            asked.GetActivateResult(&mut outcome, &mut made).unwrap();
            outcome.ok().unwrap();
            let client: IAudioClient = made.unwrap().cast().unwrap();
            let format = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: 2,
                nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: RATE as u32 * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    5_000_000,
                    0,
                    &format,
                    None,
                )
                .unwrap();
            let capture: IAudioCaptureClient = client.GetService().unwrap();
            client.Start().unwrap();
            (client, capture)
        };
        // The left channel of everything recorded since last asked.
        let take = || -> Vec<f32> {
            let mut left = Vec::new();
            unsafe {
                while capture.1.GetNextPacketSize().unwrap_or(0) > 0 {
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                    if capture
                        .1
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                        .is_err()
                    {
                        break;
                    }
                    let samples =
                        std::slice::from_raw_parts(data as *const f32, frames as usize * 2);
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        left.extend(std::iter::repeat_n(0., frames as usize));
                    } else {
                        left.extend(samples.chunks(2).map(|pair| pair[0]));
                    }
                    let _ = capture.1.ReleaseBuffer(frames);
                }
            }
            left
        };
        // How strong one tone is in what was recorded, as a sine's height (Goertzel).
        let height = |left: &[f32], tone: f32| {
            let step = 2. * (std::f32::consts::TAU * tone / RATE as f32).cos();
            let (mut a, mut b) = (0f32, 0f32);
            for x in left {
                (a, b) = (x + step * a - b, a);
            }
            let power = a * a + b * b - step * a * b;
            2. * power.max(0.).sqrt() / left.len().max(1) as f32
        };
        let switch_on = |on: &[usize]| unsafe {
            for (n, track) in sounds.iter().enumerate() {
                let _ = engine.SetStreamSelection(*track, on.contains(&n));
            }
            let _ = engine.ApplyStreamSelections();
        };

        switch_on(&[0]);
        if std::env::var_os("ECHO_TEST_NOT_MUTED").is_some() {
            video.mute(false);
        }
        video.play();
        wait(Some(Happened::Playing), Duration::from_secs(3));
        for on in [&[0][..], &[1], &[1, 2], &[1, 2, 3], &[0, 1, 2, 3], &[2]] {
            switch_on(on);
            // Past the change, then a second and a half of it, read as it comes: the
            // stream holds half a second.
            std::thread::sleep(Duration::from_millis(400));
            take();
            let (began, from) = (Instant::now(), video.position());
            let mut left = Vec::new();
            while began.elapsed() < Duration::from_millis(1500) {
                std::thread::sleep(Duration::from_millis(20));
                left.extend(take());
            }
            let played = video.position() - from;
            // Whether this test plays anything at all, as Windows' sound settings see it:
            // the state of each of its sessions on the default playback device.
            let sessions: Vec<i32> = unsafe {
                (|| -> Result<Vec<i32>> {
                    let devices: IMMDeviceEnumerator =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                    let speakers = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
                    let manager: IAudioSessionManager2 = speakers.Activate(CLSCTX_ALL, None)?;
                    let all = manager.GetSessionEnumerator()?;
                    let mut ours = Vec::new();
                    for n in 0..all.GetCount()? {
                        let session: IAudioSessionControl2 = all.GetSession(n)?.cast()?;
                        if session.GetProcessId().ok() == Some(std::process::id()) {
                            ours.push(session.GetState()?.0);
                        }
                    }
                    Ok(ours)
                })()
                .unwrap_or_default()
            };
            let reported: Vec<bool> = video
                .tracks()
                .into_iter()
                .filter(|(sound, _)| *sound)
                .map(|(_, on)| on)
                .collect();
            let level = (left.iter().map(|x| x * x).sum::<f32>() / left.len().max(1) as f32).sqrt();
            let heights: Vec<String> = TONES
                .iter()
                .map(|tone| format!("{tone} Hz {:.2e}", height(&left, *tone)))
                .collect();
            println!(
                "asked {on:?}, engine says on {reported:?}, {:.2} s played, sessions \
                 {sessions:?} (1 active), {} samples of {}, level {level:.2e}: {}",
                played,
                left.len(),
                (began.elapsed().as_secs_f64() * RATE as f64) as usize,
                heights.join(", ")
            );
        }
        unsafe {
            let _ = capture.0.Stop();
        }
        video.close();
    }

    /// Changes how loud a clip plays and prints what the engine does about it: whether
    /// the level given with the clip is the one it loads with, whether a change of sound
    /// track leaves it alone, and whether a move made after a change is kept, playing
    /// and standing still. `ECHO_TEST_CLIP=<silent clip with three sound tracks> cargo
    /// test -p echo-viewer changing_the_volume -- --ignored --nocapture`. Nothing shows
    /// and nothing is heard: the engine is muted throughout, and the clip is silent.
    #[test]
    #[ignore = "needs a silent clip named by ECHO_TEST_CLIP"]
    fn changing_the_volume_moves_nothing_and_outlasts_a_change_of_track() {
        let (_, video, mut happened) = opened(0.25);
        let mut wait = |wanted, at_most| reported(&mut happened, wanted, at_most);
        let level = |video: &Video| unsafe { video.engine.GetVolume() };
        let muted = |video: &Video| unsafe { video.engine.GetMuted().as_bool() };
        let settle = Duration::from_millis(500);
        let a_while = Duration::from_millis(1500);

        let loading = wait(Some(Happened::Ready), Duration::from_secs(10));
        assert!(loading.contains(&Happened::Ready), "not ready: {loading:?}");
        println!("given 0.25 with the clip: loaded at {}", level(&video));
        assert_eq!(level(&video), 0.25);
        video.play_sound_track(0);
        println!("after the first track is picked: {}", level(&video));
        assert_eq!(level(&video), 0.25);

        // Standing still, before the clip has played: a change, then a move.
        video.volume(0.5);
        video.seek(2.0);
        let reported = wait(Some(Happened::Sought), Duration::from_secs(2));
        let at = video.position();
        println!("not played yet, set to 0.5, moved to 2.0 s: at {at:.3} s; {reported:?}");
        assert_eq!(level(&video), 0.5);
        assert!((at - 2.0).abs() < 0.1);

        // Playing: a change leaves play where it was, and reports nothing of it.
        video.play();
        wait(None, Duration::from_secs(1));
        let before = video.position();
        video.volume(0.8);
        let reported = wait(None, a_while);
        let after = video.position();
        println!(
            "playing, set to 0.8: {:.3} s in 1.5 s; {reported:?}",
            after - before
        );
        assert_eq!(level(&video), 0.8);
        assert!(after - before > 1.0 && after - before < 2.0);
        assert!(!reported.contains(&Happened::Loaded));
        assert!(!reported.contains(&Happened::Failed));

        // A change of sound track leaves the level, and the mute, as they were.
        for track in [1, 2, 0] {
            video.play_sound_track(track);
            wait(None, settle);
            println!(
                "track {track}: level {}, muted {}",
                level(&video),
                muted(&video)
            );
            assert_eq!(level(&video), 0.8);
            assert!(muted(&video));
        }

        // Many changes one after another, as a drag makes them, then a move.
        for step in 0..=20 {
            video.volume(f64::from(step) / 20.);
        }
        video.seek(6.0);
        wait(None, a_while);
        let at = video.position();
        println!("playing, dragged to 1.0, moved to 6.0 s: at {at:.3} s after 1.5 s");
        assert_eq!(level(&video), 1.);
        assert!(at > 7.0 && at < 7.8);

        // ⚠️ What a change of track does not allow: standing still, a change and then a
        // move. The move has to land.
        video.pause();
        wait(None, settle);
        let before = video.position();
        video.volume(0.);
        video.volume(0.3);
        let reported = wait(None, settle);
        let after = video.position();
        println!("paused, set to 0 and to 0.3: {before:.3} s, then {after:.3} s; {reported:?}");
        assert!((after - before).abs() < 0.05);
        video.seek(8.0);
        let reported = wait(Some(Happened::Sought), Duration::from_secs(2));
        wait(None, settle);
        let at = video.position();
        println!("paused, changed, moved to 8.0 s: at {at:.3} s; {reported:?}");
        assert_eq!(level(&video), 0.3);
        assert!((at - 8.0).abs() < 0.1);
        video.seek(3.0);
        video.play();
        wait(None, a_while);
        let at = video.position();
        println!("then moved to 3.0 s and played: at {at:.3} s after 1.5 s");
        assert!(at > 4.0 && at < 4.8);
        video.close();
    }

    /// Whether the engine takes a part of the frame to show, as a zoom asks, standing still
    /// and playing. What it then paints is not checked: `ECHO_TEST_CLIP=<silent clip>
    /// cargo test -p echo-viewer takes_a_part -- --ignored --nocapture`. Nothing shows and
    /// nothing is heard.
    #[test]
    #[ignore = "needs a silent clip named by ECHO_TEST_CLIP"]
    fn the_engine_takes_a_part_of_the_frame_to_show() {
        let (_, video, mut happened) = opened(1.);
        let mut wait = |wanted, at_most| reported(&mut happened, wanted, at_most);
        let loading = wait(Some(Happened::Ready), Duration::from_secs(10));
        assert!(loading.contains(&Happened::Ready), "not ready: {loading:?}");
        video.place(0, 0, 640, 360);
        for part in [
            (0.25, 0.25, 0.75, 0.75),
            (0., 0., 0.4, 0.4),
            (0., 0., 1., 1.),
        ] {
            video.part.set(Some(part));
            let answer = video.update_stream();
            println!("standing still, {part:?}: {answer:?}");
            assert!(answer.is_ok());
        }
        video.play();
        wait(None, Duration::from_millis(500));
        video.part.set(Some((0.1, 0.2, 0.6, 0.7)));
        let answer = video.update_stream();
        println!("playing, {:?}: {answer:?}", video.part.get());
        assert!(answer.is_ok());
        let reported = wait(None, Duration::from_millis(500));
        assert!(!reported.contains(&Happened::Failed), "{reported:?}");
        video.close();
    }

    /// Moves play while a clip plays the way the player does it: a pause, the move, and
    /// play again at once, without waiting for the engine to answer any of them.
    /// `ECHO_TEST_CLIP=<silent clip of ten seconds or more> cargo test -p echo-viewer
    /// moving_play -- --ignored --nocapture`. Nothing shows and nothing is heard.
    #[test]
    #[ignore = "needs a silent clip named by ECHO_TEST_CLIP"]
    fn moving_play_while_it_plays_leaves_it_playing() {
        let (_, video, mut happened) = opened(1.);
        let mut wait = |wanted, at_most| reported(&mut happened, wanted, at_most);
        // Whether the engine's last word on it is that the clip plays: the player shows
        // and follows play by that.
        let left_playing = |reported: &[Happened]| {
            let last = reported
                .iter()
                .rev()
                .find(|event| matches!(event, Happened::Playing | Happened::Paused));
            last == Some(&Happened::Playing)
        };
        let a_while = Duration::from_millis(1500);

        let loading = wait(Some(Happened::Ready), Duration::from_secs(10));
        assert!(loading.contains(&Happened::Ready), "not ready: {loading:?}");
        video.play();
        wait(None, Duration::from_secs(1));

        // A press and a release with nothing between them.
        video.pause();
        video.seek(6.0);
        video.play();
        let reported = wait(None, a_while);
        let at = video.position();
        println!("paused, moved to 6.0 s and played at once: at {at:.3} s; {reported:?}");
        assert!(left_playing(&reported), "{reported:?}");
        assert!(at > 7.0 && at < 7.8);

        // A drag: held a moment, one move still in flight when the next is wanted, which
        // then goes out after play has been asked for.
        video.pause();
        video.seek(2.0);
        wait(None, Duration::from_millis(100));
        video.seek(4.0);
        video.play();
        video.seek(3.0);
        let reported = wait(None, a_while);
        let at = video.position();
        println!("paused, dragged to 3.0 s and played: at {at:.3} s; {reported:?}");
        assert!(left_playing(&reported), "{reported:?}");
        assert!(at > 4.0 && at < 4.8);
        video.close();
    }
}
