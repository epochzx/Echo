//! The icon in the system tray, there for as long as the recorder runs: a click opens the
//! viewer, and a right click offers Open Replay and Exit. It is the recorder's, not the
//! viewer's, so that a closed viewer is gone and costs nothing while a game is open.
//!
//! It has a thread and a hidden window of its own: a menu that is up holds its thread
//! until it is answered, and the run loop must not wait on that.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use replay_core::control::{AskedAt, VIEWER_ASKED, VIEWER_CLOSE, VIEWER_EXE, VIEWER_SHOW};
use windows::Win32::Foundation::{E_FAIL, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::SetEvent;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION, NIN_SELECT,
    NINF_KEY, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONDATAW_0, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
    EndMenu, GetMessageW, GetSystemMetrics, HICON, LR_DEFAULTCOLOR, MF_STRING, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
    WM_DESTROY, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

use crate::control;

/// The app's icon: the file the viewer's program carries, so the two never differ.
const ICON_FILE: &[u8] = include_bytes!("../../viewer/assets/icon.ico");
/// The format `CreateIconFromResourceEx` is told the picture is in. There is only this one.
const ICON_FORMAT: u32 = 0x0003_0000;

/// The message Windows sends our window when something is done to the icon.
const FROM_ICON: u32 = WM_APP + 1;
/// The recorder has one icon.
const ICON_ID: u32 = 1;

/// The menu, top to bottom. An item's number is its place here, counted from 1: the menu
/// answers 0 when it is closed without a choice.
const MENU: [(Choice, PCWSTR); 2] = [
    (Choice::Open, w!("Open Replay")),
    (Choice::Exit, w!("Exit")),
];

/// The stop event, which Exit sets.
static STOP: AtomicIsize = AtomicIsize::new(0);
/// The icon's picture, kept to put the icon back when Explorer starts again.
static ICON: AtomicIsize = AtomicIsize::new(0);
/// The message Explorer sends every window when it has started again.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// When the mouse button last went down on the icon ([`now`]), until the click it began
/// is heard: 0 with no press waiting.
static PRESSED: AtomicU64 = AtomicU64::new(0);
/// When the mouse came over the icon in its present visit there, and when it last moved
/// over it ([`now`]): 0 before either.
static HOVERED: AtomicU64 = AtomicU64::new(0);
static MOVED: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Open,
    Exit,
}

/// What was done to the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A click, or Enter with the keyboard on it.
    Open,
    /// A right click, or the menu key.
    Menu,
}

/// The icon, for as long as this is held.
pub struct Tray {
    window: isize,
    thread: Option<JoinHandle<()>>,
}

impl Tray {
    /// Puts the icon up. `stop` is the event Exit sets. `None`, with the reason printed,
    /// if it could not be made: the recorder runs the same without it.
    pub fn show(stop: HANDLE) -> Option<Self> {
        STOP.store(stop.0 as isize, Ordering::Release);
        let (made, window) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || run(&made))
            .expect("spawning a thread");
        match window.recv() {
            Ok(Ok(window)) => Some(Self {
                window,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                eprintln!("no tray icon: {e}");
                None
            }
            Err(_) => None,
        }
    }
}

impl Drop for Tray {
    /// Takes the icon away. Windows leaves the icon of a program that has ended where it
    /// was until the mouse next passes over it.
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.window as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(made: &Sender<Result<isize>>) {
    let window = match create() {
        Ok(window) => window,
        Err(e) => {
            let _ = made.send(Err(e));
            return;
        }
    };
    let _ = made.send(Ok(window.0 as isize));
    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
        let icon = HICON(ICON.swap(0, Ordering::AcqRel) as _);
        if !icon.is_invalid() {
            let _ = DestroyIcon(icon);
        }
    }
}

