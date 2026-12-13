//! Hears the hotkeys (clip, and record) while a game has the keyboard. It registers for raw keyboard input
//! on a hidden window, which Windows delivers to it alongside the foreground app: the key
//! still reaches the game and any other program listening for it, and nothing is hooked.
//!
//! A hotkey on a mouse button (`Mouse4`) is heard the same way, from raw mouse input. That
//! comes for every movement of the mouse too, so the mouse is registered only while one
//! of the hotkeys is on one of its buttons (`set_mouse`).
//!
//! A hotkey that is held (`F7 (Hold)`) is heard by a timer on the same window, started as
//! its keys go down and stopped as they are let go: a key that is down sends nothing
//! dependable in between, as its repeating stops when another key is pressed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Instant;

use echo_core::hotkey::{Hotkey, MOUSE_BUTTONS, Tracker};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::SetEvent;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, HWND_MESSAGE, KillTimer, RegisterClassW, SetTimer,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_TIMER, WNDCLASSW,
};
use windows::core::{Result, w};

/// Set on a key-up event; clear on key-down.
const KEY_UP: u16 = 1;
/// The code Windows gives for parts of a multi-byte key sequence that are not keys.
const NOT_A_KEY: u16 = 0xFF;

/// What a raw mouse report says of each button a hotkey can be on: its flag going down
/// and its flag coming up, in `MOUSE_BUTTONS`' order (middle, back, forward).
const MOUSE_FLAGS: [(u16, u16); 3] = [(0x10, 0x20), (0x40, 0x80), (0x100, 0x200)];

/// Whether the mouse is registered for, which it is only while a hotkey is on it.
static MOUSE: AtomicBool = AtomicBool::new(false);

/// One hotkey listened for.
struct Listener {
    /// `None` while the hotkey is not listened for.
    tracker: Option<Tracker>,
    /// The event to set when the hotkey is pressed, or has been held, as a raw handle.
    event: isize,
}

impl Listener {
    /// When the hotkey's keys, being held, will have been down long enough.
    fn due(&self) -> Option<Instant> {
        self.tracker.as_ref().and_then(Tracker::due)
    }
}

/// The window procedure has no other way to reach its state.
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// The hidden window, which the timers of hotkeys that are held belong to.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// A hotkey to listen for, and whether, pressed, it acts only as its key comes up: its
/// keys are then another hotkey's too, which is held (`Hotkey::waits_for`).
pub type Heard = (Hotkey, bool);

/// Starts listening on the calling thread, which must then run a message loop. Each
/// event is set each time the hotkey given with it is pressed, or for one that is held,
/// each time it has been held long enough; an event given no hotkey is never set.
pub fn listen(hotkeys: &[(Option<Heard>, HANDLE)]) -> Result<()> {
    *LISTENERS.lock().unwrap() = hotkeys
        .iter()
        .map(|(hotkey, event)| Listener {
            tracker: hotkey.map(|(hotkey, waits)| Tracker::new(hotkey, waits)),
            event: event.0 as isize,
        })
        .collect();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("EchoRecorderInput");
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
            w!("Echo"),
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
        WINDOW.store(window.0 as isize, Ordering::Release);
        // Usage page 1, usage 6 is the keyboard. INPUTSINK delivers while unfocused.
        RegisterRawInputDevices(
            &[RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 6,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: window,
            }],
            size_of::<RAWINPUTDEVICE>() as u32,
        )?;
    }
    set_mouse(on_mouse(hotkeys.iter().map(|(hotkey, _)| hotkey)));
    Ok(())
}

/// Whether any of these hotkeys is on a button of the mouse.
fn on_mouse<'a>(hotkeys: impl IntoIterator<Item = &'a Option<Heard>>) -> bool {
    hotkeys
        .into_iter()
        .flatten()
        .any(|(hotkey, _)| hotkey.is_mouse())
}

