//! The background process that runs while a game is open.

mod aac;
mod audio;
mod buffer;
mod bytes;
mod capture;
mod clip;
mod clock;
mod com;
mod control;
mod convert;
mod cues;
mod duplication;
mod encoder;
mod foreground;
mod gpu;
mod keys;
mod listen;
#[cfg(test)]
mod memory;
mod programs;
mod recorder;
mod room;
mod saving;
mod session;
mod spill;
mod timeline;
mod tray;
mod watch;

use std::collections::VecDeque;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use echo_core::config::{ClipTarget, Config, Hotkeys, PcAudio};
use echo_core::control::{GAMES_LISTED, OpenGame, PICTURE_PATH, RELOAD, Status};
use echo_core::displays::{self, Shown};
use echo_core::games;
use echo_core::library::{ClipTime, Library, Tidied, claim, free_name};
use echo_core::platform;
use windows::Win32::Foundation::{E_FAIL, HANDLE, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
    WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::SetEvent;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
};
use windows::core::BOOL;

use crate::clock::SECOND;
use crate::control::Control;
use crate::cues::Cue;
use crate::recorder::{Clip, Recorder};
use crate::saving::Saved;
use crate::tray::Tray;
use crate::watch::{Game, Watch};

const USAGE: &str = "usage: echo-recorder          watch for games and record until stopped
       echo-recorder clip     save a clip from the running recorder
       echo-recorder record   start recording the whole session to a file, or stop
       echo-recorder reload   have the running recorder read the settings again
       echo-recorder stop     stop the running recorder
       echo-recorder replace  stop the running recorder and take its place as it goes";

/// Triggers closer together than this make one clip.
const CLIP_COOLDOWN: Duration = Duration::from_secs(1);

/// How often the recorder looks at which app is in front.
const LOOK: Duration = Duration::from_secs(1);

/// How long nothing must have written to an unfinished file for it to have been left behind.
const LEFT_BEHIND: Duration = Duration::from_secs(60 * 60);

/// The stop event, for the console handler, which Windows calls on a thread of its own.
static STOP: AtomicIsize = AtomicIsize::new(0);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => record(false),
        ["replace"] => record(true),
        ["clip"] => signal(control::CLIP),
        ["record"] => signal(control::RECORD),
        ["reload"] => signal(RELOAD),
        ["stop"] => signal(control::STOP),
        _ => Err(USAGE.into()),
    }
}

fn signal(event: &str) -> Result<(), Box<dyn Error>> {
    if control::signal(event)? {
        Ok(())
    } else {
        Err("echo-recorder is not running".into())
    }
}

/// Watches for games and records until stopped. `replace` takes the running recorder's
/// place instead of refusing to start beside it.
fn record(replace: bool) -> Result<(), Box<dyn Error>> {
    // Read first, so a settings file this one cannot use leaves the running one running
    // rather than stopping it for none.
    Config::load(&Config::path())?;
    let mut control = if replace {
        // Its log is the one before's, written on: what follows is this one's.
        let Some(control) = Control::replace()? else {
            println!("--- called off before the recorder before had gone ---");
            return Ok(());
        };
        println!("--- the recorder before has gone; this one takes its place ---");
        control
    } else {
        let Some(control) = Control::claim()? else {
            return Err("echo-recorder is already running".into());
        };
        control
    };
    // Read once the place is taken: the one before may have changed it as it went.
    let mut config = Config::load(&Config::path())?;
    com::enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };

    let mut library = Library::new(&config.library_dir);
    make_folders(&library);
    room::keep(&library, &config.storage);
    // What a recorder that was killed may have left of a buffer on the drive.
    spill::sweep(&config.library_dir);
    tidy(&library);
    let [clip_key, record_key] = hotkeys(&config);
    keys::listen(&[(clip_key, control.clip), (record_key, control.record)])?;
    STOP.store(control.stop.0 as isize, Ordering::Release);
    unsafe { SetConsoleCtrlHandler(Some(on_console_signal), true)? };
    let tray = Tray::show(control.stop);
    cues::set(&config.sounds);

    announce(&config, &library);
    let mut watch = Watch::new();
    watch.hold(!config.recording.switch);
    watch.exclude(&config.games.excluded);
    watch.look();
    let mut session = Session::default();
    if let Err(e) = session.follow(&watch, &config, &library, None) {
        eprintln!("cannot record: {e}");
    }
    control.publish(&session.status(&watch, &config));

    let (clips, saver) = start_saver(Arc::clone(&session.saved));
    let mut last_clip: Option<Instant> = None;
    let mut last_look = Instant::now();
    loop {
        // A session's file starting or ending is heard, whatever started or ended it. One
        // that started by itself has a switch of its own in the settings.
        if let Some((cue, alone)) = cue_for(session.heard, session.recording(), session.whole.keyed)
        {
            if alone {
                cues::play_started_alone();
            } else {
                cues::play(cue);
            }
            session.heard = !session.heard;
        }
        // The events waited on, each known below by its place here. Stop is the second.
        const CLIP: usize = 0;
        const RELOAD: usize = 2;
        const SWITCH: usize = 3;
        const RECORD: usize = 4;
        const SAVED: usize = 5;
        let mut events = vec![
            control.clip,
            control.stop,
            control.reload,
            control.switch,
            control.record,
        ];
        events.extend(session.saved.changed());
        let woken = wait(&events, LOOK.saturating_sub(last_look.elapsed()));
        if last_look.elapsed() >= LOOK || matches!(woken, Wake::Event(CLIP)) {
            last_look = Instant::now();
            // The note lists the open games too, so it is written again whenever they
            // change, whether or not what is recorded did.
            let locked = locked();
            if watch.look()
                || session.display_moved(&watch, &config, locked)
                || session.unlocked(locked)
            {
                if let Err(e) = session.follow(&watch, &config, &library, None) {
                    eprintln!("cannot record: {e}");
                }
                control.publish(&session.status(&watch, &config));
            } else if session.file_gave_out() {
                control.publish(&session.status(&watch, &config));
            }
            if session.mend(&watch, &config, &library) {
                control.publish(&session.status(&watch, &config));
            }
        }
        match woken {
            Wake::Event(CLIP) => {
                if last_clip.is_some_and(|at| at.elapsed() < CLIP_COOLDOWN) {
                    continue;
                }
                last_clip = Some(Instant::now());
                let Some((recorder, target)) = &session.running else {
                    println!("no clip: no game is open, and only games are recorded");
                    continue;
                };
                match recorder.clip() {
                    Ok(clip) if clip.frames.is_empty() => println!("nothing recorded yet"),
                    Ok(clip) => {
                        // Heard as soon as the clip is taken: writing it to a hard drive
                        // takes most of a second. Its sound ends within a sound frame
                        // (21 ms) of its last picture, before the key, so little if any of
                        // the sound played now is in it.
                        cues::play(Cue::ClipSaved);
                        // In a session being recorded whole, the clip is marked too.
                        recorder.bookmark(&clip);
                        // The viewer has a card for it from now until it is saved.
                        let length = u64::try_from(clip.length() / (SECOND / 1000)).unwrap_or(0);
                        let id = session.saved.asked(&target.title, length);
                        let path = library.clip_path(&target.title, &local_time());
                        if clips.send((path, clip, id)).is_err() {
                            session.saved.ended(id);
                        }
                        control.publish(&session.status(&watch, &config));
                    }
                    Err(e) => eprintln!("clip not saved: {e}"),
                }
            }
            // The record key: the whole session to a file from now on, or no longer.
            Wake::Event(RECORD) => {
                session.record_or_stop(&library);
                control.publish(&session.status(&watch, &config));
            }
            Wake::Event(RELOAD) => {
                let changed = match Config::load(&Config::path()) {
                    Ok(changed) if changed != config => changed,
                    Ok(_) => continue,
                    Err(e) => {
                        eprintln!("settings not applied: {e}");
                        continue;
                    }
                };
                // A buffer kept on the drive, in part or whole, moves to the new capture
                // folder's.
                let moved =
                    changed.library_dir != config.library_dir && changed.capture.buffers_on_drive();
                let anew =
                    changed.capture != config.capture || changed.audio != config.audio || moved;
                let old = std::mem::replace(&mut config, changed);
                library = Library::new(&config.library_dir);
                make_folders(&library);
                // A lower limit deletes nothing now: only once the next file is saved.
                room::keep(&library, &config.storage);
                watch.hold(!config.recording.switch);
                // A game excluded is let go of at once, and one no longer excluded is seen
                // now if it is the one in front.
                watch.exclude(&config.games.excluded);
                watch.look();
                // A recording under way stops before starting over with the new settings
                // (DXGI Desktop Duplication refuses a second session on the same monitor
                // in one process); if the new settings cannot start, the old ones resume.
                if let Err(e) = session.follow(&watch, &config, &library, anew.then_some(&old)) {
                    eprintln!("settings not applied: {e}");
                    config.capture = old.capture;
                    config.audio = old.audio;
                }
                keys::rebind(&hotkeys(&config));
                announce(&config, &library);
                // A change of how loud the sounds are is heard as it is made.
                if cues::set(&config.sounds) {
                    cues::sample();
                }
                control.publish(&session.status(&watch, &config));
            }
            // Another of the open games was picked in the viewer.
            Wake::Event(SWITCH) => {
                if watch.play(control.wanted()) {
                    if let Err(e) = session.follow(&watch, &config, &library, None) {
                        eprintln!("cannot record: {e}");
                    }
                    control.publish(&session.status(&watch, &config));
                }
            }
            // A clip's save started or ended.
            Wake::Event(SAVED) => control.publish(&session.status(&watch, &config)),
            Wake::Event(_) | Wake::Failed => break,
            Wake::Messages => pump_messages(),
            Wake::Nothing => {}
        }
    }

    // Mark stopping before hiding the tray icon so a viewer opened straight after Exit
    // waits for teardown to finish instead of taking this process for a running recorder.
    control.mark_stopping();
    // The icon goes at once, whatever stopped the recorder. Its thread is let go of only
    // at the end: Windows signing out waits on it until every file is whole.
    if let Some(tray) = &tray {
        tray.hide();
    }
    // Windows waits only so long for that: a session's file is made whole first.
    if ENDING.load(Ordering::Acquire) {
        session.stop();
        session::finish();
    }
    // Clips already asked for are written before leaving.
    drop(clips);
    let _ = saver.join();
    session.stop();
    // A session being recorded whole has ended with it, and its file is made whole.
    session::finish();
    // Windows may end the process from here.
    FINISHED.tell();
    drop(tray);
    unsafe { MFShutdown()? };
    Ok(())
}

