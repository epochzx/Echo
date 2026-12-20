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
use echo_core::control::{GAMES_LISTED, OpenGame, PICTURE_PATH, RELOAD, SWITCH_DESKTOP, Status};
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

// debounce interval between clips
const CLIP_COOLDOWN: Duration = Duration::from_secs(1);

// foreground poll interval
const LOOK: Duration = Duration::from_secs(1);

// idle age before unfinished file counts as abandoned
const LEFT_BEHIND: Duration = Duration::from_secs(60 * 60);

// stop event handle for console ctrl handler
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

fn record(replace: bool) -> Result<(), Box<dyn Error>> {
    // validate config before stopping existing recorder
    Config::load(&Config::path())?;
    let mut control = if replace {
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
    // reload after claim in case prior recorder updated config
    let mut config = Config::load(&Config::path())?;
    com::enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };

    let mut library = Library::new(&config.library_dir);
    make_folders(&library);
    room::keep(&library, &config.storage);
    // clean leftover spill files from crash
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
    watch.allow_desktop(
        effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        ) == ClipTarget::Hybrid,
    );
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
        if let Some((cue, alone)) = cue_for(session.heard, session.recording(), session.whole.keyed)
        {
            if alone {
                cues::play_started_alone();
            } else {
                cues::play(cue);
            }
            session.heard = !session.heard;
        }
        // indices match events vec; stop is index 1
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
                        // play cue immediately; audio already ended before key press
                        cues::play(Cue::ClipSaved);
                        recorder.bookmark(&clip);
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
                // restart if on-disk buffer root moved
                let moved =
                    changed.library_dir != config.library_dir && changed.capture.buffers_on_drive();
                let anew =
                    changed.capture != config.capture || changed.audio != config.audio || moved;
                let old = std::mem::replace(&mut config, changed);
                library = Library::new(&config.library_dir);
                make_folders(&library);
                // enforced on next save
                room::keep(&library, &config.storage);
                watch.hold(!config.recording.switch);
                watch.allow_desktop(
                    effective_target(
                        config.capture.target,
                        platform::supports_borderless_capture(),
                    ) == ClipTarget::Hybrid,
                );
                watch.exclude(&config.games.excluded);
                watch.look();
                // stop before restart since desktop duplication rejects two sessions on one monitor
                if let Err(e) = session.follow(&watch, &config, &library, anew.then_some(&old)) {
                    eprintln!("settings not applied: {e}");
                    config.capture = old.capture;
                    config.audio = old.audio;
                    watch.allow_desktop(
                        effective_target(
                            config.capture.target,
                            platform::supports_borderless_capture(),
                        ) == ClipTarget::Hybrid,
                    );
                }
                keys::rebind(&hotkeys(&config));
                announce(&config, &library);
                if cues::set(&config.sounds) {
                    cues::sample();
                }
                control.publish(&session.status(&watch, &config));
            }
            Wake::Event(SWITCH) => {
                watch.refresh_windows();
                let before = watch.snapshot();
                let switched = match control.wanted() {
                    SWITCH_DESKTOP => watch.play_desktop(),
                    process => watch.play(process),
                };
                if switched {
                    // explicit pick retries even if target failed earlier
                    session.clear_refused();
                    if let Err(e) = session.follow(&watch, &config, &library, None) {
                        eprintln!("cannot record: {e}");
                        watch.restore(before);
                    }
                    control.publish(&session.status(&watch, &config));
                }
            }
            Wake::Event(SAVED) => control.publish(&session.status(&watch, &config)),
            Wake::Event(_) | Wake::Failed => break,
            Wake::Messages => pump_messages(),
            Wake::Nothing => {}
        }
    }

    // mark stopping before hiding tray so viewer waits for teardown
    control.mark_stopping();
    // hide icon immediately, drop tray after finalize so sign-out waits
    if let Some(tray) = &tray {
        tray.hide();
    }
    // finalize session file first during windows shutdown
    if ENDING.load(Ordering::Acquire) {
        session.stop();
        session::finish();
    }
    drop(clips);
    let _ = saver.join();
    session.stop();
    session::finish();
    // unblock windows shutdown wait
    FINISHED.tell();
    drop(tray);
    unsafe { MFShutdown()? };
    Ok(())
}

