//! The window's colours and sizes, in one place.

use std::sync::OnceLock;

use gpui::{Rgba, rgb, rgba};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::{
    DEFAULT_CHARSET, EnumFontFamiliesExW, GetDC, LOGFONTW, ReleaseDC, TEXTMETRICW,
};

pub fn background() -> Rgba {
    rgb(0x0e0f13)
}

/// The top bar and cards: one step up from the background.
pub fn panel() -> Rgba {
    rgb(0x16171c)
}

/// Controls sitting on a panel.
pub fn raised() -> Rgba {
    rgb(0x202229)
}

pub fn hover() -> Rgba {
    rgb(0x2a2d36)
}

/// The storage bar's other files on the drive, and their key dot: dark enough that the
/// clips' blue laid over it stands out, still a step up from the track (`hover`).
pub fn other_used() -> Rgba {
    rgb(0x4b4e5b)
}

/// The storage bar's key dot for the free part. A step brighter than the track it
/// stands for (`hover`): a dot that small in the track's own colour looks darker.
pub fn free_key() -> Rgba {
    rgb(0x3b3e4a)
}

pub fn border() -> Rgba {
    rgb(0x282a32)
}

pub fn text() -> Rgba {
    rgb(0xe9eaee)
}

pub fn muted() -> Rgba {
    rgb(0x9a9ca8)
}

pub fn faint() -> Rgba {
    rgb(0x6a6c78)
}

pub fn accent() -> Rgba {
    rgb(0x4f8cff)
}

/// Where a clip was saved, on a recording's timeline: a lighter blue than the trim
/// handles it stands among.
pub fn bookmark() -> Rgba {
    rgb(0x38bdf8)
}

/// The dot beside "Recording".
pub fn recording() -> Rgba {
    rgb(0xef4444)
}

/// The red glow behind "Clipping desktop" in the top bar at its left, where a game's art
/// would be, fading into the bar's own colour: the dot's red, an eighth of it over the bar.
pub fn desktop_glow() -> Rgba {
    rgb(0x301c21)
}

/// What the card of a session being recorded fades down into, where a clip's card has its
/// picture, from black at its top: the accent, dimmed.
pub fn recording_glow() -> Rgba {
    rgb(0x13223d)
}

/// What the card of a clip being saved fades down into, the same way: grey.
pub fn saving_glow() -> Rgba {
    rgb(0x34363e)
}

pub fn problem() -> Rgba {
    rgb(0xf87171)
}

/// The line under a setting's name when it warns: of what this PC cannot do, or of what
/// the choice made costs.
pub fn caution() -> Rgba {
    rgb(0xfbad3c)
}

/// A clip made smaller: the size of a compressed clip on its card, and what compressing
/// is reckoned to bring a clip down to.
pub fn smaller() -> Rgba {
    rgb(0x4ade80)
}

/// A favourite's star: on its card, and in its menu.
pub fn favourite() -> Rgba {
    rgb(0xfacc15)
}

/// Behind a clip's length, over its picture.
pub fn badge() -> Rgba {
    rgba(0x000000b8)
}

pub fn close_hover() -> Rgba {
    rgb(0xc42b1c)
}

/// The font Windows 11 keeps its own icons in, and Windows 10's fallback.
const FLUENT_ICONS: &str = "Segoe Fluent Icons";
const MDL2_ICONS: &str = "Segoe MDL2 Assets";

/// The system icon font: Windows 11's Segoe Fluent Icons when installed, falling back to
/// Windows 10's Segoe MDL2 Assets (every icon Echo uses exists in both).
pub fn icons() -> &'static str {
    static FONT: OnceLock<&'static str> = OnceLock::new();
    FONT.get_or_init(|| {
        if font_installed(FLUENT_ICONS) {
            FLUENT_ICONS
        } else {
            MDL2_ICONS
        }
    })
}

/// Whether Windows has a font family of this exact name installed.
fn font_installed(name: &str) -> bool {
    unsafe extern "system" fn found(
        _: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        found: LPARAM,
    ) -> i32 {
        unsafe { *(found.0 as *mut bool) = true };
        // Stop on the first matching face.
        0
    }

    let mut query = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() >= query.lfFaceName.len() {
        return false;
    }
    query.lfFaceName[..units.len()].copy_from_slice(&units);

    let mut installed = false;
    unsafe {
        let dc = GetDC(None);
        if !dc.is_invalid() {
            EnumFontFamiliesExW(
                dc,
                &query,
                Some(found),
                LPARAM(&raw mut installed as isize),
                0,
            );
            ReleaseDC(None, dc);
        }
    }
    installed
}

pub const TOP_BAR_HEIGHT: f32 = 55.;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_fonts_are_found_and_missing_ones_are_not() {
        assert!(font_installed("Segoe UI"));
        assert!(!font_installed("Echo Nonexistent Font"));
        let picked = icons();
        assert!(picked == FLUENT_ICONS || picked == MDL2_ICONS);
        assert_eq!(picked == FLUENT_ICONS, font_installed(FLUENT_ICONS));
    }
}
