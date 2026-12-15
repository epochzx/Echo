//! Explorer's tabs. Asked to show a file whose folder is open in a tab behind another,
//! Windows selects the file there and leaves the tab where it is, so nothing is seen to
//! happen. This brings such a tab to the front and selects the file in it itself.
//!
//! Explorer has no call that switches tabs. The tab is picked the way a screen reader
//! picks it, through UI Automation, and only ever inside Explorer's own window.

use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationSelectionItemPattern, TreeScope_Descendants,
    UIA_ControlTypePropertyId, UIA_SelectionItemPatternId, UIA_TabItemControlTypeId,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IFolderView, ILClone, ILFindLastID, ILFree, ILIsEqual, ILRemoveLastID, IPersistFolder2,
    IShellBrowser, IShellView, IShellWindows, SID_STopLevelBrowser, SVSI_DESELECTOTHERS,
    SVSI_ENSUREVISIBLE, SVSI_FOCUSED, SVSI_SELECT, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GA_ROOT, GetAncestor, GetWindowTextW, IsIconic, SW_RESTORE, SetForegroundWindow,
    ShowWindow,
};
use windows::core::{Interface, PCWSTR, Result, w};

/// How long a tab is given to come to the front once it has been picked.
const SWITCH: Duration = Duration::from_millis(500);

/// How the file is selected: alone, scrolled into sight, and the one the keys start from.
const SELECT: u32 =
    (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32;

/// A tab of an Explorer window that has the folder open.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Tab {
    /// The window the tab is in.
    window: HWND,
    /// The tab's own window, inside that one.
    tab: HWND,
    /// Whether it is the tab its window is showing.
    shown: bool,
}

/// Shows the file in the tab its folder is open in, where every tab it is open in sits
/// behind another: the tab comes to the front, the file is selected in it and its window
/// comes forward. Says whether it did. Where the folder is not open, or is on show
/// already, it does nothing and says so: Windows deals with those itself, as it does
/// with whatever fails here. To be called with COM set up on this thread.
///
/// The file is selected here and not left to Windows, which does not find every tab that
/// is open (one Explorer was started on by its path) and opens a second window on those.
///
/// # Safety
/// `file` is a whole item list, as `ILCreateFromPathW` gives one.
pub unsafe fn show_behind(file: *const ITEMIDLIST) -> bool {
    unsafe {
        let folder = ILClone(file);
        if folder.is_null() {
            return false;
        }
        let tabs = if ILRemoveLastID(Some(folder)).as_bool() {
            open_on(folder)
        } else {
            Vec::new()
        };
        ILFree(Some(folder));
        let all: Vec<Tab> = tabs.iter().map(|(tab, _)| *tab).collect();
        let Some((tab, view)) = behind(&all).map(|index| &tabs[index]) else {
            return false;
        };
        if !show(*tab).unwrap_or(false) {
            return false;
        }
        // The file as its folder knows it: the last part of its list.
        let selected = view.SelectItem(ILFindLastID(file), SELECT).is_ok();
        if IsIconic(tab.window).as_bool() {
            let _ = ShowWindow(tab.window, SW_RESTORE);
        }
        // Allowed: the click that asked for this was in our window.
        let _ = SetForegroundWindow(tab.window);
        selected
    }
}

/// The tab to bring to the front, by its place among those with the folder open: the
/// first, unless one of them is on show already.
fn behind(tabs: &[Tab]) -> Option<usize> {
    if tabs.is_empty() || tabs.iter().any(|tab| tab.shown) {
        return None;
    }
    Some(0)
}

/// Every open Explorer tab that has the folder open, with its view of the folder.
unsafe fn open_on(folder: *const ITEMIDLIST) -> Vec<(Tab, IShellView)> {
    unsafe {
        let Ok(windows) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL)
        else {
            return Vec::new();
        };
        (0..windows.Count().unwrap_or(0))
            .filter_map(|index| tab_at(&windows, index, folder).ok().flatten())
            .collect()
    }
}

