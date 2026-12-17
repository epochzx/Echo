//! Echo's own updates, for a copy put in place by its installer (Velopack, in
//! `%LOCALAPPDATA%\Echo`). A copy run from where it was built never updates: Velopack
//! finds no installation around it, and every call here comes to nothing.
//!
//! Only the viewer goes online for one, and only to Echo's public repository, for its
//! releases. An update is never applied with a session being recorded. On its
//! own it is applied only at a cold start, with no recorder running: at sign-in and as the
//! viewer is opened, before the recorder starts, the releases are looked at with no window
//! open, and an update found is downloaded and applied there and then ([`fetch_cold`]),
//! in a window that opens for it. Opened with the recorder running, the viewer only
//! downloads one, and its top bar offers it. Asked for in the window, it goes ahead with a
//! game open, and the replay buffer starts again empty.
//!
//! With Automatic Updates off (`System::auto_update`), none of that happens on its own:
//! Echo looks only when Check for Updates is pressed in the settings, and applies only
//! when Restart to Update is.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use echo_core::config::{Config, ConfigError};
use echo_core::control::Status;
use velopack::bundle::Manifest;
use velopack::sources::UpdateSource;
use velopack::{
    HttpHeader, HttpOptions, UpdateCheck, UpdateManager, VelopackApp, VelopackAsset,
    VelopackAssetFeed,
};

use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use crate::{link, system, work};

/// Where releases are published: Echo's own repository. ⚠️ Read without a token, so an
/// installed copy finds updates only while the repository is public.
const RELEASES: &str = "https://github.com/epochzx/Echo";
const RELEASES_API: &str = "https://api.github.com/repos/epochzx/Echo/releases?per_page=10&page=1";

/// How long a request for the releases' list or a release's feed may take. Short: both
/// are small.
const FEED_TIMEOUT_MS: u64 = 10_000;

/// How long a package may take to download. Velopack holds the whole request to it, from
/// its start to its last byte, so it is sized for the whole app, about 50 MB, on a slow
/// connection. ⚠️ Never 0, which is no limit: [`fetch`] and [`check`] join the thread that
/// downloads, and the viewer started at sign-in stays alive until it ends, so a stalled
/// connection has to end too.
const DOWNLOAD_TIMEOUT_MS: u64 = 15 * 60 * 1000;

/// Added to what the updater starts the new viewer with: a viewer started by it applies
/// no update. Should the swap fail and the updater start the same version again, with the
/// update still waiting, the viewer would otherwise apply it again, and again.
pub const UPDATED: &str = "updated";

/// Does what Velopack started the viewer for, before anything else. Its installer and
/// updater start it with arguments of their own at install, update and uninstall, and it
/// ends here then; it returns when the viewer was started for itself.
pub fn take_part() {
    VelopackApp::build()
        // Never on its own at a start: the viewer can be opened with a game open.
        .set_auto_apply_on_startup(false)
        // As the installer puts this copy in place, never at an update.
        .on_after_install_fast_callback(|_| {
            let _ = system::start_with_windows_unless_set();
        })
        .on_before_uninstall_fast_callback(|_| {
            // The recorder runs from the folder about to go, and Windows would go on
            // starting a viewer that is not there. ⚠️ The recorder stopped is whichever
            // runs, even another copy's.
            link::stop_and_wait();
            let _ = system::forget_this_viewer();
        })
        .run();
}

/// Velopack's view of this copy, or `None` when it was not installed.
fn manager() -> Option<UpdateManager> {
    UpdateManager::new(GithubReleases::new(), None, None).ok()
}

/// Whether this copy was put in place by its installer.
pub fn installed() -> bool {
    manager().is_some()
}

/// Our own GitHub releases source for Velopack. Velopack's built-in `GithubSource`
/// downloads `releases.<channel>.json` from all 10 latest releases sequentially with no
/// connection pooling or timeouts, which can outlast [`ANSWER_PATIENCE`].
///
/// This checks `/releases/latest/download/releases.<channel>.json` first (one request,
/// outside GitHub's 60/hr API limit). If the latest release is no newer than what is
/// installed, the check ends there. Only when a newer release exists does it list recent
/// releases from the GitHub API and fetch intermediate feeds in parallel for multi-step
/// delta updates, caching asset download URLs so downloading makes no second API call.
struct GithubReleases {
    /// Cached `asset filename (lowercase) -> browser_download_url`, newest release first.
    assets: Mutex<HashMap<String, String>>,
}