/// Whether the recorder is stopping because Windows is signing out or shutting down.
static ENDING: AtomicBool = AtomicBool::new(false);

/// Told once every file is whole, for a thread holding Windows back from ending the process.
static FINISHED: Finished = Finished::new();

/// How long Windows is held back from ending the process while files are made whole.
/// Windows offers to end it anyway after a few seconds; this only bounds the wait if the
/// run loop never gets there.
const END_PATIENCE: Duration = Duration::from_secs(20);

/// Whether the recorder has finished: every clip and file whole.
struct Finished {
    done: Mutex<bool>,
    told: Condvar,
}

impl Finished {
    const fn new() -> Self {
        Self {
            done: Mutex::new(false),
            told: Condvar::new(),
        }
    }

    fn tell(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.told.notify_all();
    }

    /// Waits until told, or `at_most`. True if told.
    fn wait(&self, at_most: Duration) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, _) = self
            .told
            .wait_timeout_while(done, at_most, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        *done
    }
}

/// Windows is signing out or shutting down, and ends the process once this returns: has
/// the run loop stop, and waits until it has made every file whole. A session's file not
/// finalised is a `.mp4.partial` no player opens. Called on the tray's thread
/// (`WM_ENDSESSION`) or the console's (closed, signed out, shut down).
pub fn end_for_windows() {
    ENDING.store(true, Ordering::Release);
    let _ = unsafe { SetEvent(HANDLE(STOP.load(Ordering::Acquire) as _)) };
    if !FINISHED.wait(END_PATIENCE) {
        eprintln!("Windows ended the recorder before every file was whole");
    }
}

/// The sound for a session's file having started or ended since it was last looked at:
/// `was` then, `is` now. None for a file that ended with another started in its place, as
/// when the recording starts over. With the sound, whether the file started by itself
/// (not `keyed`): that one is switched apart from one the record key starts, as a game
/// opening is not something the user did to the recorder.
fn cue_for(was: bool, is: bool, keyed: bool) -> Option<(Cue, bool)> {
    match (was, is) {
        (false, true) => Some((Cue::RecordingStarted, !keyed)),
        (true, false) => Some((Cue::RecordingEnded, false)),
        _ => None,
    }
}

/// The keys listened for: the clip key, then the record key. The record key is not
/// listened for while it is the clip key too, which then only clips. Where the two are
/// the same keys, one pressed and one held, both are, and the one pressed acts only as
/// its key comes up (`Hotkey::waits_for`): until then it could be either.
fn hotkeys(config: &Config) -> [Option<keys::Heard>; 2] {
    let Hotkeys { clip, record } = config.hotkeys;
    [
        Some((clip, clip.waits_for(record))),
        (record != clip).then_some((record, record.waits_for(clip))),
    ]
}

/// Makes the clip folder's `Clips` and `Recordings`. One that cannot be made (a drive
/// unplugged) is made by the first file saved there, or says why that failed.
fn make_folders(library: &Library) {
    if let Err(e) = library.make_folders() {
        eprintln!(
            "the folders in {} were not made: {e}",
            library.root().display()
        );
    }
}

