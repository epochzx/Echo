//! Hears the hotkeys (clip, and record) while a game has the keyboard. It registers for raw keyboard input
//! on a hidden window, which Windows delivers to it alongside the foreground app: the key
//! still reaches the game and any other program listening for it, and nothing is hooked.

use std::sync::Mutex;

use replay_core::hotkey::{Hotkey, Tracker};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::SetEvent;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIM_TYPEKEYBOARD, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_INPUT, WNDCLASSW,
};
use windows::core::{Result, w};

/// Set on a key-up event; clear on key-down.
const KEY_UP: u16 = 1;
/// The code Windows gives for parts of a multi-byte key sequence that are not keys.
const NOT_A_KEY: u16 = 0xFF;

/// One hotkey listened for.
struct Listener {
    /// `None` while the hotkey is not listened for.
    tracker: Option<Tracker>,
    /// The event to set when the hotkey is pressed, as a raw handle.
    event: isize,
}

/// The window procedure has no other way to reach its state.
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// Starts listening on the calling thread, which must then run a message loop. Each
/// event is set each time the hotkey given with it is pressed; an event given no hotkey
/// is never set.
pub fn listen(hotkeys: &[(Option<Hotkey>, HANDLE)]) -> Result<()> {
    *LISTENERS.lock().unwrap() = hotkeys
        .iter()
        .map(|(hotkey, event)| Listener {
            tracker: hotkey.map(Tracker::new),
            event: event.0 as isize,
        })
        .collect();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("ReplayRecorderInput");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        });
        // A message-only window: never shown, never in the taskbar or Alt+Tab.
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Replay"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )?;
        // Usage page 1, usage 6 is the keyboard. INPUTSINK delivers while unfocused.
        RegisterRawInputDevices(
            &[RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 6,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: window,
            }],
            size_of::<RAWINPUTDEVICE>() as u32,
        )
    }
}

/// Listens for different hotkeys from now on: one for each event `listen` was given, in
/// that order.
pub fn rebind(hotkeys: &[Option<Hotkey>]) {
    for (listener, hotkey) in LISTENERS.lock().unwrap().iter_mut().zip(hotkeys) {
        listener.tracker = hotkey.map(Tracker::new);
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_INPUT {
        key_event(HRAWINPUT(lparam.0 as _));
    }
    // Windows frees the raw input data in its default handling.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn key_event(input: HRAWINPUT) {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let copied = unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            Some(&mut raw as *mut RAWINPUT as *mut _),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if copied == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
        return;
    }
    let keyboard = unsafe { raw.data.keyboard };
    if keyboard.VKey == NOT_A_KEY {
        return;
    }
    let pressed = keyboard.Flags & KEY_UP == 0;
    // Every tracker is told of every key: each keeps its own count of what is held.
    for listener in LISTENERS.lock().unwrap().iter_mut() {
        if let Some(tracker) = &mut listener.tracker
            && tracker.key(keyboard.VKey, pressed)
        {
            let _ = unsafe { SetEvent(HANDLE(listener.event as _)) };
        }
    }
}