impl GithubReleases {
    fn new() -> Self {
        Self {
            assets: Mutex::new(HashMap::new()),
        }
    }
}

/// Parsed semver key for comparing release tags and feed versions without an extra crate:
/// `(major, minor, patch, stable)` where `stable` is true when there is no `-prerelease`.
pub type VersionKey = (u64, u64, u64, bool);

pub fn parse_version(text: &str) -> Option<VersionKey> {
    let text = text.trim();
    let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
    let (core, _) = text.split_once('+').unwrap_or((text, ""));
    let (numbers, pre) = match core.split_once('-') {
        Some((numbers, pre)) => (numbers, !pre.is_empty()),
        None => (core, false),
    };
    let mut parts = numbers.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, !pre))
}

fn latest_full_version(feed: &VelopackAssetFeed) -> Option<VersionKey> {
    feed.Assets
        .iter()
        .filter(|asset| asset.Type.eq_ignore_ascii_case("Full"))
        .filter_map(|asset| parse_version(&asset.Version))
        .max()
}

fn http_options(accept: &str, timeout_ms: u64) -> HttpOptions {
    HttpOptions {
        Headers: vec![HttpHeader {
            Name: "Accept".into(),
            Value: accept.into(),
        }],
        TimeoutMilliseconds: timeout_ms,
    }
}

fn latest_url(file: &str) -> String {
    format!("{RELEASES}/releases/latest/download/{file}")
}

/// What we extract from GitHub's `/releases` list: every asset's download URL (newest
/// release first) and the feed URLs for intermediate releases between `installed` and
/// `latest` that still need to be fetched for delta chaining.
fn plan_intermediate_feeds(
    releases_json: &str,
    feed_file: &str,
    installed: VersionKey,
    latest: Option<VersionKey>,
) -> Option<(HashMap<String, String>, Vec<String>)> {
    let mut releases: Vec<serde_json::Value> = serde_json::from_str(releases_json).ok()?;
    releases.retain(|release| !release["prerelease"].as_bool().unwrap_or(false));
    releases.sort_by(|a, b| {
        let a = a["published_at"].as_str().unwrap_or("");
        let b = b["published_at"].as_str().unwrap_or("");
        b.cmp(a)
    });

    let mut asset_urls = HashMap::new();
    let mut intermediate_feeds = Vec::new();
    for release in &releases {
        let tag_version = release["tag_name"].as_str().and_then(parse_version);
        let Some(assets) = release["assets"].as_array() else {
            continue;
        };
        let mut feed_url = None;
        for asset in assets {
            let (Some(name), Some(url)) = (
                asset["name"].as_str(),
                asset["browser_download_url"].as_str(),
            ) else {
                continue;
            };
            asset_urls
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| url.to_owned());
            if name.eq_ignore_ascii_case(feed_file) {
                feed_url = Some(url.to_owned());
            }
        }
        // Only fetch intermediate feeds for releases strictly newer than what is installed
        // and not already covered by `/releases/latest/download`.
        let needed = match tag_version {
            Some(version) => version > installed && Some(version) != latest,
            None => true,
        };
        if needed && let Some(url) = feed_url {
            intermediate_feeds.push(url);
        }
    }
    Some((asset_urls, intermediate_feeds))
}