/// Names or deletes the files among the clips that a recorder or a viewer ended part of the
/// way left there (`Library::tidy`). On a thread of its own: a large library on a slow
/// drive must not hold the first recording up.
fn tidy(library: &Library) {
    let library = library.clone();
    let work = move || {
        for done in library.tidy(LEFT_BEHIND) {
            match done {
                Tidied::Named(path) => {
                    println!("kept {}, which had been left unnamed", path.display());
                }
                Tidied::Removed(path, size) => println!(
                    "deleted {} ({} MB), which was left unfinished",
                    path.display(),
                    size / 1_000_000
                ),
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("tidy".into()).spawn(work) {
        eprintln!("unfinished files were not looked for: {e}");
    }
}

fn announce(config: &Config, library: &Library) {
    println!(
        "{} saves the last {} s under {}",
        config.hotkeys.clip,
        config.capture.clip_seconds,
        library.root().display()
    );
    let heard = hotkeys(config);
    match heard[1] {
        Some((record, _)) => println!(
            "{record} starts recording the whole session to a file, and stops it{}",
            if config.recording.auto {
                "; every game is recorded from when it starts being played"
            } else {
                ""
            }
        ),
        None => println!("no record key: it is set to the clip key"),
    }
    if let Some((pressed, _)) = heard.into_iter().flatten().find(|(_, waits)| *waits) {
        println!("{pressed} is the other key too, held: pressed, it acts as it is let go");
    }
    if !config.recording.switch {
        println!("the game recorded stays the same one until it ends, whichever is in front");
    }
    if !config.games.excluded.is_empty() {
        println!(
            "never taken for a game: {}",
            config.games.excluded.join(", ")
        );
    }
    println!(
        "{}",
        match effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        ) {
            ClipTarget::Game => "recording a game's own window while one is open",
            ClipTarget::Hybrid => {
                "recording a game's own window while one is open, and the whole display \
                 while none is"
            }
            ClipTarget::Desktop => "recording the whole display at all times",
        }
    );
}

/// The capture target this copy of Windows can record: Windows 10 captures via Desktop
/// Duplication (whole display only), so Game only and Hybrid fall back to Entire screen.
fn effective_target(target: ClipTarget, borderless_capture: bool) -> ClipTarget {
    if borderless_capture {
        target
    } else {
        ClipTarget::Desktop
    }
}

/// What a recording is of.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    /// What its clips are filed under: the game's title, or "Desktop".
    title: String,
    /// The one window recorded, and its size then. `None` for the whole display.
    window: Option<isize>,
    size: (i32, i32),
    /// The display recorded whole, where there is no window.
    display: Option<Shown>,
    /// The monitor the game's window is on, tracked only under Desktop Duplication so
    /// moving a game to another monitor follows it.
    monitor: Option<isize>,
    /// The game's process, for recording its sound alone.
    process: Option<u32>,
}

/// The game played, as far as what is recorded goes. In Hybrid a game with no window to
/// record is no game: the whole display is recorded, as with none open, so there is
/// always something to clip, and a session's file that was the game's ends as it does
/// when the game closes. Its process may go on for good after its window has gone.
fn recorded(game: Option<&Game>, target: ClipTarget) -> Option<&Game> {
    game.filter(|game| target != ClipTarget::Hybrid || game.window.is_some())
}

/// Whether the PC is on its lock screen. A display's capture begun there shows only the
/// pointer, black behind it, and goes on so after the PC is unlocked. Unlocked where
/// Windows will not say.
fn locked() -> bool {
    lock_state() == Some(true)
}

/// Whether this session is locked, as Windows says.
fn lock_state() -> Option<bool> {
    let mut data = windows::core::PWSTR::null();
    let mut bytes = 0;
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut data,
            &mut bytes,
        )
    }
    .ok()?;
    if data.is_null() {
        return None;
    }
    let state = (bytes as usize >= size_of::<WTSINFOEXW>()).then(|| {
        let info = unsafe { &*data.0.cast::<WTSINFOEXW>() };
        (info.Level == 1).then_some(unsafe { info.Data.WTSInfoExLevel1.SessionFlags } as u32)
    });
    unsafe { WTSFreeMemory(data.0.cast()) };
    match state.flatten()? {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// Whether a recording of the whole display begun on the lock screen is to start over,
/// now that the PC is unlocked.
fn begun_locked_ends(begun_locked: bool, whole_display: bool, locked: bool) -> bool {
    begun_locked && whole_display && !locked
}

/// Whether what is recorded no longer fits the display there is `now`: the one recorded
/// whole has gone or changed, or one is there again and nothing is recorded. One that has
/// `refused` to start is left to the tries made for it.
fn display_differs(running: Option<&Target>, refused: Option<&Target>, now: Option<Shown>) -> bool {
    if now.is_some() && refused.is_some_and(|target| target.display == now) {
        return false;
    }
    match running {
        Some(target) => target.window.is_none() && target.display != now,
        None => now.is_some(),
    }
}

impl Target {
    /// What to record now, with this game, or no game, being played: nothing where that
    /// is a whole display and none is connected.
    fn now(game: Option<&Game>, config: &Config) -> Option<Self> {
        let target = effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        );
        Self::wanted(game, target)?.on(displays::current(config.capture.monitor))
    }

    /// The same, of `display` where it is of a whole one.
    fn on(self, display: Option<Shown>) -> Option<Self> {
        if self.window.is_some() {
            return Some(self);
        }
        display.map(|display| Self {
            display: Some(display),
            ..self
        })
    }

    /// What the settings say to record with this game, or no game, being played.
    fn wanted(game: Option<&Game>, target: ClipTarget) -> Option<Self> {
        let game = recorded(game, target);
        let whole_display =
            target == ClipTarget::Desktop || (target == ClipTarget::Hybrid && game.is_none());
        if whole_display {
            return Some(Self {
                title: game.map_or_else(|| games::DESKTOP.to_owned(), |game| game.title.clone()),
                window: None,
                size: (0, 0),
                display: None,
                monitor: None,
                process: game.map(|game| game.process),
            });
        }
        let game = game?;
        let window = game.window?;
        let monitor = recorder::uses_desktop_duplication().then(|| {
            unsafe { MonitorFromWindow(HWND(window as _), MONITOR_DEFAULTTONEAREST) }.0 as isize
        });
        Some(Self {
            title: game.title.clone(),
            // A game whose window has gone is not recorded until it shows another.
            window: Some(window),
            size: game.size,
            display: None,
            monitor,
            process: Some(game.process),
        })
    }

    /// Whether a recording of `self` has to start over to become one of `other`.
    fn differs_in_kind(&self, other: &Self, config: &Config) -> bool {
        self.differs_in_kind_for(other, config, platform::supports_process_loopback())
    }

    fn differs_in_kind_for(&self, other: &Self, config: &Config, process_loopback: bool) -> bool {
        self.window != other.window
            || self.size != other.size
            || self.display != other.display
            || self.monitor != other.monitor
            || (process_loopback
                && match config.audio.pc {
                    PcAudio::Off => false,
                    // A game's own track is a recording's from its start, so a game that
                    // opens has it start over. One whose game has gone runs on, that track
                    // silent from there: the buffer holds the game's last moments.
                    PcAudio::All => other.process.is_some() && self.process != other.process,
                    // With or without a game is another sound altogether.
                    PcAudio::Game => self.process != other.process,
                })
    }
}

/// Whether the session is to be written to a file whole, and which game that was decided
/// for. A file holds one game's session.
#[derive(Debug, Default, PartialEq, Eq)]
struct Whole {
    wanted: bool,
    /// It is wanted because the record key was pressed, not because every game is
    /// recorded: a file the key starts is heard starting.
    keyed: bool,
    game: Option<u32>,
}

impl Whole {
    /// Told which game is being played now. True if that is another game than before, or
    /// no game where there was one: a file under way was that one's, and ends. A game that
    /// starts being played is recorded whole when `auto` says every game is, and when it
    /// takes over from a game that was being and is still open (`left_open`): the
    /// recording switches games with the recorder, into a file of the new game's own. A
    /// game that closed took its recording with it.
    fn played(&mut self, game: Option<u32>, auto: bool, left_open: bool) -> bool {
        if game == self.game {
            return false;
        }
        let carried = self.wanted && self.game.is_some() && left_open;
        self.game = game;
        self.wanted = game.is_some() && (auto || carried);
        // One that goes over to this game is still the key's, if it was.
        self.keyed = self.wanted && carried && self.keyed;
        true
    }

    /// The record key was pressed, with a file being written or not: it starts one, or
    /// ends the one there is.
    fn pressed(&mut self, recording: bool) {
        self.wanted = !recording;
        self.keyed = self.wanted;
    }
}

/// How many times a recording whose picture stopped is started again within
/// `RESTART_WINDOW` before it is left stopped: a restart empties the replay buffer and ends
/// a session's file, so one that breaks again and again must not go on doing that.
const RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(10 * 60);

/// The least time between two tries at starting such a recording again: a graphics driver
/// that has reset takes a few seconds to come back, and a try too soon fails.
const RESTART_GAP: Duration = Duration::from_secs(5);

/// When recordings whose picture stopped were tried again, the recent ones.
#[derive(Default)]
struct Restarts(VecDeque<Instant>);

impl Restarts {
    /// Whether another try may be made at `now`, which is then counted.
    fn allow(&mut self, now: Instant) -> bool {
        while self
            .0
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= RESTART_WINDOW)
        {
            self.0.pop_front();
        }
        let spaced = self
            .0
            .back()
            .is_none_or(|last| now.saturating_duration_since(*last) >= RESTART_GAP);
        let allowed = self.0.len() < RESTARTS && spaced;
        if allowed {
            self.0.push_back(now);
        }
        allowed
    }
}

