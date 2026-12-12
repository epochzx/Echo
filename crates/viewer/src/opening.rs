//! How long the window took to open: when each step was reached, counted from when
//! Windows made the viewer's process, as one line a start in
//! `%APPDATA%\Replay\opening.log`. A viewer the tray icon started says when it was asked
//! for too, which is before there was a process to count from.
//!
//! It is how opening is measured without anyone opening a window to measure it: the user
//! opens the viewer as they would, and the line says where the time went.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use replay_core::config::Config;
use replay_core::control::{AskedAt, VIEWER_ASKED};
use windows::Win32::Foundation::{FILETIME, HWND};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// The openings the log keeps: the newest.
const KEPT: usize = 50;
/// The step that comes last, or with the first frame: the clips being listed
/// (`Gallery::show`). The line is written when it is reached.
const LAST_STEP: &str = "clips";
/// How long after the window is first shown the line is written without that step.
const LATER_STEPS: Duration = Duration::from_millis(1500);
/// Microseconds from 1601, where Windows counts from, to 1970.
const TO_1970: u64 = 11_644_473_600_000_000;

/// The steps reached so far, each with when ([`now`]).
static STEPS: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// When a key or the mouse was last used before this program's first line ([`now`]): 0
/// when Windows did not say.
static INPUT: AtomicU64 = AtomicU64::new(0);

/// Notes that the program's first line has been reached, and what was last done with
/// the keyboard or mouse before it: the click that asked for the viewer, unless the
/// mouse moved after it.
pub fn began() {
    reached("main");
    INPUT.store(last_input().unwrap_or(0), Ordering::Release);
}

/// When a key or the mouse was last used, anywhere. Windows says only when, to its
/// clock's tick of 10 to 16 ms, and nothing of what was done.
fn last_input() -> Option<u64> {
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut last).ok().ok()? };
    // Both count milliseconds since Windows started and go round after 49 days.
    let ago = unsafe { GetTickCount() }.wrapping_sub(last.dwTime);
    now().checked_sub(u64::from(ago) * 1000)
}

/// Notes that a step of opening has been reached.
pub fn reached(step: &'static str) {
    if let Ok(mut steps) = STEPS.lock() {
        steps.push((step, now()));
    }
}

/// Now, in microseconds since 1970: the clock the recorder says when it was asked by.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64)
}

/// When Windows made this process, on the same clock.
fn made() -> Option<u64> {
    let mut made = FILETIME::default();
    let mut unused = [FILETIME::default(); 3];
    let [ended, kernel, user] = &mut unused;
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut made, ended, kernel, user).ok()? };
    // A hundred nanoseconds at a time.
    let ticks = u64::from(made.dwHighDateTime) << 32 | u64::from(made.dwLowDateTime);
    (ticks / 10).checked_sub(TO_1970)
}

/// Whether `window` is the one in front of the others.
pub fn in_front(window: HWND) -> bool {
    unsafe { GetForegroundWindow() == window }
}

/// Where the log is: beside the settings file.
fn log_path() -> PathBuf {
    Config::path().with_file_name("opening.log")
}

