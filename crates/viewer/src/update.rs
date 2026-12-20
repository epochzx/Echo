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

// unauthenticated, requires public repo
const RELEASES: &str = "https://github.com/epochzx/Echo";
const RELEASES_API: &str = "https://api.github.com/repos/epochzx/Echo/releases?per_page=10&page=1";

const FEED_TIMEOUT_MS: u64 = 10_000;

// whole-transfer timeout for ~50 mb package, never 0 so stalled threads exit
const DOWNLOAD_TIMEOUT_MS: u64 = 15 * 60 * 1000;

// cli arg preventing update loop if swap fails and restarts same version
pub const UPDATED: &str = "updated";

// handles velopack lifecycle hooks and exits early when invoked by installer or updater
pub fn take_part() {
    VelopackApp::build()
        // never auto-apply at startup since game may be open
        .set_auto_apply_on_startup(false)
        // install only, not updates
        .on_after_install_fast_callback(|_| {
            let _ = system::start_with_windows_unless_set();
        })
        .on_before_uninstall_fast_callback(|_| {
            // stop running recorder from uninstalling dir and remove startup entry
            link::stop_and_wait();
            let _ = system::forget_this_viewer();
        })
        .run();
}

fn manager() -> Option<UpdateManager> {
    UpdateManager::new(GithubReleases::new(), None, None).ok()
}

pub fn installed() -> bool {
    manager().is_some()
}

// checks latest release feed directly first to avoid github api rate limit
// fetches api and intermediate feeds in parallel only when update exists for delta chaining
struct GithubReleases {
    // cached lowercase filename -> download url, newest release first
    assets: Mutex<HashMap<String, String>>,
}

impl GithubReleases {
    fn new() -> Self {
        Self {
            assets: Mutex::new(HashMap::new()),
        }
    }
}

// (major, minor, patch, stable) where stable means no prerelease tag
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

// extracts asset urls and intermediate release feed urls needed for delta chaining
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
        // skip installed, older, and already-fetched latest feed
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

        // fetch api for delta chain and cached download urls, falling back to latest full package on error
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

// unreadable settings default to enabled so updates can still recover
pub fn automatic(settings: &Result<Config, ConfigError>) -> bool {
    settings
        .as_ref()
        .map_or(true, |config| config.system.auto_update)
}

// cold start timeout waiting for release check
const ANSWER_PATIENCE: Duration = Duration::from_secs(5);

// cold start timeout waiting for package download
const DOWNLOAD_PATIENCE: Duration = Duration::from_secs(30);

// shared cold-start check thread so velopack never runs two concurrent downloads
static COLD: Mutex<Option<JoinHandle<Option<String>>>> = Mutex::new(None);

// blocks until check and download finish, reusing cold-start thread if active
pub fn fetch() -> Option<String> {
    let cold = COLD.lock().ok().and_then(|mut cold| cold.take());
    match cold {
        Some(looking) => looking.join().ok().flatten(),
        None => look(None),
    }
}

// blocks up to answer/download timeouts; thread keeps running in background if exceeded
pub fn fetch_cold() {
    wait_cold(&look_cold(), ANSWER_PATIENCE, DOWNLOAD_PATIENCE, |_| {});
}

pub enum ColdStart {
    Downloading(String, ColdDownload),
    Installing(String),
    Nothing,
}

pub struct ColdDownload {
    heard: Receiver<Heard>,
    until: Instant,
}

impl ColdStart {
    // runs before gpui message loop so windows keeps startup foreground right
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

#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    Named(String),
    Nothing,
    // download progress 0..=100
    Down(i16),
}

fn look_cold() -> Receiver<Heard> {
    let (said, heard) = mpsc::channel();
    let looking = std::thread::spawn(move || look(Some(said)));
    if let Ok(mut cold) = COLD.lock() {
        *cold = Some(looking);
    }
    heard
}