/// The recording under way, if there is one.
#[derive(Default)]
struct Session {
    running: Option<(Recorder, Target)>,
    /// What last refused to start, so it is not tried again every second.
    refused: Option<Target>,
    /// Whether the recording was stopped for its picture having stopped, and is to be
    /// started again when `restarts` allows.
    mending: bool,
    restarts: Restarts,
    /// Whether the recording under way was started with the PC locked, and so is started
    /// over once it is unlocked where it is of the whole display.
    begun_locked: bool,
    whole: Whole,
    /// Whether a file was being written when the sound for one starting or ending was
    /// last played. A file that starts while it was follows another, as when the
    /// recording starts over, and is not heard starting.
    heard: bool,
    /// The clips asked for and not yet saved, shared with the saver's thread.
    saved: Arc<Saved>,
}

impl Session {
    /// Starts, stops or re-aims the recording to match the game being played and the
    /// settings, and the file the session is written to whole with it. `fallback` (`Some`
    /// on a settings reload) forces a recording under way to start over and names the old
    /// settings to fall back to if the new ones cannot start. True if what is recorded
    /// changed.
    fn follow(
        &mut self,
        watch: &Watch,
        config: &Config,
        library: &Library,
        fallback: Option<&Config>,
    ) -> windows::core::Result<bool> {
        let aimed = self.aim(watch, config, fallback);
        let target = effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        );
        let game = recorded(watch.game(), target).map(|game| game.process);
        let left_open = self.whole.game.is_some_and(|left| watch.is_open(left));
        if self.whole.played(game, config.recording.auto, left_open)
            && let Some((recorder, _)) = &mut self.running
        {
            // The recording may be the same one, with another game or none in it now
            // (the whole display): the file was the last game's.
            recorder.end_recording();
        }
        self.keep_file(library);
        aimed
    }

    /// Has the session written to a file exactly while that is wanted and something is
    /// being recorded. A recording that started over has no file yet, and gets a new one.
    fn keep_file(&mut self, library: &Library) {
        let Some((recorder, target)) = &mut self.running else {
            return;
        };
        match (self.whole.wanted, recorder.recording().is_some()) {
            (true, false) => {
                // The name is held from now: the file itself is made at the first keyframe,
                // and another begun meanwhile in the same second must not be given it.
                let wanted = library.recording_path(&target.title, &local_time());
                let path = claim(&wanted).unwrap_or_else(|e| {
                    // The file's own writer then fails to make it, and says so.
                    eprintln!("no name could be held for {}: {e}", wanted.display());
                    free_name(&wanted)
                });
                println!("recording the session to {}", path.display());
                // One that is about to be heard starting holds off until that sound is
                // over, so the sound is not in it.
                let hold = if self.heard {
                    None
                } else {
                    cues::started_takes(!self.whole.keyed)
                };
                recorder.record(&path, hold);
            }
            (false, true) => {
                recorder.end_recording();
            }
            _ => {}
        }
    }

    /// The record key: starts writing the session to a file, or ends the file.
    fn record_or_stop(&mut self, library: &Library) {
        let Some((recorder, _)) = &self.running else {
            println!("no recording: no game is open, and only games are recorded");
            return;
        };
        self.whole.pressed(recorder.recording().is_some());
        self.keep_file(library);
    }

    /// Whether the session is being written to a file.
    fn recording(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|(recorder, _)| recorder.recording().is_some())
    }

    /// Whether the session's file has stopped being written by itself, which its thread
    /// has said why. It is not started again until asked for.
    fn file_gave_out(&mut self) -> bool {
        let Some((recorder, _)) = &mut self.running else {
            return false;
        };
        if !recorder.recording_gave_out() {
            return false;
        }
        recorder.end_recording();
        self.whole.wanted = false;
        true
    }

    /// Whether the display recorded whole, or to be, is another than it was, for `follow`
    /// to go over to: one switched off leaves the recording on its last picture for good.
    /// With no display connected nothing is recorded until one is. Asked once a look; a
    /// change while the PC is `locked` waits for it to be unlocked, as monitors coming on
    /// do while the lock screen is up.
    fn display_moved(&self, watch: &Watch, config: &Config, locked: bool) -> bool {
        if locked {
            return false;
        }
        let target = effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        );
        if Target::wanted(watch.game(), target).is_none_or(|wanted| wanted.window.is_some()) {
            return false;
        }
        let now = displays::current(config.capture.monitor);
        let running = self.running.as_ref().map(|(_, target)| target);
        let moved = display_differs(running, self.refused.as_ref(), now);
        if moved {
            println!(
                "{}",
                match (running, now) {
                    (_, None) => "the display has gone: nothing is recorded until one is back",
                    (None, _) => "a display is there to record",
                    _ => "the display to record changed",
                }
            );
        }
        moved
    }

    /// Stops a recording of the whole display that was begun on the lock screen, now that
    /// the PC is no longer `locked`, for `follow` to start it again: its picture would stay
    /// black. Asked once a look; true if it was stopped.
    fn unlocked(&mut self, locked: bool) -> bool {
        let whole_display = self
            .running
            .as_ref()
            .is_some_and(|(_, target)| target.window.is_none());
        if !begun_locked_ends(self.begun_locked, whole_display, locked) {
            return false;
        }
        self.begun_locked = false;
        if let Some((_, target)) = &self.running {
            println!("the PC was unlocked: {} is recorded again", target.title);
        }
        self.stop()
    }

    /// Starts the recording over when its picture has stopped coming (`Recorder::stalled`:
    /// a graphics driver that reset, an encoder that failed), as a window that changes
    /// size does: the replay buffer starts empty and a session's file ends and begins
    /// again. The broken one is stopped first, and tried again at once and on later looks
    /// as `Restarts` allows: at least `RESTART_GAP` apart, at most `RESTARTS` in
    /// `RESTART_WINDOW`. Meanwhile nothing is recorded, and the note the viewer reads says
    /// so. Another game or window wanted is started as ever. A display whose resolution
    /// changed, or that was turned (`Recorder::display_changed`, on Windows 10), is no
    /// fault: its recording starts over at once and is not counted as a try. Asked once a
    /// look; true if what is recorded changed.
    fn mend(&mut self, watch: &Watch, config: &Config, library: &Library) -> bool {
        let mut changed = false;
        let mut display_changed = false;
        if let Some((recorder, target)) = &mut self.running {
            if !recorder.stalled() {
                self.mending = false;
                return false;
            }
            display_changed = recorder.display_changed();
            if display_changed {
                println!("the display of {} changed", target.title);
            } else {
                eprintln!("the recording of {} stopped making pictures", target.title);
            }
            // Not started again by the look but by the tries below.
            let target = target.clone();
            self.stop();
            self.refused = Some(target);
            self.mending = true;
            changed = true;
        }
        if !self.mending {
            return changed;
        }
        // Nothing to record any longer (the game closed, the display went): nothing to
        // start again, and nothing refused once there is.
        if Target::now(watch.game(), config).is_none() {
            self.mending = false;
            self.refused = None;
            return changed;
        }
        if !display_changed && !self.restarts.allow(Instant::now()) {
            return changed;
        }
        println!("starting the recording again");
        self.refused = None;
        if let Err(e) = self.follow(watch, config, library, None) {
            eprintln!("cannot record: {e}");
        }
        self.mending = self.running.is_none();
        true
    }

    /// Starts, stops or re-aims the recording itself.
    fn aim(
        &mut self,
        watch: &Watch,
        config: &Config,
        fallback: Option<&Config>,
    ) -> windows::core::Result<bool> {
        let anew = fallback.is_some();
        let Some(wanted) = Target::now(watch.game(), config) else {
            return Ok(self.stop());
        };
        if let Some((recorder, now)) = &mut self.running
            && !anew
            && !now.differs_in_kind(&wanted, config)
        {
            if now.process.is_some() && wanted.process.is_none() {
                recorder.game_closed();
            }
            let renamed = now.title != wanted.title;
            *now = wanted;
            return Ok(renamed);
        }
        let whole_display = wanted.window.is_none();
        let mut started = false;
        let aimed = replace_unless_refused(
            &mut self.running,
            &mut self.refused,
            wanted,
            config,
            fallback,
            stop_recording,
            |cfg, target, resumed| {
                let recorder = start(cfg, target)?;
                if resumed {
                    println!("recording {} again: {}", target.title, recorder.describe());
                } else {
                    println!("recording {}: {}", target.title, recorder.describe());
                    println!("sound: {}", recorder.sound());
                }
                started = true;
                Ok(recorder)
            },
        );
        if started {
            self.begun_locked = locked();
        }
        // A display just switched on may not be ready to be recorded: it is tried again as
        // a recording whose picture stopped is.
        if aimed.is_err() && whole_display && self.running.is_none() {
            self.mending = true;
        }
        aimed
    }

    /// Stops the recording. True if there was one.
    fn stop(&mut self) -> bool {
        let Some((recorder, target)) = self.running.take() else {
            return false;
        };
        stop_recording(recorder, &target);
        true
    }

    /// The note the viewer reads. With nothing being recorded, `app` and `recording` are
    /// empty. The games open are listed whether or not one is being recorded, the ones
    /// last in front if there are more than fit.
    fn status(&self, watch: &Watch, config: &Config) -> Status {
        let (app, recording, whole_display, session) =
            self.running
                .as_ref()
                .map_or_else(Default::default, |(recorder, target)| {
                    (
                        target.title.clone(),
                        recorder.describe(),
                        target.window.is_none(),
                        recorder.recording().is_some(),
                    )
                });
        // The game as the recording sees it, so the note never names a game beside a
        // display recorded in place of one that has no window.
        let target = effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        );
        let played = recorded(watch.game(), target);
        Status {
            app,
            recording,
            whole_display,
            session,
            game: played.map(|game| game.process),
            logo: played.map_or_else(Vec::new, |game| {
                game.logo
                    .iter()
                    .map(|file| file.to_string_lossy().into_owned())
                    .filter(|file| file.chars().count() <= PICTURE_PATH)
                    .collect()
            }),
            art: played
                .and_then(|game| game.art.as_ref())
                .map(|file| file.to_string_lossy().into_owned())
                .filter(|file| file.chars().count() <= PICTURE_PATH)
                .unwrap_or_default(),
            config: Status::settings(config),
            games: watch
                .listed(GAMES_LISTED)
                .into_iter()
                .map(|game| OpenGame {
                    process: game.process,
                    title: game.title.clone(),
                })
                .collect(),
            saving: self.saved.listed(),
        }
    }
}

