use std::sync::OnceLock;

use gpui::{Rgba, rgb, rgba};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::{
    DEFAULT_CHARSET, EnumFontFamiliesExW, GetDC, LOGFONTW, ReleaseDC, TEXTMETRICW,
};

pub fn background() -> Rgba {
    rgb(0x0e0f13)
}

pub fn panel() -> Rgba {
    rgb(0x16171c)
}

pub fn raised() -> Rgba {
    rgb(0x202229)
}

pub fn hover() -> Rgba {
    rgb(0x2a2d36)
}

// storage bar non-clip usage and legend dot
pub fn other_used() -> Rgba {
    rgb(0x4b4e5b)
}

// brighter than track so small legend dot reads as same shade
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

// recording timeline bookmark marker
pub fn bookmark() -> Rgba {
    rgb(0x38bdf8)
}

pub fn recording() -> Rgba {
    rgb(0xef4444)
}

// top bar gradient behind desktop capture status
pub fn desktop_glow() -> Rgba {
    rgb(0x301c21)
}

// gradient bottom for active recording card
pub fn recording_glow() -> Rgba {
    rgb(0x13223d)
}

// gradient bottom for saving clip card
pub fn saving_glow() -> Rgba {
    rgb(0x34363e)
}

pub fn problem() -> Rgba {
    rgb(0xf87171)
}

pub fn caution() -> Rgba {
    rgb(0xfbad3c)
}

// compressed clip size text
pub fn smaller() -> Rgba {
    rgb(0x4ade80)
}

pub fn favourite() -> Rgba {
    rgb(0xfacc15)
}

pub fn badge() -> Rgba {
    rgba(0x000000b8)
}

pub fn close_hover() -> Rgba {
    rgb(0xc42b1c)
}

// win11 icon font with win10 fallback
const FLUENT_ICONS: &str = "Segoe Fluent Icons";
const MDL2_ICONS: &str = "Segoe MDL2 Assets";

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

fn font_installed(name: &str) -> bool {
    unsafe extern "system" fn found(
        _: *const LOGFONTW,
        _: *const TEXTMETRICW,
        _: u32,
        found: LPARAM,
    ) -> i32 {
        unsafe { *(found.0 as *mut bool) = true };
        // stop enumeration on first match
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