// channel close signals package verification and rename are complete
fn look(said: Option<Sender<Heard>>) -> Option<String> {
    let manager = manager()?;
    match manager.check_for_updates() {
        Ok(UpdateCheck::UpdateAvailable(update)) => {
            let progress = said.as_ref().map(|said| {
                let _ = said.send(Heard::Named(update.TargetFullRelease.Version.clone()));
                let (down, heard) = mpsc::channel();
                // clone sender because velopack drops progress channel before verifying and renaming package
                let said = said.clone();
                std::thread::spawn(move || {
                    for share in heard {
                        let _ = said.send(Heard::Down(share));
                    }
                });
                down
            });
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

fn wait_cold(
    heard: &Receiver<Heard>,
    answer: Duration,
    download: Duration,
    mut tell: impl FnMut(Heard),
) -> bool {
    match heard.recv_timeout(answer) {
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
        Ok(heard) => {
            tell(heard);
            true
        }
        // closed without message means not installed
        Err(RecvTimeoutError::Disconnected) => true,
        Err(RecvTimeoutError::Timeout) => false,
    }
}

pub fn check() -> Result<Option<String>, String> {
    let manager = manager().ok_or("this copy of Echo was not installed")?;
    // wait for cold-start download to release velopack lock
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

// pending version already downloaded locally
pub fn waiting() -> Option<String> {
    manager()?
        .get_update_pending_restart()
        .map(|waiting| waiting.Version)
}

// safe for auto-apply: no game open, no active session, recorder status known
pub fn may_apply(recorder: Option<Option<&Status>>) -> bool {
    match recorder {
        None => true,
        Some(None) => false,
        Some(Some(status)) => status.game.is_none() && status.games.is_empty() && !status.session,
    }
}

// safe for manual apply: allows open game but still blocks during session recording
pub fn may_apply_asked(recorder: Option<Option<&Status>>) -> bool {
    match recorder {
        None => true,
        Some(None) => false,
        Some(Some(status)) => !status.session,
    }
}

// stops recorder, spawns updater to restart with args + updated flag, schedules hard exit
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
    // recheck after recorder stop since viewer exits hard
    if work::under_way() {
        return Err("a clip is being saved, so the update waits".into());
    }
    manager
        .wait_exit_then_apply_updates(&waiting, true, true, started_with(again))
        .map_err(|e| format!("the update could not be started: {e}"))?;
    end_within(END_PATIENCE, end);
    Ok(())
}

// fallback timeout before hard exit, well within updater 60s wait
const END_PATIENCE: Duration = Duration::from_secs(2);

// hard exit skips message loop and dll teardown so updater never times out
pub fn end() {
    // grant foreground right so updater can raise new viewer
    link::hand_on_the_front();
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
    // fallback if terminate process fails
    std::process::exit(0)
}

fn end_within(limit: Duration, end: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        end();
    })
}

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
            waiting: String::new(),
        }
    }

    #[test]
    fn an_update_waits_for_the_game_and_the_session() {
        assert!(may_apply(None));
        assert!(may_apply(Some(Some(&status(None, false)))));
        assert!(!may_apply(Some(Some(&status(Some(7), false)))));
        assert!(!may_apply(Some(Some(&status(None, true)))));
        assert!(!may_apply(Some(None)));
        // A game still open while clipping Desktop in Hybrid mode also holds an update.
        let mut desktop_with_game = status(None, false);
        desktop_with_game.games.push(echo_core::control::OpenGame {
            process: 7,
            title: "Wardogs".into(),
        });
        assert!(!may_apply(Some(Some(&desktop_with_game))));
    }

    #[test]
    fn an_update_asked_for_goes_ahead_with_a_game_but_waits_for_the_session() {
        assert!(may_apply_asked(None));
        assert!(may_apply_asked(Some(Some(&status(None, false)))));
        assert!(may_apply_asked(Some(Some(&status(Some(7), false)))));
        assert!(!may_apply_asked(Some(Some(&status(Some(7), true)))));
        assert!(!may_apply_asked(Some(Some(&status(None, true)))));
        assert!(!may_apply_asked(Some(None)));
    }

    #[test]
    fn the_new_viewer_is_told_it_was_updated() {
        assert_eq!(started_with(&[]), [UPDATED]);
        assert_eq!(started_with(&["settings"]), ["settings", UPDATED]);
    }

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
        // well inside updater 60s wait
        assert!(END_PATIENCE < Duration::from_secs(10));
    }

    #[test]
    fn a_package_has_time_to_download_on_a_slow_connection() {
        let package = Duration::from_millis(DOWNLOAD_TIMEOUT_MS);
        let feed = Duration::from_millis(FEED_TIMEOUT_MS);
        // ~50 mb at 1 mbps = 400s
        let needed = Duration::from_secs(50 * 8);
        assert!(package >= 2 * needed);
        assert!(package >= 60 * feed);
    }

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(50);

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

    fn wait(heard: &Receiver<Heard>, answer: Duration, download: Duration) -> (bool, Vec<Heard>) {
        let mut told = Vec::new();
        let ended = wait_cold(heard, answer, download, |heard| told.push(heard));
        (ended, told)
    }

    #[test]
    fn a_cold_start_waits_for_an_update_to_download() {
        let (ended, told) = wait(&looking(named(), SHORT, SHORT), LONG, LONG);
        assert!(ended);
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
        // returns immediately without waiting for thread exit
        let (ended, told) = wait(
            &looking(Some(Heard::Nothing), Duration::ZERO, LONG),
            LONG,
            LONG,
        );
        assert!(ended);
        assert_eq!(told, [Heard::Nothing]);
        // channel closes empty when not installed
        let (ended, told) = wait(&looking(None, Duration::ZERO, Duration::ZERO), LONG, LONG);
        assert!(ended);
        assert!(told.is_empty());
    }

    #[test]
    fn a_cold_start_gives_up_on_slow_releases() {
        assert!(!wait(&looking(named(), LONG, Duration::ZERO), SHORT, LONG).0);
        assert!(!wait(&looking(named(), Duration::ZERO, LONG), LONG, SHORT).0);
    }

    #[test]
    fn a_cold_start_decides_its_window_before_the_download_finishes() {
        match ColdStart::from(looking(named(), SHORT, SHORT), LONG, LONG, || None) {
            ColdStart::Downloading(version, download) => {
                assert_eq!(version, "9.9.9");
                let mut told = Vec::new();
                assert!(download.wait(|heard| told.push(heard)));
                assert_eq!(told, [Heard::Down(50), Heard::Down(100)]);
            }
            _ => panic!("expected Downloading"),
        }
        assert!(matches!(
            ColdStart::from(looking(Some(Heard::Nothing), Duration::ZERO, LONG), LONG, LONG, || {
                Some("9.9.9".into())
            }),
            ColdStart::Installing(version) if version == "9.9.9"
        ));
        assert!(matches!(
            ColdStart::from(
                looking(Some(Heard::Nothing), Duration::ZERO, LONG),
                LONG,
                LONG,
                || None
            ),
            ColdStart::Nothing
        ));
        assert!(matches!(
            ColdStart::from(looking(named(), LONG, Duration::ZERO), SHORT, LONG, || {
                Some("9.9.9".into())
            }),
            ColdStart::Installing(version) if version == "9.9.9"
        ));
    }

    #[test]
    fn a_copy_that_was_not_installed_never_updates() {
        assert!(manager().is_none());
        fetch_cold();
        assert_eq!(fetch(), None);
        assert_eq!(fetch(), None);
        assert_eq!(waiting(), None);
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
