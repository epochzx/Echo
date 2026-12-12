//! How loud the player plays clips. It is the viewer's own and no part of a clip: nothing
//! of it is written into a clip's file, and a clip sounds the same anywhere else. It is
//! kept from one clip to the next, and in a file of its own from one opening of the
//! window to the next.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::{fs, io};

use replay_core::config::Config;

/// Width of the slider, and of the knob on it.
pub const SLIDER: f32 = 84.;
pub const KNOB: f32 = 12.;
/// Where the slider goes when sound is asked back with the slider at nothing.
const BACK_TO: f32 = 0.5;

/// Windows' icons for a speaker with one, two and three waves, and one crossed out.
const QUIET: &str = "\u{e993}";
const MIDDLING: &str = "\u{e994}";
const LOUD: &str = "\u{e995}";
const OFF: &str = "\u{e74f}";

/// How loud clips play here.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    /// Where the slider is, from 0 to 1.
    pub level: f32,
    /// Muted with the icon. The slider's place is kept, to come back to.
    pub silent: bool,
}

impl Default for Volume {
    fn default() -> Self {
        Self {
            level: 1.,
            silent: false,
        }
    }
}

impl Volume {
    /// Whether anything is heard.
    pub fn sounds(self) -> bool {
        !self.silent && self.level > 0.
    }

    /// What the engine is given, from 0 to 1. The slider's place squared: an engine's
    /// level is how far the sound's waves swing, and half of that sounds far louder than
    /// half as loud, so a slider given straight to it does all its work near the bottom.
    pub fn heard(self) -> f64 {
        if self.sounds() {
            f64::from(self.level).powi(2)
        } else {
            0.
        }
    }

    /// After a click on the icon: muted if there was sound, and with sound again if
    /// not. A slider left at nothing has no place to come back to, and goes half way.
    pub fn clicked(self) -> Self {
        if self.sounds() {
            Self {
                silent: true,
                ..self
            }
        } else {
            Self {
                level: if self.level > 0. { self.level } else { BACK_TO },
                silent: false,
            }
        }
    }

    /// After the slider is taken `along` its way, from 0 to 1. Moving it ends a mute.
    pub fn slid(self, along: f32) -> Self {
        Self {
            level: along.clamp(0., 1.),
            silent: false,
        }
    }

    /// How far along the slider the knob shows, from 0 to 1: at nothing while muted.
    pub fn along(self) -> f32 {
        if self.silent { 0. } else { self.level }
    }

    /// The icon: a speaker with more waves the louder it is, crossed out with no sound.
    pub fn glyph(self) -> &'static str {
        match self.level {
            _ if !self.sounds() => OFF,
            level if level <= 1. / 3. => QUIET,
            level if level <= 2. / 3. => MIDDLING,
            _ => LOUD,
        }
    }

    /// As it is written in its file: the slider's place in hundredths, and whether muted.
    fn written(self) -> String {
        let level = (self.level.clamp(0., 1.) * 100.).round() as u32;
        if self.silent {
            format!("{level} muted")
        } else {
            level.to_string()
        }
    }

    /// What a file's text says, if it is one of ours.
    fn parse(text: &str) -> Option<Self> {
        let mut words = text.split_whitespace();
        let level: u32 = words.next()?.parse().ok()?;
        let silent = match words.next() {
            None => false,
            Some("muted") => true,
            Some(_) => return None,
        };
        (level <= 100 && words.next().is_none()).then_some(Self {
            level: level as f32 / 100.,
            silent,
        })
    }
}

/// How far along the slider, from 0 to 1, a mouse this many pixels from its left edge is.
/// The knob's middle follows the mouse, so the ends are half a knob in from the slider's.
pub fn fraction_at(along: f32) -> f32 {
    ((along - KNOB / 2.) / (SLIDER - KNOB)).clamp(0., 1.)
}

thread_local! {
    /// The volume in use, once it has been read or set. Only the window's thread asks.
    static NOW: Cell<Option<Volume>> = const { Cell::new(None) };
}

/// The file the volume is kept in, beside the settings file. Not in it: the recorder has
/// no use for this, and reads that file strictly.
pub fn file() -> PathBuf {
    Config::path().with_file_name("volume.txt")
}

/// The volume clips play at: as it was last set in this window, or before that as the
/// file has it, or full where there is no file to say.
pub fn now() -> Volume {
    NOW.get().unwrap_or_else(|| {
        let volume = read(&file());
        NOW.set(Some(volume));
        volume
    })
}

