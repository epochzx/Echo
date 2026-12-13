//! Echo's own updates, for a copy put in place by its installer (Velopack, in
//! `%LOCALAPPDATA%\Echo`). A copy run from where it was built never updates: Velopack
//! finds no installation around it, and every call here comes to nothing.
//!
//! Only the viewer goes online for one, and only to the public repository that holds
//! nothing but releases. An update is never applied with a session being recorded. On its
//! own it waits for no game to be open too: at sign-in, before the recorder starts, and as
//! the viewer is opened, before its window shows. Asked for in the window, it goes ahead
//! with a game open, and the replay buffer starts again empty.
//!
//! With Automatic Updates off (`System::auto_update`), none of that happens on its own:
//! Echo looks only when Check for Updates is pressed in the settings, and applies only
//! when Restart to Update is.

use echo_core::config::{Config, ConfigError};
use echo_core::control::Status;
use velopack::sources::GithubSource;
use velopack::{UpdateCheck, UpdateManager, VelopackApp};

use crate::{link, system};

/// Where releases are published: Echo's own repository. ⚠️ Read without a token, so an
/// installed copy finds updates only while the repository is public.
const RELEASES: &str = "https://github.com/epochzx/Echo";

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
        .on_before_uninstall_fast_callback(|_| {
            // The recorder runs from the folder about to go, and Windows would go on
            // starting a viewer that is not there. ⚠️ The recorder stopped is whichever
            // runs: on a PC that also runs a copy built from source, it may be that one's.
            link::stop_and_wait();
            let _ = system::forget_this_viewer();
        })
        .run();
}

/// Velopack's view of this copy, or `None` when it was not installed.
fn manager() -> Option<UpdateManager> {
    UpdateManager::new(GithubSource::new(RELEASES, None, false), None, None).ok()
}

/// Whether updates are looked for and applied on their own: Automatic Updates in the
/// settings. A settings file that cannot be read counts as on, as a missing one does: an
/// update may be what reads it again.
pub fn automatic(settings: &Result<Config, ConfigError>) -> bool {
    settings
        .as_ref()
        .map_or(true, |config| config.system.auto_update)
}

/// Looks for a newer release and downloads it, to be applied later. The version now
/// waiting, if any: one downloaded before counts. `None` too when this copy was not
/// installed or the releases cannot be reached. Blocks while it downloads.
pub fn fetch() -> Option<String> {
    let manager = manager()?;
    if let Ok(UpdateCheck::UpdateAvailable(update)) = manager.check_for_updates() {
        // A failed download leaves nothing waiting, and is tried again next time.
        let _ = manager.download_updates(&update, None);
    }
    manager
        .get_update_pending_restart()
        .map(|waiting| waiting.Version)
}

/// As [`fetch`], for Check for Updates: why nothing was found, when it was not that there
/// is nothing newer. Blocks while it downloads.
pub fn check() -> Result<Option<String>, String> {
    let manager = manager().ok_or("this copy of Echo was not installed")?;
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
/// and [`UPDATED`]. On `Ok` the caller ends the viewer at once.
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
    manager
        .wait_exit_then_apply_updates(&waiting, true, true, started_with(again))
        .map_err(|e| format!("the update could not be started: {e}"))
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

    /// Run from where it was built, the viewer is no installed copy: nothing is looked
    /// for, nothing waits and nothing is applied, and nothing goes online.
    #[test]
    fn a_copy_that_was_not_installed_never_updates() {
        assert!(manager().is_none());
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
}
