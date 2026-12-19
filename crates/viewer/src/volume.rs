use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::{fs, io};

use echo_core::config::Config;

pub const SLIDER: f32 = 84.;
pub const KNOB: f32 = 12.;
// fallback level when unmuting from zero
const BACK_TO: f32 = 0.5;

// segoe icon glyphs for volume states
const QUIET: &str = "\u{e993}";
const MIDDLING: &str = "\u{e994}";
const LOUD: &str = "\u{e995}";
const OFF: &str = "\u{e74f}";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    // slider position 0..=1
    pub level: f32,
    // preserves level while muted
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
    pub fn sounds(self) -> bool {
        !self.silent && self.level > 0.
    }

    // quadratic curve for perceptual loudness
    pub fn heard(self) -> f64 {
        if self.sounds() {
            f64::from(self.level).powi(2)
        } else {
            0.
        }
    }

    // toggle mute, unmuting from zero restores default level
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

    pub fn slid(self, along: f32) -> Self {
        Self {
            level: along.clamp(0., 1.),
            silent: false,
        }
    }

    pub fn along(self) -> f32 {
        if self.silent { 0. } else { self.level }
    }

    pub fn glyph(self) -> &'static str {
        match self.level {
            _ if !self.sounds() => OFF,
            level if level <= 1. / 3. => QUIET,
            level if level <= 2. / 3. => MIDDLING,
            _ => LOUD,
        }
    }

    // persisted format: "0..100" with optional " muted"
    fn written(self) -> String {
        let level = (self.level.clamp(0., 1.) * 100.).round() as u32;
        if self.silent {
            format!("{level} muted")
        } else {
            level.to_string()
        }
    }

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

// maps x offset to 0..=1 centered on knob
pub fn fraction_at(along: f32) -> f32 {
    ((along - KNOB / 2.) / (SLIDER - KNOB)).clamp(0., 1.)
}

thread_local! {
    // ui-thread cache
    static NOW: Cell<Option<Volume>> = const { Cell::new(None) };
}

// separate from config file so recorder strict parsing ignores it
pub fn file() -> PathBuf {
    Config::folder().join("volume.txt")
}

pub fn now() -> Volume {
    NOW.get().unwrap_or_else(|| {
        let volume = read(&file());
        NOW.set(Some(volume));
        volume
    })
}

pub fn set(volume: Volume) {
    NOW.set(Some(volume));
}

fn read(file: &Path) -> Volume {
    fs::read_to_string(file)
        .ok()
        .and_then(|text| Volume::parse(&text))
        .unwrap_or_default()
}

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
        for text in ["", "loud", "140", "-3", "40 muted twice", "40 quiet", "0.4"] {
            assert_eq!(Volume::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_volume_kept_in_a_file_is_read_from_it() {
        let folder = std::env::temp_dir().join(format!("echo-volume-test-{}", std::process::id()));
        let file = folder.join("volume.txt");
        let _ = fs::remove_dir_all(&folder);
        assert_eq!(read(&file), Volume::default());
        keep(volume(0.3, true), &file).unwrap();
        assert_eq!(read(&file), volume(0.3, true));
        keep(volume(0.9, false), &file).unwrap();
        assert_eq!(read(&file), volume(0.9, false));
        fs::remove_dir_all(&folder).unwrap();
    }
}