/// Registers for the mouse, or no longer, when that changes. Its buttons are taken to
/// come up as it is let go of: while it is not heard, one going down and up is not.
fn set_mouse(wanted: bool) {
    if MOUSE.load(Ordering::Acquire) == wanted {
        return;
    }
    let window = HWND(WINDOW.load(Ordering::Acquire) as _);
    // Usage page 1, usage 2 is the mouse. Never NOLEGACY: the game still gets it all.
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if wanted {
            RIDEV_INPUTSINK
        } else {
            RIDEV_REMOVE
        },
        // Taken off, it names no window.
        hwndTarget: if wanted { window } else { HWND::default() },
    };
    match unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) } {
        Ok(()) => MOUSE.store(wanted, Ordering::Release),
        Err(e) => eprintln!("the mouse's buttons cannot be heard: {e}"),
    }
    if !wanted {
        for code in MOUSE_BUTTONS {
            heard(code, false);
        }
    }
}

/// Listens for different hotkeys from now on: one for each event `listen` was given, in
/// that order. Called on the thread that listens. A hold under way ends with the hotkey
/// it was of, and the keys that are down stay known, so a key still down from being set
/// in the viewer is not heard as pressed again.
pub fn rebind(hotkeys: &[Option<Heard>]) {
    let mut listeners = LISTENERS.lock().unwrap();
    for (index, (listener, hotkey)) in listeners.iter_mut().zip(hotkeys).enumerate() {
        let was_due = listener.due();
        match (&mut listener.tracker, *hotkey) {
            (Some(tracker), Some((hotkey, waits))) => tracker.rebind(hotkey, waits),
            (tracker, hotkey) => {
                *tracker = hotkey.map(|(hotkey, waits)| Tracker::new(hotkey, waits));
            }
        }
        if listener.due() != was_due {
            set_timer(index, listener.due());
        }
    }
    drop(listeners);
    set_mouse(on_mouse(hotkeys));
}

