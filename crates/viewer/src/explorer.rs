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

// tab switch wait timeout
const SWITCH: Duration = Duration::from_millis(500);

const SELECT: u32 =
    (SVSI_SELECT.0 | SVSI_DESELECTOTHERS.0 | SVSI_ENSUREVISIBLE.0 | SVSI_FOCUSED.0) as u32;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tab {
    window: HWND,
    // tab child hwnd inside window
    tab: HWND,
    shown: bool,
}

// bring hidden explorer tab to front and select file, needs com initialized
// safety: file must be full item id list from ilcreatefrompathw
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
        // relative child item id
        let selected = view.SelectItem(ILFindLastID(file), SELECT).is_ok();
        if IsIconic(tab.window).as_bool() {
            let _ = ShowWindow(tab.window, SW_RESTORE);
        }
        // permitted because click originated in our window
        let _ = SetForegroundWindow(tab.window);
        selected
    }
}

// first tab only when none already visible
fn behind(tabs: &[Tab]) -> Option<usize> {
    if tabs.is_empty() || tabs.iter().any(|tab| tab.shown) {
        return None;
    }
    Some(0)
}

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

// each tab appears separately in shell windows, browser hwnd identifies tab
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
            // single-tab explorer uses main window as browser
            shown: tab == window || shown(window) == Some(tab),
        };
        Ok(Some((tab, view)))
    }
}

// topmost shell tab child is active tab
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

// select tab via ui automation by folder title, retry duplicates if wrong tab activates
unsafe fn show(tab: Tab) -> Result<bool> {
    unsafe {
        let mut name = [0u16; 512];
        let length = GetWindowTextW(tab.tab, &mut name).max(0) as usize;
        let name = &name[..length];
        if name.is_empty() {
            return Ok(false);
        }
        // scope search to tab bar bridge so file list items are skipped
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
            // skip active tab since target is behind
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

// poll until active tab changes since select returns asynchronously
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
            // release com views before couninitialize
            drop(tabs);
            if ours {
                CoUninitialize();
            }
            assert!(inside);
        }
    }
}