/// Has every clip opened from here on play at `volume`. `keep` writes it down.
pub fn set(volume: Volume) {
    NOW.set(Some(volume));
}

/// What `file` says the volume is: full if it is not there or is not one of ours.
fn read(file: &Path) -> Volume {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| Volume::parse(&text))
        .unwrap_or_default()
}

/// Writes `volume` into `file`, making its folder if need be.
pub fn keep(volume: Volume, file: &Path) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(file, volume.written())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(level: f32, silent: bool) -> Volume {
        Volume { level, silent }
    }

    #[test]
    fn a_click_mutes_and_a_second_brings_the_sound_back_where_it_was() {
        let muted = volume(0.4, false).clicked();
        assert_eq!(muted, volume(0.4, true));
        assert_eq!(muted.heard(), 0.);
        assert_eq!(muted.clicked(), volume(0.4, false));
        // With the slider at nothing a click still brings sound back.
        assert_eq!(volume(0., false).clicked(), volume(BACK_TO, false));
        assert_eq!(volume(0., true).clicked(), volume(BACK_TO, false));
    }

    #[test]
    fn moving_the_slider_ends_a_mute() {
        assert_eq!(volume(0.4, true).slid(0.7), volume(0.7, false));
        assert_eq!(volume(0.4, false).slid(0.), volume(0., false));
        assert_eq!(volume(0.4, false).slid(1.3), volume(1., false));
        assert_eq!(volume(0.4, false).slid(-0.2), volume(0., false));
    }

    #[test]
    fn the_engine_gets_the_square_of_the_sliders_place() {
        assert_eq!(volume(1., false).heard(), 1.);
        assert_eq!(volume(0.5, false).heard(), 0.25);
        assert_eq!(volume(0., false).heard(), 0.);
        assert_eq!(volume(1., true).heard(), 0.);
    }

    #[test]
    fn the_icon_and_the_knob_follow_what_is_heard() {
        assert_eq!(volume(1., false).glyph(), LOUD);
        assert_eq!(volume(0.5, false).glyph(), MIDDLING);
        assert_eq!(volume(0.2, false).glyph(), QUIET);
        assert_eq!(volume(0., false).glyph(), OFF);
        assert_eq!(volume(0.8, true).glyph(), OFF);
        assert_eq!(volume(0.8, false).along(), 0.8);
        assert_eq!(volume(0.8, true).along(), 0.);
    }

    #[test]
    fn the_slider_covers_the_whole_range() {
        assert_eq!(fraction_at(0.), 0.);
        assert_eq!(fraction_at(KNOB / 2.), 0.);
        assert_eq!(fraction_at(SLIDER / 2.), 0.5);
        assert_eq!(fraction_at(SLIDER - KNOB / 2.), 1.);
        assert_eq!(fraction_at(SLIDER + 40.), 1.);
        assert_eq!(fraction_at(-40.), 0.);
    }

    #[test]
    fn the_volume_is_read_as_it_was_written() {
        for kept in [
            volume(1., false),
            volume(0.65, false),
            volume(0.65, true),
            volume(0., false),
        ] {
            assert_eq!(Volume::parse(&kept.written()), Some(kept));
        }
        assert_eq!(volume(0.65, true).written(), "65 muted");
        assert_eq!(Volume::parse(" 40\r\n"), Some(volume(0.4, false)));
        // Not ours: full volume, not whatever could be made of it.
        for text in ["", "loud", "140", "-3", "40 muted twice", "40 quiet", "0.4"] {
            assert_eq!(Volume::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_volume_kept_in_a_file_is_read_from_it() {
        // A folder of this run's own: two runs of the tests at once would otherwise
        // write and delete each other's file.
        let folder =
            std::env::temp_dir().join(format!("replay-volume-test-{}", std::process::id()));
        let file = folder.join("volume.txt");
        let _ = fs::remove_dir_all(&folder);
        // No file yet: full volume.
        assert_eq!(read(&file), Volume::default());
        keep(volume(0.3, true), &file).unwrap();
        assert_eq!(read(&file), volume(0.3, true));
        keep(volume(0.9, false), &file).unwrap();
        assert_eq!(read(&file), volume(0.9, false));
        fs::remove_dir_all(&folder).unwrap();
    }
}
