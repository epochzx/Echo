//! installing and updating echo with velopack, does nothing in a copy built from source
//! updates are only applied with no game open and nothing recording

use std::time::{Duration, Instant};

use echo_core::control::Status;
use velopack::sources::GithubSource;
use velopack::{UpdateCheck, UpdateManager, VelopackApp};

use crate::{link, system};

/// public repo the releases are published to
const RELEASES: &str = "https://github.com/epochzx/Echo-Releases";

/// how long the recorder gets to stop before an update gives up
const STOP_PATIENCE: Duration = Duration::from_secs(10);

/// runs velopack's install, update and uninstall hooks, which exit, must be first in main
pub fn take_part() {
    VelopackApp::build()
        // never apply at start, the viewer can be opened mid game
        .set_auto_apply_on_startup(false)
        .on_before_uninstall_fast_callback(|_| {
            // stops whichever recorder runs, even a source built one
            stop_recorder();
            let _ = system::forget_this_viewer();
        })
        .run();
}

/// none when this copy wasn't installed
fn manager() -> Option<UpdateManager> {
    UpdateManager::new(GithubSource::new(RELEASES, None, false), None, None).ok()
}

/// downloads a newer release if there is one and returns the version waiting, blocks
pub fn fetch() -> Option<String> {
    let manager = manager()?;
    if let Ok(UpdateCheck::UpdateAvailable(update)) = manager.check_for_updates() {
        // a failed download is tried again next time
        let _ = manager.download_updates(&update, None);
    }
    manager
        .get_update_pending_restart()
        .map(|waiting| waiting.Version)
}

/// true with no recorder, or one with no game and no session, a silent one isn't idle
pub fn may_apply(recorder: Option<Option<&Status>>) -> bool {
    match recorder {
        None => true,
        Some(None) => false,
        Some(Some(status)) => status.game.is_none() && !status.session,
    }
}

/// stops the recorder and hands the waiting update to velopack, which restarts the viewer
/// with `again`, the caller must exit on ok
pub fn apply(again: &[&str]) -> Result<(), String> {
    let manager = manager().ok_or("this copy of Echo was not installed")?;
    let waiting = manager
        .get_update_pending_restart()
        .ok_or("no update is waiting")?;
    if !may_apply(link::look().as_ref().map(Option::as_ref)) {
        return Err("Echo updates once no game is open and nothing is being recorded".into());
    }
    if !stop_recorder() {
        return Err("the recorder did not stop, so the update waits".into());
    }
    let again: Vec<String> = again.iter().map(|&word| word.to_owned()).collect();
    manager
        .wait_exit_then_apply_updates(&waiting, true, true, again)
        .map_err(|e| format!("the update could not be started: {e}"))
}

/// true once no recorder is running
fn stop_recorder() -> bool {
    if !link::stop() {
        return link::look().is_none();
    }
    let asked = Instant::now();
    while asked.elapsed() < STOP_PATIENCE {
        if link::look().is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[cfg(test)]
mod tests {
    use echo_core::config::Config;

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
        }
    }

    #[test]
    fn an_update_waits_for_the_game_and_the_session() {
        // no recorder, or only the desktop buffered
        assert!(may_apply(None));
        assert!(may_apply(Some(Some(&status(None, false)))));
        // a game open or a session recording
        assert!(!may_apply(Some(Some(&status(Some(7), false)))));
        assert!(!may_apply(Some(Some(&status(None, true)))));
        // a recorder that hasn't said anything yet
        assert!(!may_apply(Some(None)));
    }

    /// a source built copy never goes online or applies anything
    #[test]
    fn a_copy_that_was_not_installed_never_updates() {
        assert!(manager().is_none());
        assert_eq!(fetch(), None);
        assert!(apply(&[]).is_err());
    }
}
