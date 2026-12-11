//! The displays connected to this PC, as Windows numbers them.
//!
//! The recorder records one of them and the settings offer the choice, so both read the
//! same list.

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::core::BOOL;

/// `MONITORINFOF_PRIMARY`: the display the taskbar and new windows go to.
const PRIMARY: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Display {
    /// Windows' number for it: 1 for `\\.\DISPLAY1`.
    pub number: u32,
    pub primary: bool,
    /// Windows' handle to it, as a number.
    pub handle: isize,
    pub width: u32,
    pub height: u32,
}

impl Display {
    /// As the settings name it: "Monitor 1 (Primary)", "Monitor 2".
    pub fn label(&self) -> String {
        if self.primary {
            format!("Monitor {} (Primary)", self.number)
        } else {
            format!("Monitor {}", self.number)
        }
    }
}

/// Every connected display, lowest number first.
pub fn connected() -> Vec<Display> {
    unsafe extern "system" fn found(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<Display>) };
        let mut about = MONITORINFOEXW::default();
        about.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, (&raw mut about).cast()) }.as_bool() {
            let end = about
                .szDevice
                .iter()
                .position(|&letter| letter == 0)
                .unwrap_or(about.szDevice.len());
            let place = about.monitorInfo.rcMonitor;
            list.push(Display {
                number: number_in(&String::from_utf16_lossy(&about.szDevice[..end]))
                    .unwrap_or(list.len() as u32 + 1),
                primary: about.monitorInfo.dwFlags & PRIMARY != 0,
                handle: monitor.0 as isize,
                width: (place.right - place.left).max(0) as u32,
                height: (place.bottom - place.top).max(0) as u32,
            });
        }
        true.into()
    }

    let mut list = Vec::<Display>::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(found), LPARAM(&raw mut list as isize)) };
    list.sort_by_key(|display| display.number);
    list
}

/// The display the `[capture] monitor` setting means: the one with that number, or the
/// primary one for 0 and for a number that is not connected.
pub fn chosen(displays: &[Display], monitor: u32) -> Option<&Display> {
    displays
        .iter()
        .find(|display| monitor != 0 && display.number == monitor)
        .or_else(|| displays.iter().find(|display| display.primary))
        .or_else(|| displays.first())
}

/// The number at the end of a display's device name: 2 for `\\.\DISPLAY2`.
fn number_in(device: &str) -> Option<u32> {
    let digits = device.trim_end_matches(|letter: char| !letter.is_ascii_digit());
    let start = digits
        .rfind(|letter: char| !letter.is_ascii_digit())
        .map_or(0, |at| at + 1);
    digits[start..].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(number: u32, primary: bool) -> Display {
        Display {
            number,
            primary,
            handle: number as isize,
            width: 2560,
            height: 1440,
        }
    }

    #[test]
    fn a_display_is_numbered_by_its_device_name() {
        assert_eq!(number_in("\\\\.\\DISPLAY1"), Some(1));
        assert_eq!(number_in("\\\\.\\DISPLAY12"), Some(12));
        assert_eq!(number_in("\\\\.\\DISPLAY"), None);
        assert_eq!(number_in(""), None);
    }

    #[test]
    fn displays_are_named_as_the_settings_show_them() {
        assert_eq!(display(1, true).label(), "Monitor 1 (Primary)");
        assert_eq!(display(2, false).label(), "Monitor 2");
    }

    #[test]
    fn the_primary_display_stands_in_for_one_that_is_not_there() {
        let displays = [display(1, false), display(2, true)];
        assert_eq!(chosen(&displays, 0).unwrap().number, 2);
        assert_eq!(chosen(&displays, 1).unwrap().number, 1);
        assert_eq!(chosen(&displays, 2).unwrap().number, 2);
        assert_eq!(chosen(&displays, 3).unwrap().number, 2);
        assert_eq!(chosen(&[], 0), None);
    }

    #[test]
    fn this_pc_has_one_primary_display() {
        let displays = connected();
        assert_eq!(displays.iter().filter(|display| display.primary).count(), 1);
        assert!(
            displays
                .iter()
                .all(|display| display.width > 0 && display.height > 0)
        );
    }
}