/// Writes this opening's line, off the thread that calls it, once the step that can come
/// after the window is first shown (the clips being listed) has been reached.
/// `in_front` is whether the window was in front when it was first shown, and `recorder`
/// whether one was running when the viewer started.
pub fn write(in_front: bool, recorder: bool) {
    let Some(made) = made() else {
        return;
    };
    let asked = std::env::var(VIEWER_ASKED)
        .ok()
        .and_then(|asked| AskedAt::read(&asked));
    let input = Some(INPUT.load(Ordering::Acquire)).filter(|input| *input != 0);
    let when = jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S").to_string();
    let _ = std::thread::Builder::new()
        .name("opening".into())
        .spawn(move || {
            // A window closed before the line is written leaves none, so it waits no
            // longer than the last step takes.
            let began = Instant::now();
            let steps = loop {
                let steps = STEPS.lock().map(|steps| steps.clone()).unwrap_or_default();
                let all = steps.iter().any(|(step, _)| *step == LAST_STEP);
                if all || began.elapsed() >= LATER_STEPS {
                    break steps;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            let line = line(&when, asked, input, made, &steps, in_front, recorder);
            if let Err(e) = keep(&log_path(), &line) {
                eprintln!("how long opening took was not written: {e}");
            }
        });
}

/// One opening as a line: when, who asked, then each step in milliseconds from when the
/// process was made. What the tray icon timed comes before that and reads as negative, as
/// does the last key or mouse button or move before the program's first line: the click
/// that asked for the viewer, so how long it was until the recorder or Explorer acted.
fn line(
    when: &str,
    asked: Option<AskedAt>,
    input: Option<u64>,
    made: u64,
    steps: &[(&str, u64)],
    in_front: bool,
    recorder: bool,
) -> String {
    let from_made = |at: u64| (at as i64 - made as i64) / 1000;
    let mut parts = vec![when.to_owned()];
    let before = |what: &str, at: Option<u64>| {
        at.map(|at| format!("{what} {}, ", from_made(at)))
            .unwrap_or_default()
    };
    let input = input
        .map(|input| format!("last input {}", from_made(input)))
        .unwrap_or_default();
    parts.push(match asked {
        Some(asked) => format!(
            "tray: {}{}{}chosen {}, started {}",
            before("hovered", asked.hovered),
            if input.is_empty() {
                String::new()
            } else {
                format!("{input}, ")
            },
            before("pressed", asked.pressed),
            from_made(asked.chosen),
            from_made(asked.started)
        ),
        None if input.is_empty() => "not from the tray".to_owned(),
        None => format!("not from the tray: {input}"),
    });
    parts.push(
        steps
            .iter()
            .map(|(step, at)| format!("{step} {}", from_made(*at)))
            .collect::<Vec<_>>()
            .join(", "),
    );
    parts.push(if in_front { "in front" } else { "not in front" }.to_owned());
    parts.push(
        if recorder {
            "recorder running"
        } else {
            "no recorder"
        }
        .to_owned(),
    );
    parts.join(" | ")
}

/// Adds a line to the log, keeping the newest [`KEPT`].
fn keep(log: &Path, line: &str) -> std::io::Result<()> {
    let before = fs::read_to_string(log).unwrap_or_default();
    let mut lines: Vec<&str> = before.lines().collect();
    lines.push(line);
    let from = lines.len().saturating_sub(KEPT);
    if let Some(folder) = log.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(log, lines[from..].join("\n") + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MADE: u64 = 1_781_000_000_000_000;

    #[test]
    fn an_opening_from_the_tray_is_counted_from_the_press() {
        let asked = AskedAt {
            hovered: Some(MADE - 2_900_000),
            pressed: Some(MADE - 2_140_000),
            chosen: MADE - 2_050_000,
            started: MADE - 2_049_000,
        };
        let steps = [("main", MADE + 21_400), ("frame", MADE + 262_900)];
        // The click itself, before the recorder was told of it.
        let input = Some(MADE - 2_145_000);
        assert_eq!(
            line(
                "2026-12-12 21:04:07",
                Some(asked),
                input,
                MADE,
                &steps,
                true,
                true
            ),
            "2026-12-12 21:04:07 | tray: hovered -2900, last input -2145, pressed -2140, \
             chosen -2050, started -2049 | main 21, frame 262 | in front | recorder running"
        );
    }

    #[test]
    fn an_opening_from_elsewhere_says_so() {
        let with_the_keyboard = AskedAt {
            hovered: None,
            pressed: None,
            chosen: MADE - 30_000,
            started: MADE - 29_000,
        };
        let steps = [("main", MADE + 20_000)];
        assert_eq!(
            line(
                "then",
                Some(with_the_keyboard),
                None,
                MADE,
                &steps,
                false,
                false
            ),
            "then | tray: chosen -30, started -29 | main 20 | not in front | no recorder"
        );
        assert_eq!(
            line("then", None, Some(MADE - 47_000), MADE, &steps, true, false),
            "then | not from the tray: last input -47 | main 20 | in front | no recorder"
        );
        assert_eq!(
            line("then", None, None, MADE, &steps, true, false),
            "then | not from the tray | main 20 | in front | no recorder"
        );
    }

    #[test]
    fn this_process_was_made_before_now() {
        let made = made().expect("when the process was made");
        let now = now();
        assert!(made <= now, "{made} after {now}");
        // And not long before: the two clocks count from the same year.
        assert!(now - made < 3_600_000_000, "{made} long before {now}");
    }

    #[test]
    fn the_last_input_was_before_now() {
        // Windows may have none to tell of, as for a program with no desktop.
        if let Some(input) = last_input() {
            let now = now();
            assert!(input <= now, "{input} after {now}");
        }
    }

    /// How long GPUI takes to start, before any window is asked for: the `running` step,
    /// less the few milliseconds before it. Nearly all of it is the graphics device, which
    /// GPUI makes as it starts to run.
    /// `cargo test -p replay-viewer gpui_starts -- --ignored --nocapture`
    ///
    /// With `REPLAY_TEST_HOLD=<seconds>` it then stays as it is for that long, so what a
    /// started GPUI with no window holds (memory, memory on the graphics card) can be
    /// read from outside.
    #[test]
    #[ignore = "starts GPUI, which makes a window of its own that is never shown"]
    fn gpui_starts_without_a_window() {
        let began = std::time::Instant::now();
        let platform = gpui_platform::current_platform(false);
        println!("Windows' side of GPUI was made in {:?}", began.elapsed());
        let application = gpui::Application::with_platform(platform);
        application.run(move |cx| {
            println!("GPUI was running after {:?}", began.elapsed());
            let hold = std::env::var("REPLAY_TEST_HOLD")
                .ok()
                .and_then(|seconds| seconds.parse().ok())
                .unwrap_or(0);
            std::thread::sleep(Duration::from_secs(hold));
            cx.quit();
        });
    }

    #[test]
    fn the_log_keeps_the_newest_openings() {
        let log = std::env::temp_dir().join(format!("replay-opening-{}.log", std::process::id()));
        let _ = fs::remove_file(&log);
        for opening in 0..KEPT + 3 {
            keep(&log, &format!("opening {opening}")).unwrap();
        }
        let kept = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = kept.lines().collect();
        assert_eq!(lines.len(), KEPT);
        assert_eq!(lines.first(), Some(&"opening 3"));
        assert_eq!(
            lines.last().copied(),
            Some(format!("opening {}", KEPT + 2).as_str())
        );
        fs::remove_file(&log).unwrap();
    }
}