// true during windows sign-out or shutdown
static ENDING: AtomicBool = AtomicBool::new(false);

// signaled once all files finalize
static FINISHED: Finished = Finished::new();

// max shutdown wait for finalization
const END_PATIENCE: Duration = Duration::from_secs(20);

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

    fn wait(&self, at_most: Duration) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, _) = self
            .told
            .wait_timeout_while(done, at_most, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        *done
    }
}

// signals stop and blocks shutdown handler until files finalize
pub fn end_for_windows() {
    ENDING.store(true, Ordering::Release);
    let _ = unsafe { SetEvent(HANDLE(STOP.load(Ordering::Acquire) as _)) };
    if !FINISHED.wait(END_PATIENCE) {
        eprintln!("Windows ended the recorder before every file was whole");
    }
}

// returns (cue, started automatically) on session state edge
fn cue_for(was: bool, is: bool, keyed: bool) -> Option<(Cue, bool)> {
    match (was, is) {
        (false, true) => Some((Cue::RecordingStarted, !keyed)),
        (true, false) => Some((Cue::RecordingEnded, false)),
        _ => None,
    }
}

// [clip, record]; drops record if identical to clip
fn hotkeys(config: &Config) -> [Option<keys::Heard>; 2] {
    let Hotkeys { clip, record } = config.hotkeys;
    [
        Some((clip, clip.waits_for(record))),
        (record != clip).then_some((record, record.waits_for(clip))),
    ]
}

fn make_folders(library: &Library) {
    if let Err(e) = library.make_folders() {
        eprintln!(
            "the folders in {} were not made: {e}",
            library.root().display()
        );
    }
}

// background cleanup so large libraries do not delay first capture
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

// falls back to desktop without borderless capture
fn effective_target(target: ClipTarget, borderless_capture: bool) -> ClipTarget {
    if borderless_capture {
        target
    } else {
        ClipTarget::Desktop
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    title: String,
    // none for full display
    window: Option<isize>,
    size: (i32, i32),
    display: Option<Shown>,
    // tracked under desktop duplication to follow monitor moves
    monitor: Option<isize>,
    process: Option<u32>,
}

// in hybrid mode, windowless game falls back to desktop
fn recorded(game: Option<&Game>, target: ClipTarget) -> Option<&Game> {
    game.filter(|game| target != ClipTarget::Hybrid || game.window.is_some())
}

// wait to start window capture while minimized, keeping an already-running capture alive
fn waiting_minimized(game: Option<&Game>, wanted: &Target, running: Option<&Target>) -> bool {
    game.is_some_and(|game| {
        game.minimized
            && wanted.window.is_some()
            && wanted.window == game.window
            && running.is_none_or(|now| now.window != wanted.window)
    })
}

// false if windows refuses query
fn locked() -> bool {
    lock_state() == Some(true)
}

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

// lock screen capture stays black after unlock
fn begun_locked_ends(begun_locked: bool, whole_display: bool, locked: bool) -> bool {
    begun_locked && whole_display && !locked
}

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
    fn now(game: Option<&Game>, config: &Config) -> Option<Self> {
        let target = effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        );
        Self::wanted(game, target)?.on(displays::current(config.capture.monitor))
    }

    fn on(self, display: Option<Shown>) -> Option<Self> {
        if self.window.is_some() {
            return Some(self);
        }
        display.map(|display| Self {
            display: Some(display),
            ..self
        })
    }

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
            window: Some(window),
            size: game.size,
            display: None,
            monitor,
            process: Some(game.process),
        })
    }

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
                    // restart when game opens for dedicated audio track; keep running when game closes
                    PcAudio::All => other.process.is_some() && self.process != other.process,
                    PcAudio::Game => self.process != other.process,
                })
    }
}

// desired whole-session recording state per game
#[derive(Debug, Default, PartialEq, Eq)]
struct Whole {
    wanted: bool,
    // started by hotkey rather than auto-record
    keyed: bool,
    game: Option<u32>,
}

impl Whole {
    // true on game change; carries active recording if previous game stays open
    fn played(&mut self, game: Option<u32>, auto: bool, left_open: bool) -> bool {
        if game == self.game {
            return false;
        }
        let carried = self.wanted && self.game.is_some() && left_open;
        self.game = game;
        self.wanted = game.is_some() && (auto || carried);
        self.keyed = self.wanted && carried && self.keyed;
        true
    }