impl UpdateSource for GithubReleases {
    fn get_release_feed(
        &self,
        channel: &str,
        app: &Manifest,
        _staged_user_id: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        let feed_file = format!("releases.{channel}.json");
        let asset_options = http_options("application/octet-stream", FEED_TIMEOUT_MS);
        let json = velopack::download::download_url_as_string(
            &latest_url(&feed_file),
            Some(&asset_options),
        )?;
        let mut feed: VelopackAssetFeed = serde_json::from_str(&json)?;

        let installed = (
            app.version.major,
            app.version.minor,
            app.version.patch,
            app.version.pre.is_empty(),
        );
        let latest = latest_full_version(&feed);
        if latest.is_some_and(|version| version <= installed) {
            return Ok(feed);
        }

        // A newer release exists: ask the GitHub API for recent releases so multi-hop
        // delta updates can chain across intermediate versions and downloads skip a second
        // API call. If the API is unavailable or rate-limited, the latest feed alone still
        // updates cleanly (falling back to a full package if more than one release behind).
        let api_options = http_options("application/vnd.github.v3+json", FEED_TIMEOUT_MS);
        let Ok(releases_json) =
            velopack::download::download_url_as_string(RELEASES_API, Some(&api_options))
        else {
            return Ok(feed);
        };
        let Some((asset_urls, intermediate_feeds)) =
            plan_intermediate_feeds(&releases_json, &feed_file, installed, latest)
        else {
            return Ok(feed);
        };
        if let Ok(mut cached) = self.assets.lock() {
            *cached = asset_urls;
        }
        if !intermediate_feeds.is_empty() {
            let extra: Vec<VelopackAsset> = std::thread::scope(|scope| {
                let handles: Vec<_> = intermediate_feeds
                    .iter()
                    .map(|url| {
                        let options = &asset_options;
                        scope.spawn(move || {
                            let body =
                                velopack::download::download_url_as_string(url, Some(options))
                                    .ok()?;
                            serde_json::from_str::<VelopackAssetFeed>(&body).ok()
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|handle| handle.join().ok().flatten())
                    .flat_map(|extra| extra.Assets)
                    .collect()
            });
            feed.Assets.extend(extra);
        }
        Ok(feed)
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        local_file: &Path,
        progress_sender: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let url = self
            .assets
            .lock()
            .ok()
            .and_then(|assets| assets.get(&asset.FileName.to_ascii_lowercase()).cloned())
            .unwrap_or_else(|| latest_url(&asset.FileName));
        let options = http_options("application/octet-stream", DOWNLOAD_TIMEOUT_MS);
        velopack::download::download_url_to_file(&url, local_file, Some(&options), move |p| {
            if let Some(progress_sender) = &progress_sender {
                let _ = progress_sender.send(p);
            }
        })
    }
}

/// Whether updates are looked for and applied on their own: Automatic Updates in the
/// settings. A settings file that cannot be read counts as on, as a missing one does: an
/// update may be what reads it again.
pub fn automatic(settings: &Result<Config, ConfigError>) -> bool {
    settings
        .as_ref()
        .map_or(true, |config| config.system.auto_update)
}

/// How long a cold start waits for the releases to answer before it opens without an
/// update.
const ANSWER_PATIENCE: Duration = Duration::from_secs(5);

/// How long a cold start then waits for an update the releases name to download: a delta
/// is about 2 MB, the whole app about 50.
const DOWNLOAD_PATIENCE: Duration = Duration::from_secs(30);

/// The cold start's look, when it was made: [`fetch`] takes its answer rather than asking
/// again, and waits for it if it is still downloading. Two downloads at once would not do:
/// Velopack lets one run, and the other fails as if nothing were waiting.
static COLD: Mutex<Option<JoinHandle<Option<String>>>> = Mutex::new(None);

/// Looks for a newer release and downloads it, to be applied later. The version now
/// waiting, if any: one downloaded before counts. `None` too when this copy was not
/// installed or the releases cannot be reached. Blocks while it downloads.
pub fn fetch() -> Option<String> {
    let cold = COLD.lock().ok().and_then(|mut cold| cold.take());
    match cold {
        Some(looking) => looking.join().ok().flatten(),
        None => look(None),
    }
}

/// At a cold start, before the recorder starts and the window shows: looks for a newer
/// release and downloads it, so that [`apply`] straight after finds it waiting. Waits up to
/// [`ANSWER_PATIENCE`] for the releases to answer, then, for an update they name, up to
/// [`DOWNLOAD_PATIENCE`] for it to download. Past either, it gives up waiting and the look
/// goes on unseen, for [`fetch`] to finish: the window offers the update when it is down,
/// and the next cold start applies it.
pub fn fetch_cold() {
    wait_cold(&look_cold(), ANSWER_PATIENCE, DOWNLOAD_PATIENCE, |_| {});
}

/// What a cold start that opens the window finds when it asks the releases first, before
/// GPUI creates its message loop: an update whose download has begun, one downloaded
/// earlier that is waiting to be applied, or nothing.
pub enum ColdStart {
    Downloading(String, ColdDownload),
    Installing(String),
    Nothing,
}

/// The rest of a cold start's download, after the first answer named its version.
pub struct ColdDownload {
    heard: Receiver<Heard>,
    until: Instant,
}

impl ColdStart {
    /// Asks the releases for a newer version before GPUI starts its message loop, waiting
    /// up to [`ANSWER_PATIENCE`] for the first answer. Keeping the check before the
    /// message loop keeps Windows' startup foreground right until the window opens.
    pub fn look() -> Self {
        Self::from(look_cold(), ANSWER_PATIENCE, DOWNLOAD_PATIENCE, waiting)
    }

    fn from(
        heard: Receiver<Heard>,
        answer: Duration,
        download: Duration,
        pending: impl FnOnce() -> Option<String>,
    ) -> Self {
        match heard.recv_timeout(answer) {
            Ok(Heard::Named(version)) => Self::Downloading(
                version,
                ColdDownload {
                    heard,
                    until: Instant::now() + download,
                },
            ),
            Ok(_) | Err(RecvTimeoutError::Disconnected | RecvTimeoutError::Timeout) => {
                match pending() {
                    Some(version) => Self::Installing(version),
                    None => Self::Nothing,
                }
            }
        }
    }
}

impl ColdDownload {
    /// Waits for the download to finish, telling `tell` each progress update heard.
    /// Returns whether it finished before its deadline.
    pub fn wait(self, mut tell: impl FnMut(Heard)) -> bool {
        loop {
            let left = self.until.saturating_duration_since(Instant::now());
            match self.heard.recv_timeout(left) {
                Ok(heard) => tell(heard),
                Err(RecvTimeoutError::Disconnected) => return true,
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }
}

/// What a cold start's look says as it goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// The releases named this newer version, and its download begins.
    Named(String),
    /// Nothing newer, or the releases could not be reached.
    Nothing,
    /// How much of the download is down, from 0 to 100.
    Down(i16),
}

/// Starts a cold start's look on a thread of its own, kept for [`fetch`]: what it says.
fn look_cold() -> Receiver<Heard> {
    let (said, heard) = mpsc::channel();
    let looking = std::thread::spawn(move || look(Some(said)));
    if let Ok(mut cold) = COLD.lock() {
        *cold = Some(looking);
    }
    heard
}

/// [`fetch`]'s work, telling `said` what the releases named and how its download goes:
/// its end, dropped, says the download is over.
fn look(said: Option<Sender<Heard>>) -> Option<String> {
    let manager = manager()?;
    match manager.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(update)) => {
            let progress = said.as_ref().map(|said| {
                let _ = said.send(Heard::Named(update.TargetFullRelease.Version.clone()));
                let (down, heard) = mpsc::channel();
                // Passed on until the download drops its end. ⚠️ A copy: Velopack drops
                // its end before it checks and renames the package, and only `said`
                // dropped as this look returns says the update is waiting.
                let said = said.clone();
                std::thread::spawn(move || {
                    for share in heard {
                        let _ = said.send(Heard::Down(share));
                    }
                });
                down
            });
            // A failed download leaves nothing waiting, and is tried again next time.
            let _ = manager.download_updates(&update, progress);
        }
        _ => {
            if let Some(said) = &said {
                let _ = said.send(Heard::Nothing);
            }
        }
    }
    manager
        .get_update_pending_restart()
        .map(|waiting| waiting.Version)
}

/// Waits on a look ([`look`]) as a cold start does: for its answer, then for a download it
/// names, telling `tell` each thing heard. Whether the look ended in time.
fn wait_cold(
    heard: &Receiver<Heard>,
    answer: Duration,
    download: Duration,
    mut tell: impl FnMut(Heard),
) -> bool {
    match heard.recv_timeout(answer) {
        // An update named: its download is over when the look ends.
        Ok(named @ Heard::Named(_)) => {
            tell(named);
            let until = Instant::now() + download;
            loop {
                let left = until.saturating_duration_since(Instant::now());
                match heard.recv_timeout(left) {
                    Ok(heard) => tell(heard),
                    Err(RecvTimeoutError::Disconnected) => return true,
                    Err(RecvTimeoutError::Timeout) => return false,
                }
            }
        }
        // Nothing newer, or the releases could not be reached: nothing to wait for.
        Ok(heard) => {
            tell(heard);
            true
        }
        // Ended without a word: this copy was not installed.
        Err(RecvTimeoutError::Disconnected) => true,
        Err(RecvTimeoutError::Timeout) => false,
    }
}

/// As [`fetch`], for Check for Updates: why nothing was found, when it was not that there
/// is nothing newer. Blocks while it downloads.
pub fn check() -> Result<Option<String>, String> {
    let manager = manager().ok_or("this copy of Echo was not installed")?;
    // A cold start's download still going would hold Velopack's lock: it ends first.
    if let Some(looking) = COLD.lock().ok().and_then(|mut cold| cold.take()) {
        let _ = looking.join();
    }
    let found = manager
        .check_for_updates()
        .map_err(|e| format!("the releases could not be reached: {e}"))?;
    if let UpdateCheck::UpdateAvailable(update) = found {
        manager
            .download_updates(&update, None)
            .map_err(|e| format!("the update could not be downloaded: {e}"))?;
    }
    Ok(manager
        .get_update_pending_restart()
        .map(|waiting| waiting.Version))
}

/// The version downloaded and waiting to be applied, if any, without going online.
pub fn waiting() -> Option<String> {
    manager()?
        .get_update_pending_restart()
        .map(|waiting| waiting.Version)
}

/// Whether an update may be applied with the recorder in this state (`link::look`): none
/// running, or one with no game open and no session being written to a file. One that has
/// not said yet is not known to be idle.
pub fn may_apply(recorder: Option<Option<&Status>>) -> bool {
    match recorder {
        None => true,
        Some(None) => false,
        Some(Some(status)) => status.game.is_none() && !status.session,
    }
}

/// Whether an update the user asked for in the window may be applied with the recorder in
/// this state: as [`may_apply`], but a game open does not hold it. A session being written
/// still does, even one started on its own with the game.
pub fn may_apply_asked(recorder: Option<Option<&Status>>) -> bool {
    match recorder {
        None => true,
        Some(None) => false,
        Some(Some(status)) => !status.session,
    }
}

/// Applies the update that is waiting: `asked` when the user pressed for it in the window
/// ([`may_apply_asked`]), otherwise only with the recorder idle ([`may_apply`]). The
/// recorder is stopped first, since the updater replaces the folder it runs from; once the
/// viewer has ended, the updater swaps the files in and starts the new viewer with `again`
/// and [`UPDATED`]. On `Ok` the caller ends the viewer at once with [`end`], and the
/// viewer is ended after [`END_PATIENCE`] if the caller has not.
pub fn apply(again: &[&str], asked: bool) -> Result<(), String> {
    let manager = manager().ok_or("this copy of Echo was not installed")?;
    let waiting = manager
        .get_update_pending_restart()
        .ok_or("no update is waiting")?;
    let recorder = link::look();
    let recorder = recorder.as_ref().map(Option::as_ref);
    if asked && !may_apply_asked(recorder) {
        return Err("end your recording and try again".into());
    }
    if !asked && !may_apply(recorder) {
        return Err("close your game or end your recording and try again".into());
    }
    if !link::stop_and_wait() {
        return Err("the recorder did not stop, so the update waits".into());
    }
    // Begun while the recorder was stopping: the viewer ends outright, and would cut it off.
    if work::under_way() {
        return Err("a clip is being saved, so the update waits".into());
    }
    manager
        .wait_exit_then_apply_updates(&waiting, true, true, started_with(again))
        .map_err(|e| format!("the update could not be started: {e}"))?;
    end_within(END_PATIENCE, end);
    Ok(())
}

/// How long the viewer may go on once the updater has been started. The updater waits
/// 60 s for the viewer to be gone, with the window still saying "Installing", then kills
/// it: a viewer whose window's thread has not ended it by now is ended from here. Long
/// enough for the window's place to be kept first.
const END_PATIENCE: Duration = Duration::from_secs(2);

/// Ends the viewer, for the updater that waits for it to be gone. The process is ended
/// outright: not by quitting the window's message loop, and not by leaving as a program
/// ordinarily does, which runs what every library has left to do as it is unloaded.
/// Either can take longer than the updater waits. Nothing the viewer holds needs putting
/// away: its files are written as they change.
pub fn end() {
    // The updater opens the new viewer, not the user: the right to put a window in front
    // goes with it.
    link::hand_on_the_front();
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
    // Only if Windows refused that.
    std::process::exit(0)
}

/// Calls `end` once `limit` has passed, on a thread of its own, whatever the rest of the
/// viewer is doing.
fn end_within(limit: Duration, end: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        end();
    })
}