/// Makes the hidden window the icon talks to, and puts the icon up.
fn create() -> Result<HWND> {
    unsafe {
        // The rest of the recorder says nothing to Windows about display scaling. This
        // thread alone asks for real pixels, so the icon and the menu are sharp on a
        // scaled display.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(None)?;
        let class = w!("ReplayRecorderTray");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        });
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Release,
        );

        let size = GetSystemMetrics(SM_CXSMICON);
        let picture = picture(ICON_FILE, size as u32).ok_or_else(|| Error::from(E_FAIL))?;
        let icon =
            CreateIconFromResourceEx(picture, true, ICON_FORMAT, size, size, LR_DEFAULTCOLOR)?;
        ICON.store(icon.0 as isize, Ordering::Release);

        // Never shown, and in neither the taskbar nor Alt+Tab. It is an ordinary window,
        // not a message-only one like the hotkey's: a menu needs its window put in front
        // to close when the user clicks elsewhere, and only an ordinary window hears
        // Explorer start again.
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("Replay"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        add(window);
        Ok(window)
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ICON_ID,
        ..Default::default()
    }
}

/// Puts the icon up. Explorer refuses while it is not running, and says when it is.
fn add(window: HWND) {
    let mut tip = [0u16; 128];
    for (to, from) in tip.iter_mut().zip("Replay".encode_utf16()) {
        *to = from;
    }
    let data = NOTIFYICONDATAW {
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: FROM_ICON,
        hIcon: HICON(ICON.load(Ordering::Acquire) as _),
        szTip: tip,
        Anonymous: NOTIFYICONDATAW_0 {
            uVersion: NOTIFYICON_VERSION_4,
        },
        ..icon_data(window)
    };
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        } else {
            eprintln!("the tray icon was not taken: Explorer is not running, or has it already");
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
        FROM_ICON => {
            if pressed(lparam.0) {
                PRESSED.store(now(), Ordering::Release);
            }
            if moved(lparam.0) {
                let now = now();
                if came_over(MOVED.swap(now, Ordering::AcqRel), now) {
                    HOVERED.store(now, Ordering::Release);
                }
            }
            match asked(lparam.0) {
                Some(Asked::Open) => {
                    let chosen = now();
                    open_viewer(
                        press_before(PRESSED.swap(0, Ordering::AcqRel), chosen),
                        chosen,
                    );
                }
                Some(Asked::Menu) => menu(window, anchor(wparam.0)),
                None => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                // A menu that is up goes with the icon.
                let _ = EndMenu();
                let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(window));
                let _ = DestroyWindow(window);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            // Explorer has started again and has forgotten every icon.
            if message != WM_NULL && message == TASKBAR_CREATED.load(Ordering::Acquire) {
                add(window);
            }
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
    }
}

/// What a message from the icon asks for. The low half of `lparam` says what was done.
fn asked(lparam: isize) -> Option<Asked> {
    const KEY_SELECT: u32 = NIN_SELECT | NINF_KEY;
    match lparam as u32 & 0xFFFF {
        NIN_SELECT | KEY_SELECT => Some(Asked::Open),
        WM_CONTEXTMENU => Some(Asked::Menu),
        _ => None,
    }
}

/// Whether a message from the icon says the mouse button went down on it, which comes
/// before the click it starts is heard as one.
fn pressed(lparam: isize) -> bool {
    lparam as u32 & 0xFFFF == WM_LBUTTONDOWN
}

/// The press a click heard at `chosen` began with, if `pressed` is one: a press is not
/// that click's when it is none (0), or came longer before than a click lasts.
fn press_before(pressed: u64, chosen: u64) -> Option<u64> {
    const A_CLICK: u64 = 5_000_000;
    (pressed != 0 && pressed <= chosen && chosen - pressed <= A_CLICK).then_some(pressed)
}

/// Whether a message from the icon says the mouse moved over it. Explorer sends one for
/// each move there, and none while the mouse rests.
fn moved(lparam: isize) -> bool {
    lparam as u32 & 0xFFFF == WM_MOUSEMOVE
}

/// Whether a move over the icon at `now` is the mouse coming over it, the move before
/// having been at `moved` (0 for none): it is when the mouse has not moved there for
/// longer than it rests on an icon it is about to click.
fn came_over(moved: u64, now: u64) -> bool {
    const A_REST: u64 = 3_000_000;
    moved == 0 || now.saturating_sub(moved) > A_REST
}