    fn pressed(&mut self, recording: bool) {
        self.wanted = !recording;
        self.keyed = self.wanted;
    }
}

// max stall restarts within window
const RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(10 * 60);

// min delay between restart attempts
const RESTART_GAP: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Restarts(VecDeque<Instant>);

impl Restarts {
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

#[derive(Default)]
struct Session {
    running: Option<(Recorder, Target)>,
    // last target that failed to start, skips retrying each poll
    refused: Option<Target>,
    // awaiting restart after stall
    mending: bool,
    restarts: Restarts,
    // restarts full-display capture after unlock
    begun_locked: bool,
    whole: Whole,
    // suppresses duplicate start cue across restarts
    heard: bool,
    // in-flight clip saves shared with saver thread
    saved: Arc<Saved>,
}

impl Session {
    fn clear_refused(&mut self) {
        self.refused = None;
    }

    // fallback forces restart on config reload and restores old config on failure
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
            // end prior game file even if capture continues on same display
            recorder.end_recording();
        }
        self.keep_file(library);
        aimed
    }

    fn keep_file(&mut self, library: &Library) {
        let Some((recorder, target)) = &mut self.running else {
            return;
        };
        match (self.whole.wanted, recorder.recording().is_some()) {
            (true, false) => {
                // claim filename before first keyframe to prevent same-second collision
                let wanted = library.recording_path(&target.title, &local_time());
                let path = claim(&wanted).unwrap_or_else(|e| {
                    eprintln!("no name could be held for {}: {e}", wanted.display());
                    free_name(&wanted)
                });
                println!("recording the session to {}", path.display());
                // delay start past cue so cue is excluded from audio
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

    fn record_or_stop(&mut self, library: &Library) {
        let Some((recorder, _)) = &self.running else {
            println!("no recording: no game is open, and only games are recorded");
            return;
        };
        self.whole.pressed(recorder.recording().is_some());
        self.keep_file(library);
    }

    fn recording(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|(recorder, _)| recorder.recording().is_some())
    }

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

    // ignores monitor changes while locked until unlock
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

    // stops lock-screen display capture after unlock so follow restarts it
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

    // restarts stalled pipeline within budget; display mode changes bypass budget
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
            // hold refused so poll loop defers restart to retry budget
            let target = target.clone();
            self.stop();
            self.refused = Some(target);
            self.mending = true;
            changed = true;
        }
        if !self.mending {
            return changed;
        }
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
        if waiting_minimized(
            watch.game(),
            &wanted,
            self.running.as_ref().map(|(_, now)| now),
        ) {
            return Ok(self.stop());
        }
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
        // retry newly enabled display via stall budget
        if aimed.is_err() && whole_display && self.running.is_none() {
            self.mending = true;
        }
        aimed
    }

    fn stop(&mut self) -> bool {
        let Some((recorder, target)) = self.running.take() else {
            return false;
        };
        stop_recording(recorder, &target);
        true
    }

    fn status(&self, watch: &Watch, config: &Config) -> Status {
        let target = effective_target(
            config.capture.target,
            platform::supports_borderless_capture(),
        );
        let played = recorded(watch.game(), target);
        let (app, recording, whole_display, session) = match &self.running {
            Some((recorder, running)) => (
                running.title.clone(),
                recorder.describe(),
                running.window.is_none(),
                recorder.recording().is_some(),
            ),
            // show selected minimized game in top bar while buffer waits for restore
            None => match played.filter(|game| target != ClipTarget::Desktop && game.minimized) {
                Some(game) => (game.title.clone(), String::new(), false, false),
                None => Default::default(),
            },
        };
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

// skips retrying refused target until settings reload or target changes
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

// stops old capture before starting new; restores fallback config on failure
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
    Event(usize),
    Messages,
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

// ctrl-c signals stop; close/shutdown blocks until files finalize
unsafe extern "system" fn on_console_signal(kind: u32) -> BOOL {
    if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
        let _ = unsafe { SetEvent(HANDLE(STOP.load(Ordering::Acquire) as _)) };
    } else {
        end_for_windows();
    }
    true.into()
}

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

// writes clips sequentially off main thread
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

