//! The cursor while the middle button is held to scroll (`widgets::Autoscroll`): Windows'
//! own scroll cursor, a white round with an arrow up, down or both, which GPUI's cursors
//! do not include.
//!
//! GPUI sets the window's cursor only when Windows asks for it (`WM_SETCURSOR`), and
//! Windows does not ask while the mouse is captured, which GPUI does on every press: one
//! set here holds until the button is let go.

use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, IDC_SIZENS, LoadCursorW, SetCursor};
use windows::core::PCWSTR;

/// Which way the page is moving, which is the arrow the cursor shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heading {
    Still,
    Up,
    Down,
}

/// The number of Windows' own scroll cursor for a heading, in `user32.dll`. Windows does
/// not name these (they are the ones its own programs scroll with): 32652 has both
/// arrows, 32655 the one up and 32656 the one down.
fn scroll_cursor(heading: Heading) -> u16 {
    match heading {
        Heading::Still => 32652,
        Heading::Up => 32655,
        Heading::Down => 32656,
    }
}

/// Makes the cursor Windows' scroll cursor for `heading`. Called each frame the button
/// is held, so the arrow follows the mouse. Where Windows has no such cursor, its
/// up-and-down arrow.
pub fn show(heading: Heading) {
    // SAFETY: cursors of Windows' own, which are shared and never freed. A number is
    // passed as a name the way `MAKEINTRESOURCE` does.
    unsafe {
        let named = PCWSTR(scroll_cursor(heading) as usize as *const u16);
        if let Ok(cursor) = LoadCursorW(None, named).or_else(|_| LoadCursorW(None, IDC_SIZENS)) {
            SetCursor(Some(cursor));
        }
    }
}

/// Puts the arrow back as the button is let go. GPUI gives the cursor that belongs where
/// the mouse is as soon as it moves.
pub fn restore() {
    // SAFETY: a cursor of Windows' own, which is never freed.
    if let Ok(arrow) = unsafe { LoadCursorW(None, IDC_ARROW) } {
        unsafe { SetCursor(Some(arrow)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_has_its_scroll_cursor_for_each_way_the_page_moves() {
        for heading in [Heading::Still, Heading::Up, Heading::Down] {
            let named = PCWSTR(scroll_cursor(heading) as usize as *const u16);
            // SAFETY: as in `show`.
            assert!(unsafe { LoadCursorW(None, named) }.is_ok(), "{heading:?}");
        }
    }
}