/// Logs the finished recording's frame counts and stops it.
fn stop_recording(recorder: Recorder, target: &Target) {
    let stats = recorder.stats();
    println!(
        "stopped recording {}: {} frames recorded, {} of them a still screen repeated, \
         {} skipped, {} failed",
        target.title,
        stats.encoded.load(Ordering::Relaxed),
        stats.repeated.load(Ordering::Relaxed),
        stats.skipped.load(Ordering::Relaxed),
        stats.failed.load(Ordering::Relaxed),
    );
    recorder.stop();
}

/// Has `wanted` recorded in place of whatever is (`replace_recording`), unless it is what
/// last `refused` to start and the settings have not been read `anew` since (a `fallback`
/// is given). True if a recording of it began.
///
/// What will not start is remembered whether or not the last recording was begun again in
/// its place: wanted on every look, it would otherwise stop that one, and empty its
/// buffer, every second. A change of settings that fails has gone back to the settings
/// before, under which what is wanted is what is recorded, and refuses nothing.
fn replace_unless_refused<R, E>(
    running: &mut Option<(R, Target)>,
    refused: &mut Option<Target>,
    wanted: Target,
    config: &Config,
    fallback: Option<&Config>,
    stop: impl FnMut(R, &Target),
    begin: impl FnMut(&Config, &Target, bool) -> Result<R, E>,
) -> Result<bool, E> {
    let anew = fallback.is_some();
    if !anew && refused.as_ref() == Some(&wanted) {
        return Ok(false);
    }
    match replace_recording(running, wanted.clone(), config, fallback, stop, begin) {
        Ok(()) => {
            *refused = None;
            Ok(true)
        }
        Err(e) => {
            if !anew || running.is_none() {
                *refused = Some(wanted);
            }
            Err(e)
        }
    }
}

/// Replaces any running recording with a fresh one for `wanted` under `config`. Always
/// stops the running recording first (DXGI Desktop Duplication refuses two sessions on
/// the same monitor in one process, and stopping first avoids holding two encoders at
/// once); if starting the new one fails, restarts the previous target under `fallback`
/// (or `config` when none is given).
fn replace_recording<R, E>(
    running: &mut Option<(R, Target)>,
    wanted: Target,
    config: &Config,
    fallback: Option<&Config>,
    mut stop: impl FnMut(R, &Target),
    mut begin: impl FnMut(&Config, &Target, bool) -> Result<R, E>,
) -> Result<(), E> {
    let last = running.take().map(|(recorder, target)| {
        stop(recorder, &target);
        target
    });
    match begin(config, &wanted, false) {
        Ok(recorder) => {
            *running = Some((recorder, wanted));
            Ok(())
        }
        Err(e) => {
            if let Some(last) = last
                && let Ok(recorder) = begin(fallback.unwrap_or(config), &last, true)
            {
                *running = Some((recorder, last));
            }
            Err(e)
        }
    }
}

enum Wake {
    /// The event at this index was set.
    Event(usize),
    /// The thread's message queue has something in it.
    Messages,
    /// The time ran out.
    Nothing,
    Failed,
}

fn wait(events: &[HANDLE], at_most: Duration) -> Wake {
    let woken = unsafe {
        MsgWaitForMultipleObjects(Some(events), false, at_most.as_millis() as u32, QS_ALLINPUT)
    };
    if woken == WAIT_TIMEOUT {
        return Wake::Nothing;
    }
    match woken.0.checked_sub(WAIT_OBJECT_0.0) {
        Some(index) if (index as usize) < events.len() => Wake::Event(index as usize),
        Some(index) if index as usize == events.len() => Wake::Messages,
        _ => Wake::Failed,
    }
}

fn pump_messages() {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
    }
}

/// Ctrl+C, or the console window closing. Windows ends the process once this returns from
/// the console closing, or the user signing out or shutting down, so for those it waits
/// until every file is whole.
unsafe extern "system" fn on_console_signal(kind: u32) -> BOOL {
    if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
        let _ = unsafe { SetEvent(HANDLE(STOP.load(Ordering::Acquire) as _)) };
    } else {
        end_for_windows();
    }
    true.into()
}

/// Starts recording `target` as the settings say. A display that has gone since is not
/// recorded, nor another in its place.
fn start(config: &Config, target: &Target) -> windows::core::Result<Recorder> {
    if target.display.is_some() && target.display != displays::current(config.capture.monitor) {
        return Err(windows::core::Error::new(
            E_FAIL,
            "the display to record has gone",
        ));
    }
    Recorder::start(
        &config.capture,
        &config.audio,
        target.window.map(|window| HWND(window as _)),
        target.process,
        &config.library_dir,
    )
}