// claims filename sequentially to avoid same-second collisions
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
        assert_eq!(cue_for(false, false, true), None);
        assert_eq!(cue_for(true, true, true), None);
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
        assert!(finished.wait(Duration::ZERO));
        assert!(!Finished::new().wait(Duration::from_millis(50)));
    }

    #[test]
    fn a_recording_that_keeps_breaking_is_started_again_only_so_often() {
        let start = Instant::now();
        let mut restarts = Restarts::default();
        let minute = Duration::from_secs(60);
        assert!(restarts.allow(start));
        assert!(!restarts.allow(start + Duration::from_secs(1)));
        assert!(!restarts.allow(start + RESTART_GAP - Duration::from_millis(1)));
        assert!(restarts.allow(start + minute));
        assert!(restarts.allow(start + minute * 2));
        assert!(
            !restarts.allow(start + minute * 3),
            "a fourth within ten minutes"
        );
        assert!(!restarts.allow(start + minute * 9));
        assert!(restarts.allow(start + RESTART_WINDOW));
        assert!(!restarts.allow(start + RESTART_WINDOW));
    }

    #[test]
    fn only_the_record_key_makes_a_file_the_keys() {
        let mut whole = Whole::default();
        whole.played(Some(7), true, false);
        assert!(whole.wanted && !whole.keyed);
        whole.pressed(true);
        assert!(!whole.wanted && !whole.keyed);
        whole.pressed(false);
        assert!(whole.wanted && whole.keyed);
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

        assert_eq!(of(Some(&game), ClipTarget::Game), window);
        assert_eq!(of(None, ClipTarget::Game), None);
        assert_eq!(of(Some(&game), ClipTarget::Hybrid), window);
        assert_eq!(of(None, ClipTarget::Hybrid), display("Desktop"));
        assert_eq!(of(Some(&game), ClipTarget::Desktop), display("Wardogs"));
        assert_eq!(of(None, ClipTarget::Desktop), display("Desktop"));
    }

    #[test]
    fn every_game_is_recorded_whole_only_when_the_settings_say_so() {
        let mut whole = Whole::default();
        assert!(!whole.played(None, true, false));
        assert!(whole.played(Some(7), true, false));
        assert!(whole.wanted);
        assert!(!whole.played(Some(7), false, true));
        assert!(whole.wanted);
        assert!(whole.played(None, true, false));
        assert!(!whole.wanted);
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
        assert!(whole.played(Some(8), false, true));
        assert!(whole.wanted);
        assert!(whole.played(Some(9), false, false));
        assert!(!whole.wanted);
        whole.pressed(false);
        assert!(whole.played(Some(10), true, false));
        assert!(whole.wanted);
        assert!(whole.played(None, true, true));
        assert!(!whole.wanted);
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
        assert_eq!(Target::wanted(Some(&game), ClipTarget::Game), None);
        assert_eq!(recorded(Some(&game), ClipTarget::Game), Some(&game));
        assert_eq!(
            Target::wanted(Some(&game), ClipTarget::Hybrid),
            Target::wanted(None, ClipTarget::Hybrid)
        );
        assert_eq!(recorded(Some(&game), ClipTarget::Hybrid), None);
        let screen = Target::wanted(Some(&game), ClipTarget::Desktop).unwrap();
        assert_eq!(
            (screen.title.as_str(), screen.process),
            ("Wardogs", Some(7))
        );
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
        assert!(whole.played(process(&gone, ClipTarget::Hybrid), false, true));
        assert!(!whole.wanted);
        whole.pressed(false);
        assert!(whole.wanted && whole.game.is_none());
        whole.pressed(true);
        assert!(whole.played(process(&shown, ClipTarget::Hybrid), false, false));
        assert!(!whole.wanted);
        whole.played(process(&gone, ClipTarget::Hybrid), false, true);
        assert!(whole.played(process(&shown, ClipTarget::Hybrid), true, false));
        assert!(whole.wanted && !whole.keyed);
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
        assert!(alone.differs_in_kind_for(&with_game, &config, true));
        assert!(alone.differs_in_kind_for(&with_game, &game_sound, true));
        assert!(!alone.differs_in_kind_for(&with_game, &no_pc_sound, true));
        assert!(!alone.differs_in_kind_for(&with_game, &config, false));
        assert!(!alone.differs_in_kind_for(&with_game, &game_sound, false));
        assert!(!with_game.differs_in_kind_for(&alone, &config, true));
        assert!(with_game.differs_in_kind_for(&alone, &game_sound, true));
        assert!(!with_game.differs_in_kind_for(&alone, &no_pc_sound, true));
        assert!(!with_game.differs_in_kind_for(&alone, &config, false));
        let other = Game::for_test(8, "Another", Some(98));
        let with_other = Target::wanted(Some(&other), ClipTarget::Desktop).unwrap();
        assert!(with_game.differs_in_kind_for(&with_other, &config, true));
        assert!(!with_game.differs_in_kind_for(&with_other, &config, false));
        let window = Target::wanted(Some(&game), ClipTarget::Hybrid).unwrap();
        assert!(alone.differs_in_kind_for(&window, &config, true));
        assert!(alone.differs_in_kind_for(&window, &config, false));
    }

    #[test]
    fn a_display_begun_on_the_lock_screen_starts_over_once_unlocked() {
        assert!(!begun_locked_ends(true, true, true));
        assert!(begun_locked_ends(true, true, false));
        assert!(!begun_locked_ends(false, true, false));
        assert!(!begun_locked_ends(true, false, false));
    }

    #[test]
    #[ignore = "needs a signed-in, unlocked desktop session"]
    fn whether_the_pc_is_locked_is_read() {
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

        assert!(!display_differs(Some(&first), None, shown(1)));
        assert!(display_differs(Some(&first), None, shown(2)));
        assert!(first.differs_in_kind_for(&second, &config, true));
        assert!(display_differs(Some(&second), None, shown(1)));
        assert!(display_differs(Some(&first), None, None));
        assert_eq!(whole(None), None);
        assert!(!display_differs(None, None, None));
        assert!(display_differs(None, None, shown(1)));
        let smaller = Some(Shown {
            handle: 1,
            width: 1920,
            height: 1080,
        });
        assert!(display_differs(Some(&first), None, smaller));
        assert!(!display_differs(None, Some(&first), shown(1)));
        assert!(!display_differs(Some(&second), Some(&first), shown(1)));
        assert!(display_differs(None, Some(&first), shown(2)));

        let game = Game::for_test(7, "Wardogs", Some(99));
        let window = Target::wanted(Some(&game), ClipTarget::Hybrid).unwrap();
        assert!(!display_differs(Some(&window), None, shown(1)));
        assert_eq!(window.clone().on(None), Some(window));
    }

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

        assert_eq!(
            look(&mut running, &mut refused, &game, None),
            Err("no such window")
        );
        assert_eq!(running, Some(("again", desktop.clone())));
        assert_eq!(refused, Some(game.clone()));
        assert_eq!(stops.get(), 1);
        for _ in 0..5 {
            assert_eq!(look(&mut running, &mut refused, &game, None), Ok(false));
        }
        assert_eq!(stops.get(), 1);
        let resized = Target {
            size: (1280, 720),
            ..game.clone()
        };
        assert!(look(&mut running, &mut refused, &resized, None).is_err());
        assert_eq!(stops.get(), 2);
        let mut nothing = None;
        assert!(look(&mut nothing, &mut refused, &game, None).is_err());
        assert_eq!(refused, Some(game.clone()));
        assert_eq!(look(&mut nothing, &mut refused, &game, None), Ok(false));
        assert!(look(&mut nothing, &mut refused, &game, Some(&config)).is_err());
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

    #[test]
    fn minimized_game_waits_for_restore_only_before_capture_starts() {
        let mut game = Game::for_test(1, "Mini Metro", Some(42));
        game.minimized = true;
        let window = Target::wanted(Some(&game), ClipTarget::Hybrid).unwrap();
        let desktop = Target::wanted(None, ClipTarget::Hybrid).unwrap();
        let screen = Target::wanted(Some(&game), ClipTarget::Desktop).unwrap();

        assert!(waiting_minimized(Some(&game), &window, None));
        assert!(waiting_minimized(Some(&game), &window, Some(&desktop)));
        // already capturing the same window continues while minimized
        assert!(!waiting_minimized(Some(&game), &window, Some(&window)));
        // entire screen mode does not capture the game window
        assert!(!waiting_minimized(Some(&game), &screen, None));
        game.minimized = false;
        assert!(!waiting_minimized(Some(&game), &window, None));
    }
}
