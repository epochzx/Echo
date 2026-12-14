//! The window's colours and sizes, in one place.

use gpui::{Rgba, rgb, rgba};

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

/// The font Windows 11 keeps its own icons in.
pub const ICONS: &str = "Segoe Fluent Icons";

pub const TOP_BAR_HEIGHT: f32 = 55.;