/// When the mouse came over the icon for what was asked of it at `chosen`, if `hovered`
/// is that: not when it is none (0), or from a visit to the icon long before.
fn hover_before(hovered: u64, chosen: u64) -> Option<u64> {
    const A_VISIT: u64 = 60_000_000;
    (hovered != 0 && hovered <= chosen && chosen - hovered <= A_VISIT).then_some(hovered)
}

/// Now, in microseconds since 1970: the clock the viewer counts its opening by.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64)
}

/// Where on the screen the icon was clicked, from the message's `wparam`: across in the
/// low half and down in the next, each of which is negative on a display left of or above
/// the primary one.
fn anchor(wparam: usize) -> (i32, i32) {
    let half = |half: usize| i32::from(half as u16 as i16);
    (half(wparam), half(wparam >> 16))
}

/// The choice behind what the menu answered: an item's number, or 0 for none.
fn chosen(answer: i32) -> Option<Choice> {
    let item = usize::try_from(answer).ok()?.checked_sub(1)?;
    MENU.get(item).map(|(choice, _)| *choice)
}

/// Shows the menu at a place on the screen and does what is chosen from it.
fn menu(window: HWND, (x, y): (i32, i32)) {
    let answer = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        for (item, (_, words)) in MENU.iter().enumerate() {
            let _ = AppendMenuW(menu, MF_STRING, item + 1, *words);
        }
        // A menu whose window is not in front stays up when the user clicks elsewhere.
        let _ = SetForegroundWindow(window);
        let answer = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            x,
            y,
            None,
            window,
            None,
        );
        // Without a message after it, the next menu closes as soon as it opens.
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        answer.0
    };
    match chosen(answer) {
        Some(Choice::Open) => open_viewer(None, now()),
        Some(Choice::Exit) => exit(),
        None => {}
    }
}

/// Brings the viewer to the front if it is open, and opens it if it is not. `pressed` is
/// when the mouse button went down on the icon, for a click, and `chosen` when the
/// viewer was asked for: a viewer started here is told both, and writes them into its
/// note of how long opening took.
fn open_viewer(pressed: Option<u64>, chosen: u64) {
    // The click on the icon lets this process put a window in front. This hands that on
    // to the viewer, whether open already or about to be.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if matches!(control::signal(VIEWER_SHOW), Ok(true)) {
        return;
    }
    let asked = AskedAt {
        hovered: hover_before(HOVERED.load(Ordering::Acquire), chosen),
        pressed,
        chosen,
        started: now(),
    };
    let opened = std::env::current_exe().and_then(|recorder| {
        Command::new(viewer_program(&recorder))
            .env(VIEWER_ASKED, asked.written())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    });
    match opened {
        // Windows hands the new program back only once it has let it start, which is
        // where a wait to have it judged shows.
        Ok(_) => println!(
            "the viewer was started in {} ms",
            now().saturating_sub(asked.started) / 1000
        ),
        Err(e) => eprintln!("the viewer could not be opened: {e}"),
    }
}

/// Closes the viewer if it is open, and stops the recorder as `replay-recorder stop` does.
fn exit() {
    let _ = control::signal(VIEWER_CLOSE);
    unsafe {
        let _ = SetEvent(HANDLE(STOP.load(Ordering::Acquire) as _));
    }
}

/// The viewer to open from the recorder at `recorder`: the one beside it, or the one in
/// the `debug` folder next to the recorder's own, whichever was built last. The recorder
/// is at its best in the release build and the viewer runs from the ordinary one.
fn viewer_program(recorder: &Path) -> PathBuf {
    let file = format!("{VIEWER_EXE}.exe");
    let beside = recorder.with_file_name(&file);
    let ordinary = recorder
        .parent()
        .and_then(Path::parent)
        .map(|builds| builds.join("debug").join(&file));
    let built = |program: &Path| {
        std::fs::metadata(program)
            .and_then(|file| file.modified())
            .ok()
    };
    match ordinary {
        Some(ordinary) if built(&ordinary) > built(&beside) => ordinary,
        _ => beside,
    }
}