/// The tab at a place in Windows' list of them, if it has the folder open. Every tab is
/// listed on its own, and all those of a window give that window's handle: the tab's own
/// is its browser's.
unsafe fn tab_at(
    windows: &IShellWindows,
    index: i32,
    folder: *const ITEMIDLIST,
) -> Result<Option<(Tab, IShellView)>> {
    unsafe {
        let browser: IShellBrowser = windows
            .Item(&VARIANT::from(index))?
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let view = browser.QueryActiveShellView()?;
        let at = view
            .cast::<IFolderView>()?
            .GetFolder::<IPersistFolder2>()?
            .GetCurFolder()?;
        let same = ILIsEqual(at, folder).as_bool();
        ILFree(Some(at));
        if !same {
            return Ok(None);
        }
        let tab = browser.GetWindow()?;
        let window = GetAncestor(tab, GA_ROOT);
        let tab = Tab {
            window,
            tab,
            // An Explorer without tabs has the one browser, which is on show.
            shown: tab == window || shown(window) == Some(tab),
        };
        Ok(Some((tab, view)))
    }
}

/// The tab a window is showing: the topmost of its tabs' windows. They all count as
/// visible to Windows and are the same size, so nothing else tells them apart.
unsafe fn shown(window: HWND) -> Option<HWND> {
    unsafe {
        FindWindowExW(
            Some(window),
            None,
            w!("ShellTabWindowClass"),
            PCWSTR::null(),
        )
        .ok()
    }
}

/// Has the tab's window show it, and says whether it does now.
///
/// The row of tabs names each by its folder, which is all that ties one to its tab, and
/// two folders can share a name (a game's clips and its recordings). So a tab of the
/// right name is picked, and the next of that name tried where another came up.
unsafe fn show(tab: Tab) -> Result<bool> {
    unsafe {
        let mut name = [0u16; 512];
        let length = GetWindowTextW(tab.tab, &mut name).max(0) as usize;
        let name = &name[..length];
        if name.is_empty() {
            return Ok(false);
        }
        // The row of tabs is a child of the window itself. Looking only under it keeps
        // the folder's own items, thousands in a clip folder, out of the search.
        let row = FindWindowExW(
            Some(tab.window),
            None,
            w!("Microsoft.UI.Content.DesktopChildSiteBridge"),
            PCWSTR::null(),
        )?;
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let a_tab = automation.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TabItemControlTypeId.0),
        )?;
        let items = automation
            .ElementFromHandle(row)?
            .FindAll(TreeScope_Descendants, &a_tab)?;
        for index in 0..items.Length()? {
            let item = items.GetElement(index)?;
            if *item.CurrentName()? != *name {
                continue;
            }
            let Ok(pick) = item.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                UIA_SelectionItemPatternId,
            ) else {
                continue;
            };
            // The one on show is not ours: ours is behind it.
            if pick.CurrentIsSelected()?.as_bool() {
                continue;
            }
            let before = shown(tab.window);
            pick.Select()?;
            if came_up(tab, before) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Waits for the window to show another tab than `before`, and says whether it is ours.
/// Picking a tab returns before the window has changed.
unsafe fn came_up(tab: Tab, before: Option<HWND>) -> bool {
    let asked = Instant::now();
    loop {
        let now = unsafe { shown(tab.window) };
        if now == Some(tab.tab) {
            return true;
        }
        if now != before || asked.elapsed() > SWITCH {
            return false;
        }
        sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(window: usize, tab: usize, shown: bool) -> Tab {
        Tab {
            window: HWND(window as _),
            tab: HWND(tab as _),
            shown,
        }
    }

    #[test]
    fn a_folder_that_is_not_open_has_no_tab_to_bring_forward() {
        assert_eq!(behind(&[]), None);
    }

    #[test]
    fn a_folder_open_only_behind_other_tabs_has_its_first_brought_forward() {
        let tabs = [tab(1, 10, false), tab(2, 20, false)];
        assert_eq!(behind(&tabs), Some(0));
    }

    #[test]
    fn a_folder_on_show_somewhere_is_left_to_windows() {
        assert_eq!(behind(&[tab(1, 10, false), tab(2, 20, true)]), None);
    }

    /// Reads Explorer's open tabs, whatever they are, and changes nothing: the looking
    /// must not fail, and a tab found is inside a window.
    #[test]
    fn the_open_tabs_are_read_without_touching_them() {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::UI::Shell::ILCreateFromPathW;
        let folder: Vec<u16> = std::env::temp_dir()
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect();
        unsafe {
            let ours = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let item = ILCreateFromPathW(PCWSTR(folder.as_ptr()));
            assert!(!item.is_null());
            let tabs = open_on(item);
            ILFree(Some(item));
            let inside = tabs.iter().all(|(tab, _)| !tab.window.is_invalid());
            // The views are Explorer's: let go before COM is.
            drop(tabs);
            if ours {
                CoUninitialize();
            }
            assert!(inside);
        }
    }
}
