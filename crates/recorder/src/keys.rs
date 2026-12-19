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

// ri key break flag
const KEY_UP: u16 = 1;
// sentinel vkey for multi-byte key sequences
const NOT_A_KEY: u16 = 0xFF;

// (down, up) raw mouse button flags: middle, x1, x2
const MOUSE_FLAGS: [(u16, u16); 3] = [(0x10, 0x20), (0x40, 0x80), (0x100, 0x200)];

// raw mouse registered only while mouse hotkey bound
static MOUSE: AtomicBool = AtomicBool::new(false);

struct Listener {
    tracker: Option<Tracker>,
    // event handle signaled on trigger
    event: isize,
}

impl Listener {
    fn due(&self) -> Option<Instant> {
        self.tracker.as_ref().and_then(Tracker::due)
    }
}

// accessed from window proc
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

// message-only window owning hold timers
static WINDOW: AtomicIsize = AtomicIsize::new(0);

// (hotkey, waits for key-up due to shared hold hotkey)
pub type Heard = (Hotkey, bool);

// calling thread must run message loop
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
        // message-only window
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
        // hid keyboard with input sink for background capture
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

fn on_mouse<'a>(hotkeys: impl IntoIterator<Item = &'a Option<Heard>>) -> bool {
    hotkeys
        .into_iter()
        .flatten()
        .any(|(hotkey, _)| hotkey.is_mouse())
}

// toggles raw mouse registration and releases mouse buttons on unregister
fn set_mouse(wanted: bool) {
    if MOUSE.load(Ordering::Acquire) == wanted {
        return;
    }
    let window = HWND(WINDOW.load(Ordering::Acquire) as _);
    // hid mouse without nolegacy so foreground app keeps input
    let device = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if wanted {
            RIDEV_INPUTSINK
        } else {
            RIDEV_REMOVE
        },
        // remove requires null hwnd target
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

// must be called on listener thread; preserves held key state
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

fn set_timer(index: usize, due: Option<Instant>) {
    let window = Some(HWND(WINDOW.load(Ordering::Acquire) as _));
    // timer ids must be non-zero
    let timer = index + 1;
    unsafe {
        match due {
            Some(due) => {
                // round up so timer never fires early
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
    // default proc frees raw input
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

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
    // stop or reschedule repeating windows timer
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
        let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
        for (code, pressed) in mouse_buttons(flags) {
            heard(code, pressed);
        }
    }
}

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

// polls live modifier state for missed key-up recovery
fn down_now(code: u16) -> bool {
    // tracker collapses left and right win to left win
    const LEFT_WIN: u16 = 0x5B;
    const RIGHT_WIN: u16 = 0x5C;
    let down = |code: u16| unsafe { GetAsyncKeyState(i32::from(code)) } < 0;
    match code {
        LEFT_WIN => down(LEFT_WIN) || down(RIGHT_WIN),
        other => down(other),
    }
}

fn heard(code: u16, pressed: bool) {
    let now = Instant::now();
    for (index, listener) in LISTENERS.lock().unwrap().iter_mut().enumerate() {
        let was_due = listener.due();
        if let Some(tracker) = &mut listener.tracker {
            tracker.catch_up(code, pressed, now, down_now);
            if tracker.key(code, pressed, now) {
                let _ = unsafe { SetEvent(HANDLE(listener.event as _)) };
            }
        }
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

    const F24: u16 = 0x87;

    #[test]
    fn a_mouse_report_tells_of_the_buttons_a_hotkey_can_be_on() {
        let buttons = |flags| mouse_buttons(flags).collect::<Vec<_>>();
        assert_eq!(buttons(0), []);
        assert_eq!(buttons(0x01 | 0x02 | 0x04 | 0x08 | 0x400), []);
        assert_eq!(buttons(0x10), [(0x04, true)]);
        assert_eq!(buttons(0x20), [(0x04, false)]);
        assert_eq!(buttons(0x40 | 0x01), [(0x05, true)]);
        assert_eq!(buttons(0x200), [(0x06, false)]);
        assert_eq!(buttons(0x80 | 0x100), [(0x05, false), (0x06, true)]);
        assert_eq!(
            Hotkey::parse("Mouse4").unwrap().key,
            mouse_buttons(0x40).next().unwrap().0
        );
    }

    // shares static window with ignored hold test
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

    #[test]
    #[ignore = "listens to the keyboard for ten seconds, and fails if a modifier is pressed meanwhile"]
    fn a_key_held_sets_its_event_once_and_let_go_early_sets_the_other() {
        let [pressed, held] =
            [(); 2].map(|()| unsafe { CreateEventW(None, false, false, None) }.unwrap());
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

        heard(F24, true);
        run_messages(short);
        assert_eq!(set(), [false, false], "nothing while it is down");
        heard(F24, false);
        assert_eq!(set(), [true, false], "let go early");
        run_messages(over);
        assert_eq!(set(), [false, false], "the hold ended with it");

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