/// The picture in an `.ico` file nearest `size` pixels across: the smallest that is at
/// least that, else the largest there is. `None` for bytes that are not such a file.
fn picture(ico: &[u8], size: u32) -> Option<&[u8]> {
    let word = |at: usize| Some(u16::from_le_bytes(ico.get(at..at + 2)?.try_into().ok()?));
    let long = |at: usize| {
        let long = u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?);
        usize::try_from(long).ok()
    };
    // Two words open the file: nothing, then 1 for icons. The third counts the pictures.
    if word(0)? != 0 || word(2)? != 1 {
        return None;
    }
    let mut best: Option<(u32, &[u8])> = None;
    for entry in 0..usize::from(word(4)?) {
        // An entry is 16 bytes: the width first, the picture's length at 8, its place at 12.
        let at = 6 + 16 * entry;
        let width = match *ico.get(at)? {
            // A width too large for its byte is written as none: 256.
            0 => 256,
            width => u32::from(width),
        };
        let bytes = ico.get(long(at + 12)?..)?.get(..long(at + 8)?)?;
        let better = match best {
            None => true,
            Some((held, _)) if held >= size => width >= size && width < held,
            Some((held, _)) => width > held,
        };
        if better {
            best = Some((width, bytes));
        }
    }
    best.map(|(_, bytes)| bytes)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows::Win32::System::Threading::CreateEventW;
    use windows::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};

    use super::*;

    /// The icon itself, with nothing clicked: Windows says where it is while it is up,
    /// and that it is not there once it has been taken away.
    #[test]
    #[ignore = "puts an icon in the system tray for a moment"]
    fn the_icon_goes_up_and_comes_down() {
        let stop = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.unwrap();
        let tray = Tray::show(stop).expect("a tray icon");
        let icon = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: HWND(tray.window as _),
            uID: ICON_ID,
            ..Default::default()
        };
        let place = unsafe { Shell_NotifyIconGetRect(&icon) };
        println!("the icon is at {place:?}");
        assert!(place.is_ok());

        let began = Instant::now();
        drop(tray);
        println!("taken away in {:?}", began.elapsed());
        assert!(began.elapsed() < Duration::from_secs(2));
        assert!(unsafe { Shell_NotifyIconGetRect(&icon) }.is_err());
    }

    /// An `.ico` file of pictures this wide, each picture being its own width in bytes of
    /// its place in the list.
    fn ico(widths: &[u32]) -> Vec<u8> {
        let mut file = vec![0, 0, 1, 0, widths.len() as u8, 0];
        let mut place = 6 + 16 * widths.len();
        for width in widths {
            // 256 does not fit the byte and is written as 0.
            file.extend([*width as u8, *width as u8, 0, 0, 1, 0, 32, 0]);
            file.extend(width.to_le_bytes());
            file.extend((place as u32).to_le_bytes());
            place += *width as usize;
        }
        for (index, width) in widths.iter().enumerate() {
            file.extend(std::iter::repeat_n(index as u8, *width as usize));
        }
        file
    }

    #[test]
    fn the_smallest_picture_that_is_big_enough_is_taken() {
        let file = ico(&[16, 256, 32, 24]);
        let taken = |size| picture(&file, size).map(|bytes| (bytes.len(), bytes[0]));
        assert_eq!(taken(16), Some((16, 0)));
        assert_eq!(taken(20), Some((24, 3)));
        assert_eq!(taken(24), Some((24, 3)));
        assert_eq!(taken(33), Some((256, 1)));
        // Nothing is big enough: the largest.
        assert_eq!(taken(512), Some((256, 1)));
    }

    #[test]
    fn bytes_that_are_no_icon_file_give_no_picture() {
        assert_eq!(picture(&[], 16), None);
        assert_eq!(picture(b"not an icon file at all", 16), None);
        // No pictures.
        assert_eq!(picture(&ico(&[]), 16), None);
        // A picture said to lie past the end of the file.
        let mut cut = ico(&[16]);
        cut.truncate(cut.len() - 1);
        assert_eq!(picture(&cut, 16), None);
    }

    #[test]
    fn the_apps_icon_becomes_a_tray_icon() {
        for size in [16, 20, 24, 32, 48] {
            let picture = picture(ICON_FILE, size).expect("a picture");
            let icon = unsafe {
                CreateIconFromResourceEx(
                    picture,
                    true,
                    ICON_FORMAT,
                    size as i32,
                    size as i32,
                    LR_DEFAULTCOLOR,
                )
            }
            .expect("an icon");
            unsafe { DestroyIcon(icon).unwrap() };
        }
    }

    #[test]
    fn a_click_opens_and_a_right_click_asks() {
        let message = |what: u32| (ICON_ID as isize) << 16 | what as isize;
        assert_eq!(asked(message(NIN_SELECT)), Some(Asked::Open));
        assert_eq!(asked(message(NIN_SELECT | NINF_KEY)), Some(Asked::Open));
        assert_eq!(asked(message(WM_CONTEXTMENU)), Some(Asked::Menu));
        // The mouse passing over the icon.
        assert_eq!(asked(message(0x0200)), None);
        // The button going down is no click yet, and is the one message that is a press.
        assert_eq!(asked(message(WM_LBUTTONDOWN)), None);
        assert!(pressed(message(WM_LBUTTONDOWN)));
        assert!(!pressed(message(NIN_SELECT)));
        assert!(moved(message(WM_MOUSEMOVE)));
        assert!(!moved(message(WM_LBUTTONDOWN)));
    }

    #[test]
    fn the_mouse_comes_over_the_icon_once_a_visit() {
        let now = 1_781_000_000_000_000;
        // The first move there is, and one after the mouse has long been elsewhere.
        assert!(came_over(0, now));
        assert!(came_over(now - 10_000_000, now));
        // A move on the way across the icon, and one after a rest on it.
        assert!(!came_over(now - 8_000, now));
        assert!(!came_over(now - 2_000_000, now));

        assert_eq!(hover_before(now - 600_000, now), Some(now - 600_000));
        assert_eq!(hover_before(0, now), None);
        // A visit from minutes before, which another ended.
        assert_eq!(hover_before(now - 300_000_000, now), None);
    }

    #[test]
    fn a_click_is_timed_from_its_own_press() {
        let chosen = 1_781_000_000_000_000;
        assert_eq!(press_before(chosen - 90_000, chosen), Some(chosen - 90_000));
        // No press was heard, as with the keyboard.
        assert_eq!(press_before(0, chosen), None);
        // A press from long before, whose click never came.
        assert_eq!(press_before(chosen - 60_000_000, chosen), None);
        // The clock was set back between the two.
        assert_eq!(press_before(chosen + 1, chosen), None);
    }

    #[test]
    fn the_menu_is_placed_where_the_icon_was_clicked() {
        assert_eq!(anchor(0x0438_0780), (1920, 1080));
        // On a display to the left of and above the primary one.
        assert_eq!(anchor(0xFFF6_F880), (-1920, -10));
    }

    #[test]
    fn the_menu_answers_with_a_choice_or_none() {
        assert_eq!(chosen(0), None);
        assert_eq!(chosen(1), Some(Choice::Open));
        assert_eq!(chosen(2), Some(Choice::Exit));
        assert_eq!(chosen(3), None);
        assert_eq!(chosen(-1), None);
    }

    #[test]
    fn the_viewer_built_last_is_the_one_opened() {
        let builds = std::env::temp_dir().join(format!("replay-tray-test-{}", std::process::id()));
        let release = builds.join("release");
        let debug = builds.join("debug");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::create_dir_all(&debug).unwrap();
        let recorder = release.join("replay-recorder.exe");

        // No viewer anywhere: the one that would be beside the recorder.
        assert_eq!(viewer_program(&recorder), release.join("replay-viewer.exe"));
        // The ordinary build is the only viewer there is.
        std::fs::write(debug.join("replay-viewer.exe"), b"").unwrap();
        assert_eq!(viewer_program(&recorder), debug.join("replay-viewer.exe"));
        // A recorder run from the ordinary build opens the viewer beside it.
        assert_eq!(
            viewer_program(&debug.join("replay-recorder.exe")),
            debug.join("replay-viewer.exe")
        );

        std::fs::remove_dir_all(&builds).unwrap();
    }
}