/// Saves each clip sent, one after another, with the number `saved` lists it by, and
/// takes it off that list once its save has ended, however it ended. Writing a clip takes
/// a moment, so it happens off the thread that hears the hotkey.
fn start_saver(saved: Arc<Saved>) -> (Sender<(PathBuf, Clip, u64)>, JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel::<(PathBuf, Clip, u64)>();
    let thread = std::thread::Builder::new()
        .name("clip saver".into())
        .spawn(move || {
            com::enter_apartment();
            for (path, clip, id) in receiver {
                match save(&path, &clip, |file| saved.started(id, file)) {
                    Ok((line, written)) => {
                        println!("{line}");
                        // It has its name by now, so the viewer's look at the folders as the
                        // card goes finds it.
                        saved.ended(id);
                        room::make_room(&written);
                    }
                    Err(e) => {
                        saved.ended(id);
                        eprintln!("clip not saved to {}: {e}", path.display());
                    }
                }
            }
        })
        .expect("spawning a thread");
    (sender, thread)
}

/// The name is held here (`claim`), when the clip before it is already written, so two
/// clips saved in the same second, or a clip and a recording begun in it, do not take the
/// same one; `started` is told it. Gives what to print, and where the clip was put.
fn save(
    path: &Path,
    clip: &Clip,
    started: impl FnOnce(&Path),
) -> Result<(String, PathBuf), Box<dyn Error>> {
    if clip.frames.is_empty() {
        return Err("nothing recorded".into());
    }
    let claimed = claim(path)?;
    started(&claimed);
    let written = clip.write(&claimed)?;
    let line = format!(
        "saved {} ({:.1} s, {} MB, {})",
        written.path.display(),
        written.duration as f64 / SECOND as f64,
        std::fs::metadata(&written.path)?.len() / 1_000_000,
        match written.sound_tracks {
            0 => "no sound".to_owned(),
            1 => "1 sound track".to_owned(),
            tracks => format!("{tracks} sound tracks"),
        },
    );
    Ok((line, written.path))
}

