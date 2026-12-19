use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW,
    HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFOEXW, MonitorFromPoint,
};
use windows::core::{BOOL, PCWSTR};

// monitorinfof_primary
const PRIMARY: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Display {
    // device name index, stored in monitor setting
    pub number: u32,
    // windows settings display number
    pub shown: u32,
    // friendly monitor name, empty if unknown
    pub name: String,
    pub primary: bool,
    // hmonitor raw value
    pub handle: isize,
    pub width: u32,
    pub height: u32,
}

impl Display {
    pub fn label(&self) -> String {
        let mut label = format!("Display {}", self.shown);
        if !self.name.is_empty() {
            label.push_str(": ");
            label.push_str(&self.name);
        }
        if self.primary {
            label.push_str(" (Primary)");
        }
        label
    }
}

struct Monitor {
    device: u32,
    // adapter luid and target id sort key matching windows settings
    order: (i32, u32, u32),
    name: String,
}

// assigns friendly names and windows settings numbering by output order
fn number_as_windows_does(displays: &mut [Display], mut monitors: Vec<Monitor>) {
    monitors.sort_by_key(|monitor| monitor.order);
    let mut next = 1;
    for monitor in monitors {
        if let Some(display) = displays
            .iter_mut()
            .find(|display| display.number == monitor.device && display.shown == 0)
        {
            display.shown = next;
            display.name = monitor.name;
            next += 1;
        }
    }
    displays.sort_by_key(|display| (display.shown == 0, display.shown, display.number));
    for display in displays.iter_mut().filter(|display| display.shown == 0) {
        display.shown = next;
        next += 1;
    }
}

// null-terminated utf-16 slice to string
fn text(letters: &[u16]) -> String {
    let end = letters
        .iter()
        .position(|&letter| letter == 0)
        .unwrap_or(letters.len());
    String::from_utf16_lossy(&letters[..end])
}

fn monitors() -> Vec<Monitor> {
    let (mut paths, mut modes) = (0u32, 0u32);
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) }
        != ERROR_SUCCESS
    {
        return Vec::new();
    }
    let mut path_list = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
    let mut mode_list = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths,
            path_list.as_mut_ptr(),
            &mut modes,
            mode_list.as_mut_ptr(),
            None,
        )
    } != ERROR_SUCCESS
    {
        return Vec::new();
    }
    path_list.truncate(paths as usize);

    let mut found = Vec::new();
    for path in &path_list {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0
            || unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0
        {
            continue;
        }
        if let Some(device) = number_in(&text(&source.viewGdiDeviceName)) {
            found.push(Monitor {
                device,
                order: (
                    path.targetInfo.adapterId.HighPart,
                    path.targetInfo.adapterId.LowPart,
                    path.targetInfo.id,
                ),
                name: text(&target.monitorFriendlyDeviceName).trim().to_owned(),
            });
        }
    }
    found
}

// windows headless placeholder display
const NO_DISPLAY: &str = "WinDisc";

pub fn connected() -> Vec<Display> {
    let mut list = unnamed();
    number_as_windows_does(&mut list, monitors());
    list
}

fn unnamed() -> Vec<Display> {
    unsafe extern "system" fn found(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<Display>) };
        let mut about = MONITORINFOEXW::default();
        about.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let known = unsafe { GetMonitorInfoW(monitor, (&raw mut about).cast()) }.as_bool();
        let device = text(&about.szDevice);
        if known && !device.eq_ignore_ascii_case(NO_DISPLAY) {
            let place = about.monitorInfo.rcMonitor;
            list.push(Display {
                number: number_in(&device).unwrap_or(list.len() as u32 + 1),
                shown: 0,
                name: String::new(),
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
    list
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub handle: isize,
    pub width: u32,
    pub height: u32,
}

// skips display config query for cheap polling
pub fn current(monitor: u32) -> Option<Shown> {
    chosen(&unnamed(), monitor).map(|display| Shown {
        handle: display.handle,
        width: display.width,
        height: display.height,
    })
}

// falls back to primary for 0 or disconnected monitor
pub fn chosen(displays: &[Display], monitor: u32) -> Option<&Display> {
    displays
        .iter()
        .find(|display| monitor != 0 && display.number == monitor)
        .or_else(|| displays.iter().find(|display| display.primary))
        .or_else(|| displays.first())
}

// physical vertical pixels of primary display, independent of process dpi awareness
pub fn primary_lines() -> Option<u32> {
    // origin belongs to primary display
    let primary = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    let mut about = MONITORINFOEXW::default();
    about.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(primary, (&raw mut about).cast()) }.as_bool() {
        return None;
    }
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let read = unsafe {
        EnumDisplaySettingsW(
            PCWSTR(about.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    };
    (read.as_bool() && mode.dmPelsHeight > 0).then_some(mode.dmPelsHeight)
}

// trailing digits from gdi device name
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
            shown: number,
            name: String::new(),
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
    fn displays_are_named_as_windows_names_them() {
        let mut named = display(1, true);
        named.name = "LG ULTRAGEAR".to_owned();
        assert_eq!(named.label(), "Display 1: LG ULTRAGEAR (Primary)");
        assert_eq!(display(2, false).label(), "Display 2");
    }

    #[test]
    fn displays_are_numbered_by_the_output_their_monitor_is_on() {
        let unnumbered = |number| Display {
            shown: 0,
            ..display(number, number == 1)
        };
        let monitor = |device, output, name: &str| Monitor {
            device,
            order: (0, 7, output),
            name: name.to_owned(),
        };
        let mut displays = vec![unnumbered(1), unnumbered(2), unnumbered(3)];
        number_as_windows_does(
            &mut displays,
            vec![
                monitor(1, 28933, "PG27AQDM"),
                monitor(2, 28931, "LG ULTRAGEAR"),
            ],
        );
        let labels: Vec<_> = displays.iter().map(Display::label).collect();
        assert_eq!(
            labels,
            [
                "Display 1: LG ULTRAGEAR",
                "Display 2: PG27AQDM (Primary)",
                "Display 3"
            ]
        );
        assert_eq!(displays[0].number, 2);
        assert!(displays[1].primary);
    }

    #[test]
    fn this_pcs_displays_have_labels() {
        for display in connected() {
            println!("{}", display.label());
            assert!(display.label().starts_with("Display "));
        }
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
    fn this_pcs_primary_display_says_how_many_lines_it_shows() {
        assert!(primary_lines().is_some_and(|lines| lines >= 360));
    }

    #[test]
    fn the_display_recorded_is_the_one_the_settings_offer() {
        let displays = connected();
        for number in 0..=3 {
            assert_eq!(
                current(number).map(|shown| shown.handle),
                chosen(&displays, number).map(|display| display.handle)
            );
        }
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