/// Has the timer of the hotkey at `index` run out when its hold is `due`, and stops it
/// when there is no hold to wait for.
fn set_timer(index: usize, due: Option<Instant>) {
    let window = Some(HWND(WINDOW.load(Ordering::Acquire) as _));
    // A timer is named by a number that is not zero.
    let timer = index + 1;
    unsafe {
        match due {
            Some(due) => {
                // Rounded up, and never nothing: the timer is not to run out early.
                let wait = due.saturating_duration_since(Instant::now()).as_millis() as u32 + 1;
                SetTimer(window, timer, wait, None);
            }
            None => {
                let _ = KillTimer(window, timer);
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_INPUT => input_event(HRAWINPUT(lparam.0 as _)),
        WM_TIMER => timer_ran_out(wparam.0.wrapping_sub(1)),
        _ => {}
    }
    // Windows frees the raw input data in its default handling.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// The timer of the hotkey at `index` ran out: its keys have been down long enough,
/// unless they were let go as it did. The tracker's own clock says which; a timer that
/// ran out early is set again for what is left.
fn timer_ran_out(index: usize) {
    let mut listeners = LISTENERS.lock().unwrap();
    let Some(listener) = listeners.get_mut(index) else {
        return;
    };
    if let Some(tracker) = &mut listener.tracker
        && tracker.held(Instant::now())
    {
        let _ = unsafe { SetEvent(HANDLE(listener.event as _)) };
    }
    // Stopped, or Windows would run it out again and again.
    set_timer(index, listener.due());
}

fn input_event(input: HRAWINPUT) {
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
    if copied == u32::MAX {
        return;
    }
    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        let keyboard = unsafe { raw.data.keyboard };
        if keyboard.VKey != NOT_A_KEY {
            heard(keyboard.VKey, keyboard.Flags & KEY_UP == 0);
        }
    } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
        // Most reports are the mouse moving, and say nothing of a button.
        let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
        for (code, pressed) in mouse_buttons(flags) {
            heard(code, pressed);
        }
    }
}

/// The buttons a hotkey can be on that went down or came up in one mouse report, as key
/// codes: one report can tell of several.
fn mouse_buttons(flags: u16) -> impl Iterator<Item = (u16, bool)> {
    MOUSE_BUTTONS
        .into_iter()
        .zip(MOUSE_FLAGS)
        .flat_map(move |(code, (down, up))| {
            [(down, true), (up, false)]
                .into_iter()
                .filter(move |(flag, _)| flags & flag != 0)
                .map(move |(_, pressed)| (code, pressed))
        })
}

/// Whether Windows says the key is down now, for a tracker to catch up with a modifier
/// whose coming up was never heard (`Tracker::catch_up`). Read only: nothing is sent.
fn down_now(code: u16) -> bool {
    /// The left and the right Windows keys. Win has no code for either; the tracker counts
    /// both as the left one.
    const LEFT_WIN: u16 = 0x5B;
    const RIGHT_WIN: u16 = 0x5C;
    let down = |code: u16| unsafe { GetAsyncKeyState(i32::from(code)) } < 0;
    match code {
        LEFT_WIN => down(LEFT_WIN) || down(RIGHT_WIN),
        other => down(other),
    }
}

/// One key went down, or up.
fn heard(code: u16, pressed: bool) {
    let now = Instant::now();
    // Every tracker is told of every key: each keeps its own count of what is held.
    for (index, listener) in LISTENERS.lock().unwrap().iter_mut().enumerate() {
        let was_due = listener.due();
        if let Some(tracker) = &mut listener.tracker {
            tracker.catch_up(code, pressed, now, down_now);
            if tracker.key(code, pressed, now) {
                let _ = unsafe { SetEvent(HANDLE(listener.event as _)) };
            }
        }
        // A hold has begun, or ended: early, or heard here before its timer ran out.
        if listener.due() != was_due {
            set_timer(index, listener.due());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use echo_core::hotkey::HOLD;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::Win32::UI::Input::GetRegisteredRawInputDevices;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    };

    use super::*;

    /// A key no keyboard here has, so nothing typed while the test runs is taken for it.
    const F24: u16 = 0x87;

    #[test]
    fn a_mouse_report_tells_of_the_buttons_a_hotkey_can_be_on() {
        let buttons = |flags| mouse_buttons(flags).collect::<Vec<_>>();
        // The mouse moving, and the left and right buttons and the wheel, say nothing.
        assert_eq!(buttons(0), []);
        assert_eq!(buttons(0x01 | 0x02 | 0x04 | 0x08 | 0x400), []);
        assert_eq!(buttons(0x10), [(0x04, true)]);
        assert_eq!(buttons(0x20), [(0x04, false)]);
        assert_eq!(buttons(0x40 | 0x01), [(0x05, true)]);
        assert_eq!(buttons(0x200), [(0x06, false)]);
        // One report can carry several.
        assert_eq!(buttons(0x80 | 0x100), [(0x05, false), (0x06, true)]);
        assert_eq!(
            Hotkey::parse("Mouse4").unwrap().key,
            mouse_buttons(0x40).next().unwrap().0
        );
    }

    /// The mouse registered for on the real window, and taken off again: nothing is sent,
    /// and nothing heard meanwhile is kept. ⚠️ It shares the listeners and the window with
    /// the ignored test below: run together (`--include-ignored`), the two disturb each other.
    #[test]
    fn the_mouse_is_registered_for_only_while_a_hotkey_is_on_it() {
        let registered = || {
            let mut devices = [RAWINPUTDEVICE::default(); 8];
            let mut count = devices.len() as u32;
            let got = unsafe {
                GetRegisteredRawInputDevices(
                    Some(devices.as_mut_ptr()),
                    &mut count,
                    size_of::<RAWINPUTDEVICE>() as u32,
                )
            };
            assert_ne!(got, u32::MAX);
            devices[..got as usize]
                .iter()
                .map(|device| (device.usUsagePage, device.usUsage))
                .collect::<Vec<_>>()
        };
        let event = unsafe { CreateEventW(None, false, false, None) }.unwrap();
        let key = |text| Some((Hotkey::parse(text).unwrap(), false));
        listen(&[(key("F24"), event)]).unwrap();
        assert_eq!(registered(), [(1, 6)]);
        rebind(&[key("Ctrl+Mouse4")]);
        assert!(registered().contains(&(1, 2)));
        rebind(&[key("F24")]);
        assert_eq!(registered(), [(1, 6)]);
        unsafe { CloseHandle(event) }.unwrap();
    }

    #[test]
    fn the_mouse_is_wanted_only_while_a_hotkey_is_on_it() {
        let key = |text| Some((Hotkey::parse(text).unwrap(), false));
        assert!(!on_mouse(&[key("F7"), key("Alt+F7")]));
        assert!(!on_mouse(&[key("F7"), None]));
        assert!(on_mouse(&[key("F7"), key("Mouse5 (Hold)")]));
        assert!(on_mouse(&[key("Ctrl+Mouse3"), None]));
    }

    /// Runs the window's messages for `time`, as the recorder's own loop does.
    fn run_messages(time: Duration) {
        let until = Instant::now() + time;
        let mut message = MSG::default();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            unsafe {
                MsgWaitForMultipleObjects(None, false, left.as_millis() as u32 + 1, QS_ALLINPUT);
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
        }
    }

    /// The timer itself, on the real window, with the key told to the listeners by hand:
    /// no key is sent. One key is pressed for one event and held for the other, as the
    /// clip and record keys can be. It listens to the keyboard for the ten seconds it
    /// takes and keeps nothing. ⚠️ It hears the real keys too: Ctrl, Alt, Shift or Win
    /// going down while it runs ends the hold it is waiting on, and it fails.
    /// `cargo test -p echo-recorder a_key_held_sets_its_event -- --ignored`
    #[test]
    #[ignore = "listens to the keyboard for ten seconds, and fails if a modifier is pressed meanwhile"]
    fn a_key_held_sets_its_event_once_and_let_go_early_sets_the_other() {
        let [pressed, held] =
            [(); 2].map(|()| unsafe { CreateEventW(None, false, false, None) }.unwrap());
        // Which of the two has been set since last asked: (pressed, held).
        let set = || {
            [pressed, held].map(|event| unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0)
        };
        let key = Hotkey::parse("F24").unwrap();
        listen(&[
            (Some((key, key.waits_for(key.held()))), pressed),
            (Some((key.held(), false)), held),
        ])
        .unwrap();
        let short = HOLD - Duration::from_millis(300);
        let over = Duration::from_millis(600);

        // Let go early: the press, as the key comes up, and nothing after however long.
        heard(F24, true);
        run_messages(short);
        assert_eq!(set(), [false, false], "nothing while it is down");
        heard(F24, false);
        assert_eq!(set(), [true, false], "let go early");
        run_messages(over);
        assert_eq!(set(), [false, false], "the hold ended with it");

        // Kept down, with other keys going down and up meanwhile: the hold, once, at two
        // seconds, and nothing as the key comes up.
        heard(F24, true);
        run_messages(short);
        heard(u16::from(b'W'), true);
        heard(u16::from(b'W'), false);
        assert_eq!(set(), [false, false], "not yet");
        run_messages(over);
        assert_eq!(set(), [false, true], "held");
        run_messages(HOLD + over);
        heard(F24, false);
        assert_eq!(set(), [false, false], "once for each hold");

        // Set as other keys while it is down: the hold ends with the key it was of, and
        // the key pressed, no longer another's too, acts as it next goes down.
        heard(F24, true);
        rebind(&[
            Some((key, false)),
            Some((Hotkey::parse("F23 (Hold)").unwrap(), false)),
        ]);
        run_messages(HOLD + over);
        heard(F24, false);
        assert_eq!(set(), [false, false], "no longer the keys");
        heard(F24, true);
        assert_eq!(set(), [true, false], "on the press again");
        heard(F24, false);
        for event in [pressed, held] {
            unsafe { CloseHandle(event) }.unwrap();
        }
    }
}