fn local_time() -> ClipTime {
    let now = unsafe { GetLocalTime() };
    ClipTime {
        year: now.wYear,
        month: now.wMonth,
        day: now.wDay,
        hour: now.wHour,
        minute: now.wMinute,
        second: now.wSecond,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_file_starting_or_ending_has_a_sound() {
        assert_eq!(
            cue_for(false, true, true),
            Some((Cue::RecordingStarted, false))
        );
        assert_eq!(
            cue_for(true, false, true),
            Some((Cue::RecordingEnded, false))
        );
        // Nothing while none is written, and nothing while one goes on being written,
        // which is also how one ending with another started in its place looks.
        assert_eq!(cue_for(false, false, true), None);
        assert_eq!(cue_for(true, true, true), None);
        // One that started by itself says so, for the switch of its own, and ends as
        // any does.
        assert_eq!(
            cue_for(false, true, false),
            Some((Cue::RecordingStarted, true))
        );
        assert_eq!(
            cue_for(true, false, false),
            Some((Cue::RecordingEnded, false))
        );
    }

    #[test]
    fn windows_is_held_back_until_the_recorder_has_finished_and_no_longer() {
        // Told from another thread, as the run loop tells the tray's: the wait ends then.
        let finished = std::sync::Arc::new(Finished::new());
        let began = Instant::now();
        let teller = std::sync::Arc::clone(&finished);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            teller.tell();
        });
        assert!(finished.wait(END_PATIENCE));
        assert!(began.elapsed() < END_PATIENCE);
        thread.join().unwrap();
        // Told already, it does not wait; never told, it gives up.
        assert!(finished.wait(Duration::ZERO));
        assert!(!Finished::new().wait(Duration::from_millis(50)));
    }

    #[test]
    fn a_recording_that_keeps_breaking_is_started_again_only_so_often() {
        let start = Instant::now();
        let mut restarts = Restarts::default();
        let minute = Duration::from_secs(60);
        assert!(restarts.allow(start));
        // A try that failed is tried again, but not at once: the driver needs a moment.
        assert!(!restarts.allow(start + Duration::from_secs(1)));
        assert!(!restarts.allow(start + RESTART_GAP - Duration::from_millis(1)));
        assert!(restarts.allow(start + minute));
        assert!(restarts.allow(start + minute * 2));
        assert!(
            !restarts.allow(start + minute * 3),
            "a fourth within ten minutes"
        );
        assert!(!restarts.allow(start + minute * 9));
        // Ten minutes after the first, there is room for one again.
        assert!(restarts.allow(start + RESTART_WINDOW));
        assert!(!restarts.allow(start + RESTART_WINDOW));
    }

    #[test]
    fn only_the_record_key_makes_a_file_the_keys() {
        let mut whole = Whole::default();
        // Every game recorded: the game's file is the setting's.
        whole.played(Some(7), true, false);
        assert!(whole.wanted && !whole.keyed);
        // Ended with the key and started again with it, it is the key's.
        whole.pressed(true);
        assert!(!whole.wanted && !whole.keyed);
        whole.pressed(false);
        assert!(whole.wanted && whole.keyed);
        // It stays the key's when it goes over to a game that takes over, and the next
        // game's, started by the setting once this one has closed, is not.
        whole.played(Some(8), true, true);
        assert!(whole.wanted && whole.keyed);
        whole.played(Some(9), true, false);
        assert!(whole.wanted && !whole.keyed);
        whole.played(None, true, false);
        assert!(!whole.wanted && !whole.keyed);
    }

    #[test]
    fn the_clip_target_decides_what_is_recorded() {
        let game = Game::for_test(7, "Wardogs", Some(99));
        let of = |game: Option<&Game>, target| {
            Target::wanted(game, target).map(|wanted| (wanted.title, wanted.window))
        };
        let window = Some(("Wardogs".to_owned(), Some(99)));
        let display = |title: &str| Some((title.to_owned(), None));

        // Game only: the game's window, and nothing without a game.
        assert_eq!(of(Some(&game), ClipTarget::Game), window);
        assert_eq!(of(None, ClipTarget::Game), None);
        // Hybrid: the game's window, and the whole display without a game.
        assert_eq!(of(Some(&game), ClipTarget::Hybrid), window);
        assert_eq!(of(None, ClipTarget::Hybrid), display("Desktop"));
        // Desktop: the whole display always, filed under the game while one is open.
        assert_eq!(of(Some(&game), ClipTarget::Desktop), display("Wardogs"));
        assert_eq!(of(None, ClipTarget::Desktop), display("Desktop"));
    }

    #[test]
    fn every_game_is_recorded_whole_only_when_the_settings_say_so() {
        let mut whole = Whole::default();
        // No game yet, then one: recorded from when it starts being played.
        assert!(!whole.played(None, true, false));
        assert!(whole.played(Some(7), true, false));
        assert!(whole.wanted);
        // The same game a second later changes nothing, whatever the setting is now.
        assert!(!whole.played(Some(7), false, true));
        assert!(whole.wanted);
        // It closes: its file ends, and nothing is recorded with no game.
        assert!(whole.played(None, true, false));
        assert!(!whole.wanted);
        // With the setting off a game is not recorded until the key is pressed.
        assert!(whole.played(Some(8), false, false));
        assert!(!whole.wanted);
    }

    #[test]
    fn the_record_key_starts_a_file_and_ends_it() {
        let mut whole = Whole::default();
        whole.played(Some(7), false, false);
        whole.pressed(false);
        assert!(whole.wanted);
        whole.pressed(true);
        assert!(!whole.wanted);
        // A game recorded by the setting is stopped by the key, and stays stopped.
        whole.played(Some(8), true, true);
        whole.pressed(true);
        assert!(!whole.wanted);
        assert!(!whole.played(Some(8), true, true));
        assert!(!whole.wanted);
    }

    #[test]
    fn a_recording_goes_over_to_a_game_that_takes_over() {
        let mut whole = Whole::default();
        whole.played(Some(7), false, false);
        whole.pressed(false);
        // Another game takes over from the one recorded, which is still open: it is
        // another session, in a file of its own, and the recording goes over to it.
        assert!(whole.played(Some(8), false, true));
        assert!(whole.wanted);
        // The game recorded closes with another still open, which is then the game
        // played: the recording has ended with its game.
        assert!(whole.played(Some(9), false, false));
        assert!(!whole.wanted);
        // Unless every game is recorded, as any that starts being played is.
        whole.pressed(false);
        assert!(whole.played(Some(10), true, false));
        assert!(whole.wanted);
        // It ends when no game is played, whatever is still open.
        assert!(whole.played(None, true, true));
        assert!(!whole.wanted);
        // A game that was not being recorded leaves the next unrecorded too, and a
        // recording of no game (the whole display, by the key) is not taken into a game.
        assert!(whole.played(Some(11), false, false));
        assert!(whole.played(Some(12), false, true));
        assert!(!whole.wanted);
        whole.played(None, false, true);
        whole.pressed(false);
        assert!(whole.played(Some(13), false, false));
        assert!(!whole.wanted);
    }

    #[test]
    fn the_record_key_is_not_heard_while_it_is_the_clip_key() {
        let mut config = Config::default();
        let (clip, record) = (config.hotkeys.clip, config.hotkeys.record);
        assert_eq!(
            hotkeys(&config),
            [Some((clip, false)), Some((record, false))]
        );
        config.hotkeys.record = clip;
        assert_eq!(hotkeys(&config), [Some((clip, false)), None]);
        config.hotkeys = Hotkeys {
            clip: clip.held(),
            record: clip.held(),
        };
        assert_eq!(hotkeys(&config), [Some((clip.held(), false)), None]);
        // The same keys pressed for one and held for the other are both heard, and
        // the one pressed waits for its key to come up.
        config.hotkeys = Hotkeys {
            clip,
            record: clip.held(),
        };
        assert_eq!(
            hotkeys(&config),
            [Some((clip, true)), Some((clip.held(), false))]
        );
        config.hotkeys = Hotkeys {
            clip: clip.held(),
            record: clip,
        };
        assert_eq!(
            hotkeys(&config),
            [Some((clip.held(), false)), Some((clip, true))]
        );
    }

    #[test]
    fn a_game_with_no_window_is_not_recorded() {
        let game = Game::for_test(7, "Wardogs", None);
        // Game only: nothing, until it shows another window.
        assert_eq!(Target::wanted(Some(&game), ClipTarget::Game), None);
        assert_eq!(recorded(Some(&game), ClipTarget::Game), Some(&game));
        // Hybrid: the whole display, exactly as with no game open, and it is no game for a
        // session's file either.
        assert_eq!(
            Target::wanted(Some(&game), ClipTarget::Hybrid),
            Target::wanted(None, ClipTarget::Hybrid)
        );
        assert_eq!(recorded(Some(&game), ClipTarget::Hybrid), None);
        // Entire screen: the display under the game's name, as with a window.
        let screen = Target::wanted(Some(&game), ClipTarget::Desktop).unwrap();
        assert_eq!(
            (screen.title.as_str(), screen.process),
            ("Wardogs", Some(7))
        );
        // With a window it is the game in Hybrid too.
        let shown = Game::for_test(7, "Wardogs", Some(99));
        assert_eq!(recorded(Some(&shown), ClipTarget::Hybrid), Some(&shown));
    }

    #[test]
    fn windows_10_capture_target_falls_back_to_entire_screen() {
        assert_eq!(
            effective_target(ClipTarget::Game, false),
            ClipTarget::Desktop
        );
        assert_eq!(
            effective_target(ClipTarget::Hybrid, false),
            ClipTarget::Desktop
        );
        assert_eq!(
            effective_target(ClipTarget::Desktop, false),
            ClipTarget::Desktop
        );
        assert_eq!(effective_target(ClipTarget::Game, true), ClipTarget::Game);
        assert_eq!(
            effective_target(ClipTarget::Hybrid, true),
            ClipTarget::Hybrid
        );
        assert_eq!(
            effective_target(ClipTarget::Desktop, true),
            ClipTarget::Desktop
        );
    }

    #[test]
    fn in_hybrid_a_session_file_ends_when_its_game_has_no_window() {
        let shown = Game::for_test(7, "Wardogs", Some(99));
        let gone = Game::for_test(7, "Wardogs", None);
        let process = |game: &Game, target| recorded(Some(game), target).map(|game| game.process);
        let mut whole = Whole::default();
        whole.played(process(&shown, ClipTarget::Hybrid), false, false);
        whole.pressed(false);
        assert!(whole.wanted);
        // Its window goes while its process stays: the display recorded in its place is
        // not written to the game's file, or to one of its own.
        assert!(whole.played(process(&gone, ClipTarget::Hybrid), false, true));
        assert!(!whole.wanted);
        // The record key then records the display, as with no game open.
        whole.pressed(false);
        assert!(whole.wanted && whole.game.is_none());
        whole.pressed(true);
        // Its next window is a game starting to be played: recorded when every game is,
        // and not otherwise, though the key had started the file that ended.
        assert!(whole.played(process(&shown, ClipTarget::Hybrid), false, false));
        assert!(!whole.wanted);
        whole.played(process(&gone, ClipTarget::Hybrid), false, true);
        assert!(whole.played(process(&shown, ClipTarget::Hybrid), true, false));
        assert!(whole.wanted && !whole.keyed);
        // Game only keeps the game through it: its file starts again with its next window.
        let mut whole = Whole::default();
        whole.played(process(&shown, ClipTarget::Game), false, false);
        whole.pressed(false);
        assert!(!whole.played(process(&gone, ClipTarget::Game), false, true));
        assert!(whole.wanted);
    }

    #[test]
    fn a_recording_starts_over_only_when_it_must() {
        let config = Config::default();
        let game_sound = Config {
            audio: echo_core::config::Audio {
                pc: PcAudio::Game,
                ..config.audio.clone()
            },
            ..config.clone()
        };
        let no_pc_sound = Config {
            audio: echo_core::config::Audio {
                pc: PcAudio::Off,
                ..config.audio.clone()
            },
            ..config.clone()
        };
        let alone = Target::wanted(None, ClipTarget::Desktop).unwrap();
        let game = Game::for_test(7, "Wardogs", Some(99));
        let with_game = Target::wanted(Some(&game), ClipTarget::Desktop).unwrap();
        // With PC audio on (All or Game Only) and per-process loopback available, a game
        // opening starts the recording over so its isolated game track is recorded; with
        // PC audio off, or without per-process loopback (Windows 10), the whole display goes on.
        assert!(alone.differs_in_kind_for(&with_game, &config, true));
        assert!(alone.differs_in_kind_for(&with_game, &game_sound, true));
        assert!(!alone.differs_in_kind_for(&with_game, &no_pc_sound, true));
        assert!(!alone.differs_in_kind_for(&with_game, &config, false));
        assert!(!alone.differs_in_kind_for(&with_game, &game_sound, false));
        // The game closing leaves a recording of everything running, and what it has
        // kept: only the game's sound alone has to start over, for the PC's.
        assert!(!with_game.differs_in_kind_for(&alone, &config, true));
        assert!(with_game.differs_in_kind_for(&alone, &game_sound, true));
        assert!(!with_game.differs_in_kind_for(&alone, &no_pc_sound, true));
        assert!(!with_game.differs_in_kind_for(&alone, &config, false));
        // Another game taking over has a track of its own to be given.
        let other = Game::for_test(8, "Another", Some(98));
        let with_other = Target::wanted(Some(&other), ClipTarget::Desktop).unwrap();
        assert!(with_game.differs_in_kind_for(&with_other, &config, true));
        assert!(!with_game.differs_in_kind_for(&with_other, &config, false));
        // From the whole display to one window is a different picture.
        let window = Target::wanted(Some(&game), ClipTarget::Hybrid).unwrap();
        assert!(alone.differs_in_kind_for(&window, &config, true));
        assert!(alone.differs_in_kind_for(&window, &config, false));
    }

    #[test]
    fn a_display_begun_on_the_lock_screen_starts_over_once_unlocked() {
        // Begun locked: kept while locked, started over once unlocked.
        assert!(!begun_locked_ends(true, true, true));
        assert!(begun_locked_ends(true, true, false));
        // Begun unlocked, or of a game's window: left alone.
        assert!(!begun_locked_ends(false, true, false));
        assert!(!begun_locked_ends(true, false, false));
    }

    #[test]
    #[ignore = "needs a signed-in, unlocked desktop session"]
    fn whether_the_pc_is_locked_is_read() {
        // The tests run with someone signed in and the PC unlocked.
        assert_eq!(lock_state(), Some(false));
    }

    #[test]
    fn a_display_recorded_whole_is_followed_as_it_goes_and_comes_back() {
        let shown = |handle| {
            Some(Shown {
                handle,
                width: 2560,
                height: 1440,
            })
        };
        let whole = |display| {
            Target::wanted(None, ClipTarget::Hybrid)
                .unwrap()
                .on(display)
        };
        let (first, second) = (whole(shown(1)).unwrap(), whole(shown(2)).unwrap());
        let config = Config::default();

        // Still there: the recording runs on.
        assert!(!display_differs(Some(&first), None, shown(1)));
        // Switched off with another on, that one is recorded, and the first again once it
        // is the one the settings mean.
        assert!(display_differs(Some(&first), None, shown(2)));
        assert!(first.differs_in_kind_for(&second, &config, true));
        assert!(display_differs(Some(&second), None, shown(1)));
        // With none on there is nothing to record, and nothing to do until one is back.
        assert!(display_differs(Some(&first), None, None));
        assert_eq!(whole(None), None);
        assert!(!display_differs(None, None, None));
        assert!(display_differs(None, None, shown(1)));
        // At another resolution it is another picture.
        let smaller = Some(Shown {
            handle: 1,
            width: 1920,
            height: 1080,
        });
        assert!(display_differs(Some(&first), None, smaller));
        // One that would not start is not asked for on every look, and one that replaces
        // it is.
        assert!(!display_differs(None, Some(&first), shown(1)));
        assert!(!display_differs(Some(&second), Some(&first), shown(1)));
        assert!(display_differs(None, Some(&first), shown(2)));

        // A game's window is recorded wherever the displays are.
        let game = Game::for_test(7, "Wardogs", Some(99));
        let window = Target::wanted(Some(&game), ClipTarget::Hybrid).unwrap();
        assert!(!display_differs(Some(&window), None, shown(1)));
        assert_eq!(window.clone().on(None), Some(window));
    }

    /// A window that will not be recorded is asked for once, not on every look: each try
    /// stops the recording in its place and empties its buffer.
    #[test]
    fn what_will_not_start_is_not_tried_again_over_the_recording_in_its_place() {
        use std::cell::Cell;

        let config = Config::default();
        let desktop = Target::wanted(None, ClipTarget::Desktop).unwrap();
        let game = Target {
            title: "A Game".to_owned(),
            window: Some(7),
            size: (1920, 1080),
            display: None,
            monitor: None,
            process: Some(4242),
        };
        let stops = Cell::new(0);
        let mut running = Some(("first", desktop.clone()));
        let mut refused = None;
        let look = |running: &mut Option<(&'static str, Target)>,
                    refused: &mut Option<Target>,
                    wanted: &Target,
                    fallback: Option<&Config>| {
            replace_unless_refused(
                running,
                refused,
                wanted.clone(),
                &config,
                fallback,
                |_, _| stops.set(stops.get() + 1),
                |_, target, resumed| match (target.window, resumed) {
                    (Some(_), _) => Err("no such window"),
                    (None, true) => Ok("again"),
                    (None, false) => Ok("anew"),
                },
            )
        };

        // The first look tries it, and the display's recording is begun again.
        assert_eq!(
            look(&mut running, &mut refused, &game, None),
            Err("no such window")
        );
        assert_eq!(running, Some(("again", desktop.clone())));
        assert_eq!(refused, Some(game.clone()));
        assert_eq!(stops.get(), 1);
        // Every look after leaves that recording, and what it has kept, alone.
        for _ in 0..5 {
            assert_eq!(look(&mut running, &mut refused, &game, None), Ok(false));
        }
        assert_eq!(stops.get(), 1);
        // The window at another size is another thing to try.
        let resized = Target {
            size: (1280, 720),
            ..game.clone()
        };
        assert!(look(&mut running, &mut refused, &resized, None).is_err());
        assert_eq!(stops.get(), 2);
        // With nothing recorded it is remembered too, and settings read anew try it again.
        let mut nothing = None;
        assert!(look(&mut nothing, &mut refused, &game, None).is_err());
        assert_eq!(refused, Some(game.clone()));
        assert_eq!(look(&mut nothing, &mut refused, &game, None), Ok(false));
        assert!(look(&mut nothing, &mut refused, &game, Some(&config)).is_err());
        // What starts is refused no longer.
        assert_eq!(look(&mut nothing, &mut refused, &desktop, None), Ok(true));
        assert_eq!(refused, None);
    }

    #[test]
    fn reloading_settings_stops_the_old_recording_before_starting_the_new() {
        use std::cell::{Cell, RefCell};

        use echo_core::config::Codec;

        let desktop = Target::wanted(None, ClipTarget::Desktop).unwrap();
        let old = Config::default();
        let mut new = Config::default();
        new.capture.codec = Codec::H264;

        // Mirrors DXGI Desktop Duplication: starting a second recording while one is still
        // active in the same process fails.
        let active = Cell::new(true);
        let events = RefCell::new(Vec::new());
        let mut running = Some((Codec::H265, desktop.clone()));

        let applied = replace_recording(
            &mut running,
            desktop.clone(),
            &new,
            Some(&old),
            |codec, _| {
                assert!(active.replace(false));
                events.borrow_mut().push(format!("stop {codec}"));
            },
            |cfg, _, resumed| {
                if active.get() {
                    return Err("desktop duplication already held");
                }
                active.set(true);
                events.borrow_mut().push(format!(
                    "{} {}",
                    if resumed { "resume" } else { "start" },
                    cfg.capture.codec
                ));
                Ok(cfg.capture.codec)
            },
        );
        assert_eq!(applied, Ok(()));
        assert_eq!(*events.borrow(), ["stop H.265", "start H.264"]);
        assert_eq!(running.as_ref().map(|(codec, _)| *codec), Some(Codec::H264));

        // If the new settings fail to start, the previous recording resumes with the old
        // settings (still never overlapping).
        let mut broken = new.clone();
        broken.capture.fps = 240;
        events.borrow_mut().clear();
        let failed = replace_recording(
            &mut running,
            desktop,
            &broken,
            Some(&new),
            |codec, _| {
                assert!(active.replace(false));
                events.borrow_mut().push(format!("stop {codec}"));
            },
            |cfg, _, resumed| {
                if active.get() {
                    return Err("desktop duplication already held");
                }
                if cfg.capture.fps == 240 {
                    events.borrow_mut().push("fail 240".into());
                    return Err("unsupported frame rate");
                }
                active.set(true);
                events.borrow_mut().push(format!(
                    "{} {}",
                    if resumed { "resume" } else { "start" },
                    cfg.capture.codec
                ));
                Ok(cfg.capture.codec)
            },
        );
        assert!(failed.is_err());
        assert_eq!(*events.borrow(), ["stop H.264", "fail 240", "resume H.264"]);
        assert_eq!(running.as_ref().map(|(codec, _)| *codec), Some(Codec::H264));
    }
}
