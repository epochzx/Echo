//! Which app is in front, for filing a clip under its name.
//!
//! This is the program's file name ("bf6"), not a game title, and it is taken from the
//! system's process list without opening the process: anti-cheat refuses handles to a
//! protected game, and nothing here should ask for one.

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// The id of the process whose window is in front, or `None` if no window is. Costs next
/// to nothing, so it is what gets asked every second.
pub fn process() -> Option<u32> {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        (process != 0).then_some(process)
    }
}

/// A process's file name without `.exe`, or `None` if it has gone. This walks the whole
/// process list, so it is asked only when the process in front has changed.
pub fn name_of(process: u32) -> Option<String> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut name = None;
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            if entry.th32ProcessID == process {
                let length = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let file = String::from_utf16_lossy(&entry.szExeFile[..length]);
                let stem = file
                    .rsplit_once('.')
                    .filter(|(_, extension)| extension.eq_ignore_ascii_case("exe"))
                    .map_or(file.as_str(), |(stem, _)| stem);
                name = Some(stem.to_owned());
                break;
            }
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        name
    }
}