/// What the updater starts the new viewer with.
fn started_with(again: &[&str]) -> Vec<String> {
    again
        .iter()
        .copied()
        .chain([UPDATED])
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(game: Option<u32>, session: bool) -> Status {
        Status {
            app: if game.is_some() { "Wardogs" } else { "Desktop" }.into(),
            recording: String::new(),
            whole_display: game.is_none(),
            session,
            game,
            logo: Vec::new(),
            art: String::new(),
            config: Config::default(),
            games: Vec::new(),
            saving: Vec::new(),
        }
    }

    #[test]
    fn an_update_waits_for_the_game_and_the_session() {
        // No recorder, or one keeping only the desktop for clips: the update goes ahead.
        assert!(may_apply(None));
        assert!(may_apply(Some(Some(&status(None, false)))));
        // A game open, or a session being written, even of the desktop: it waits.
        assert!(!may_apply(Some(Some(&status(Some(7), false)))));
        assert!(!may_apply(Some(Some(&status(None, true)))));
        // A recorder that has not said what it is doing yet is not known to be idle.
        assert!(!may_apply(Some(None)));
    }

    #[test]
    fn an_update_asked_for_goes_ahead_with_a_game_but_waits_for_the_session() {
        assert!(may_apply_asked(None));
        assert!(may_apply_asked(Some(Some(&status(None, false)))));
        // A game open: the user asked, so it goes ahead.
        assert!(may_apply_asked(Some(Some(&status(Some(7), false)))));
        // A session being written, of a game or the desktop: it waits.
        assert!(!may_apply_asked(Some(Some(&status(Some(7), true)))));
        assert!(!may_apply_asked(Some(Some(&status(None, true)))));
        assert!(!may_apply_asked(Some(None)));
    }

    /// The new viewer is started as the old one was, and told it was started by an update.
    #[test]
    fn the_new_viewer_is_told_it_was_updated() {
        assert_eq!(started_with(&[]), [UPDATED]);
        assert_eq!(started_with(&["settings"]), ["settings", UPDATED]);
    }

    /// A viewer that has started the updater is ended when its time is up, from a thread
    /// that waits on nothing else of the viewer's.
    #[test]
    fn a_viewer_that_started_the_updater_is_ended_when_its_time_is_up() {
        let (said, heard) = mpsc::channel();
        let began = Instant::now();
        end_within(SHORT, move || {
            let _ = said.send(began.elapsed());
        });
        let after = heard
            .recv_timeout(LONG)
            .expect("the viewer was never ended");
        assert!(after >= SHORT);
        // Well inside the updater's own 60 s wait.
        assert!(END_PATIENCE < Duration::from_secs(10));
    }

    /// A package's limit covers its whole transfer, so it leaves the whole app room on a
    /// slow connection, and is far longer than a feed's.
    #[test]
    fn a_package_has_time_to_download_on_a_slow_connection() {
        let package = Duration::from_millis(DOWNLOAD_TIMEOUT_MS);
        let feed = Duration::from_millis(FEED_TIMEOUT_MS);
        // The whole app, about 50 MB, at 1 Mbps: 400 megabits, a second each.
        let needed = Duration::from_secs(50 * 8);
        assert!(package >= 2 * needed);
        assert!(package >= 60 * feed);
    }

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(50);

    /// A look as a cold start makes it, saying `first` after `answer`, then how the
    /// download goes, and ending after `download` more.
    fn looking(first: Option<Heard>, answer: Duration, download: Duration) -> Receiver<Heard> {
        let (said, heard) = mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(answer);
            let named = matches!(first, Some(Heard::Named(_)));
            if let Some(first) = first {
                let _ = said.send(first);
            }
            if named {
                let _ = said.send(Heard::Down(50));
                let _ = said.send(Heard::Down(100));
            }
            std::thread::sleep(download);
        });
        heard
    }

    fn named() -> Option<Heard> {
        Some(Heard::Named("9.9.9".into()))
    }

    /// Waits, and what was heard on the way.
    fn wait(heard: &Receiver<Heard>, answer: Duration, download: Duration) -> (bool, Vec<Heard>) {
        let mut told = Vec::new();
        let ended = wait_cold(heard, answer, download, |heard| told.push(heard));
        (ended, told)
    }

    #[test]
    fn a_cold_start_waits_for_an_update_to_download() {
        let (ended, told) = wait(&looking(named(), SHORT, SHORT), LONG, LONG);
        assert!(ended);
        // The screen hears the version, then the download's progress.
        assert_eq!(
            told,
            [
                Heard::Named("9.9.9".into()),
                Heard::Down(50),
                Heard::Down(100)
            ]
        );
    }

    #[test]
    fn a_cold_start_waits_for_nothing_when_nothing_is_newer() {
        // Nothing newer: it goes on at once, not when the look ends.
        let (ended, told) = wait(
            &looking(Some(Heard::Nothing), Duration::ZERO, LONG),
            LONG,
            LONG,
        );
        assert!(ended);
        assert_eq!(told, [Heard::Nothing]);
        // Not installed: the look ends without a word.
        let (ended, told) = wait(&looking(None, Duration::ZERO, Duration::ZERO), LONG, LONG);
        assert!(ended);
        assert!(told.is_empty());
    }

    #[test]
    fn a_cold_start_gives_up_on_slow_releases() {
        // The releases slow to answer.
        assert!(!wait(&looking(named(), LONG, Duration::ZERO), SHORT, LONG).0);
        // An update slow to download, though its progress keeps coming.
        assert!(!wait(&looking(named(), Duration::ZERO, LONG), LONG, SHORT).0);
    }

    #[test]
    fn a_cold_start_decides_its_window_before_the_download_finishes() {
        // A newer release opens straight away on Downloading and streams the rest.
        match ColdStart::from(looking(named(), SHORT, SHORT), LONG, LONG, || None) {
            ColdStart::Downloading(version, download) => {
                assert_eq!(version, "9.9.9");
                let mut told = Vec::new();
                assert!(download.wait(|heard| told.push(heard)));
                assert_eq!(told, [Heard::Down(50), Heard::Down(100)]);
            }
            _ => panic!("expected Downloading"),
        }
        // Nothing newer, with one downloaded earlier, opens straight away on Installing.
        assert!(matches!(
            ColdStart::from(looking(Some(Heard::Nothing), Duration::ZERO, LONG), LONG, LONG, || {
                Some("9.9.9".into())
            }),
            ColdStart::Installing(version) if version == "9.9.9"
        ));
        // Nothing newer and nothing waiting opens the viewer.
        assert!(matches!(
            ColdStart::from(
                looking(Some(Heard::Nothing), Duration::ZERO, LONG),
                LONG,
                LONG,
                || None
            ),
            ColdStart::Nothing
        ));
        // Releases slow to answer still open on Installing if one was downloaded earlier.
        assert!(matches!(
            ColdStart::from(looking(named(), LONG, Duration::ZERO), SHORT, LONG, || {
                Some("9.9.9".into())
            }),
            ColdStart::Installing(version) if version == "9.9.9"
        ));
    }

    /// Run from where it was built, the viewer is no installed copy: nothing is looked
    /// for, nothing waits and nothing is applied, and nothing goes online.
    #[test]
    fn a_copy_that_was_not_installed_never_updates() {
        assert!(manager().is_none());
        fetch_cold();
        assert_eq!(fetch(), None);
        assert_eq!(fetch(), None);
        assert_eq!(waiting(), None);
        // Asked for, it says why rather than that Echo is up to date.
        assert!(check().is_err());
        assert!(apply(&[], false).is_err());
        assert!(apply(&[], true).is_err());
    }

    #[test]
    fn updates_are_automatic_until_turned_off() {
        assert!(automatic(&Ok(Config::default())));
        let mut off = Config::default();
        off.system.auto_update = false;
        assert!(!automatic(&Ok(off)));
        // A file that cannot be read does not keep the update that may fix it away.
        assert!(automatic(&Err(ConfigError::Read {
            path: Default::default(),
            source: std::io::Error::other("locked"),
        })));
    }

    #[test]
    fn release_versions_parse_and_order_properly() {
        assert_eq!(parse_version("v0.9.1"), Some((0, 9, 1, true)));
        assert_eq!(parse_version("0.9.1"), Some((0, 9, 1, true)));
        assert_eq!(parse_version("V1.2.3+build"), Some((1, 2, 3, true)));
        assert_eq!(parse_version("0.9.1-test.42"), Some((0, 9, 1, false)));
        assert!(parse_version("0.9.1") > parse_version("0.9.1-test.42"));
        assert!(parse_version("0.9.1") > parse_version("0.9.0"));
        assert_eq!(parse_version("not-a-version"), None);
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn latest_full_version_ignores_deltas_and_picks_newest() {
        let feed = VelopackAssetFeed {
            Assets: vec![
                VelopackAsset {
                    Version: "0.9.0".into(),
                    Type: "Full".into(),
                    ..Default::default()
                },
                VelopackAsset {
                    Version: "0.9.2".into(),
                    Type: "Delta".into(),
                    ..Default::default()
                },
                VelopackAsset {
                    Version: "0.9.1".into(),
                    Type: "Full".into(),
                    ..Default::default()
                },
            ],
        };
        assert_eq!(latest_full_version(&feed), Some((0, 9, 1, true)));
    }

    #[test]
    fn intermediate_feed_plan_skips_installed_older_latest_and_prereleases() {
        let json = r#"[
            {
                "tag_name": "v0.9.1",
                "prerelease": false,
                "published_at": "2026-12-14T15:26:23Z",
                "assets": [
                    {"name": "releases.win.json", "browser_download_url": "https://example/0.9.1/releases.win.json"},
                    {"name": "Echo-0.9.1-delta.nupkg", "browser_download_url": "https://example/0.9.1/delta"}
                ]
            },
            {
                "tag_name": "v0.9.0",
                "prerelease": false,
                "published_at": "2026-12-14T14:25:46Z",
                "assets": [
                    {"name": "releases.win.json", "browser_download_url": "https://example/0.9.0/releases.win.json"},
                    {"name": "Echo-0.9.0-delta.nupkg", "browser_download_url": "https://example/0.9.0/delta"}
                ]
            },
            {
                "tag_name": "v0.8.5-beta.1",
                "prerelease": true,
                "published_at": "2026-12-14T10:00:00Z",
                "assets": [
                    {"name": "releases.win.json", "browser_download_url": "https://example/0.8.5/releases.win.json"}
                ]
            },
            {
                "tag_name": "v0.8.0",
                "prerelease": false,
                "published_at": "2026-12-14T08:21:03Z",
                "assets": [
                    {"name": "releases.win.json", "browser_download_url": "https://example/0.8.0/releases.win.json"}
                ]
            }
        ]"#;
        // One release behind (0.9.0 -> 0.9.1): no intermediate feeds needed, latest is already fetched.
        let (assets, feeds) = plan_intermediate_feeds(
            json,
            "releases.win.json",
            (0, 9, 0, true),
            Some((0, 9, 1, true)),
        )
        .unwrap();
        assert!(feeds.is_empty());
        assert_eq!(
            assets.get("echo-0.9.1-delta.nupkg").map(String::as_str),
            Some("https://example/0.9.1/delta")
        );

        // Two releases behind (0.8.0 -> 0.9.1): only 0.9.0 is fetched as an intermediate feed.
        let (_, feeds) = plan_intermediate_feeds(
            json,
            "releases.win.json",
            (0, 8, 0, true),
            Some((0, 9, 1, true)),
        )
        .unwrap();
        assert_eq!(feeds, ["https://example/0.9.0/releases.win.json"]);
    }
}
