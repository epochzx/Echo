//! Which app is in front and what it is called, for filing a clip under its name.
//!
//! ⚠️ Nothing here opens the process in front. Its id comes from its window, and its file
//! name and path from Windows' own lists of processes, asked by id: anti-cheat refuses
//! handles to a protected game, and nothing here should ask for one. The title is then
//! read from files on disk (Steam's records, the program file's own description).

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use replay_core::games::{self, SteamGames};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, QueryDosDeviceW, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow,
};
use windows::core::{HSTRING, w};

/// The window in front and the id of the process it belongs to, or `None` if no window
/// is. Costs next to nothing, so it is what gets asked every second.
pub fn window() -> Option<(HWND, u32)> {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        (process != 0).then_some((window, process))
    }
}

/// Whether a window fills its display exactly, edge to edge, the way a game does and a
/// maximised window does not (that one hangs over the edges by its border).
pub fn fills_its_display(window: HWND) -> bool {
    unsafe {
        let mut place = RECT::default();
        if GetWindowRect(window, &mut place).is_err() {
            return false;
        }
        let mut display = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
            &mut display,
        )
        .as_bool()
            && place == display.rcMonitor
    }
}

/// A window's width and height, borders included.
pub fn window_size(window: HWND) -> (i32, i32) {
    let mut place = RECT::default();
    let _ = unsafe { GetWindowRect(window, &mut place) };
    (place.right - place.left, place.bottom - place.top)
}

/// Whether a window noted earlier, by its number, still exists.
pub fn is_window(window: isize) -> bool {
    unsafe { IsWindow(Some(HWND(window as _))) }.as_bool()
}

/// Where a process's program file is, or `None` if Windows will not say. Asked of Windows
/// by process id, which needs no handle to the process.
pub fn path_of(process: u32) -> Option<PathBuf> {
    #[repr(C)]
    struct Text {
        bytes: u16,
        room: u16,
        letters: *mut u16,
    }
    #[repr(C)]
    struct ProcessImage {
        process: usize,
        path: Text,
    }
    /// `SystemProcessIdInformation`: the image path of the process with this id.
    const PROCESS_IMAGE: u32 = 0x58;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            class: u32,
            information: *mut c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
    }

    let mut letters = vec![0u16; 1024];
    let mut image = ProcessImage {
        process: process as usize,
        path: Text {
            bytes: 0,
            room: (letters.len() * 2) as u16,
            letters: letters.as_mut_ptr(),
        },
    };
    let status = unsafe {
        NtQuerySystemInformation(
            PROCESS_IMAGE,
            (&raw mut image).cast(),
            size_of::<ProcessImage>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status < 0 {
        return None;
    }
    let length = usize::from(image.path.bytes / 2).min(letters.len());
    with_drive_letter(&String::from_utf16_lossy(&letters[..length]))
}

/// Windows names a program file by its disk (`\Device\HarddiskVolume4\Games\...`); this is
/// the same file by its drive letter.
fn with_drive_letter(by_disk: &str) -> Option<PathBuf> {
    let mut disk = [0u16; 512];
    for letter in 'A'..='Z' {
        let drive = format!("{letter}:");
        let length = unsafe { QueryDosDeviceW(&HSTRING::from(&drive), Some(&mut disk)) } as usize;
        if length == 0 {
            continue;
        }
        // The answer is a list of names; the first is the current one.
        let end = disk.iter().position(|&c| c == 0).unwrap_or(length);
        let name = String::from_utf16_lossy(&disk[..end]);
        if let Some(rest) = by_disk.strip_prefix(&name)
            && rest.starts_with('\\')
        {
            return Some(PathBuf::from(format!("{drive}{rest}")));
        }
    }
    None
}

/// The product a program file says it is part of and what it says it is, either of which
/// may be missing. Read from the file on disk.
pub fn names_in(file: &Path) -> (Option<String>, Option<String>) {
    let path = HSTRING::from(file.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return (None, None);
        }
        let mut details = vec![0u8; size as usize];
        if GetFileVersionInfoW(&path, None, size, details.as_mut_ptr().cast()).is_err() {
            return (None, None);
        }
        let query = |what: &str| -> Option<&[u16]> {
            let mut value = std::ptr::null_mut::<c_void>();
            let mut length = 0u32;
            let found = VerQueryValueW(
                details.as_ptr().cast(),
                &HSTRING::from(what),
                &mut value,
                &mut length,
            );
            (found.as_bool() && !value.is_null() && length > 0)
                .then(|| std::slice::from_raw_parts(value.cast::<u16>(), length as usize))
        };
        // The names are kept per language; the file lists which it has. US English in
        // Unicode is tried last, for a file that lists none.
        let mut languages: Vec<(u16, u16)> = query("\\VarFileInfo\\Translation")
            .map(|pairs| {
                pairs
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| (p[0], p[1]))
                    .collect()
            })
            .unwrap_or_default();
        languages.push((0x0409, 1200));
        let named = |name: &str| {
            languages.iter().find_map(|(language, code_page)| {
                let said = query(&format!(
                    "\\StringFileInfo\\{language:04x}{code_page:04x}\\{name}"
                ))?;
                let end = said.iter().position(|&c| c == 0).unwrap_or(said.len());
                let said = String::from_utf16_lossy(&said[..end]);
                (!said.trim().is_empty()).then_some(said)
            })
        };
        (named("ProductName"), named("FileDescription"))
    }
}

/// Where Steam is installed, by its own note in the registry.
fn steam_folder() -> Option<PathBuf> {
    let mut letters = [0u16; 520];
    let mut bytes = (letters.len() * 2) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("SteamPath"),
            RRF_RT_REG_SZ,
            None,
            Some(letters.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if read.is_err() {
        return None;
    }
    let end = letters.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(String::from_utf16_lossy(&letters[..end])))
}

/// What a program is called and whether it is a game.
pub struct Titles {
    steam: SteamGames,
}

/// A program as a clip is filed: by title, and as a game or not.
pub struct Titled {
    pub title: String,
    /// Where its file is, when Windows would say.
    pub path: Option<PathBuf>,
    /// Steam installed it, or it lives where another shop installs games. A game from
    /// anywhere else is known only by its window filling the display.
    pub game: bool,
}

impl Titles {
    pub fn new() -> Self {
        Self {
            steam: read_steam(),
        }
    }

    /// The title of the program with this process id and file name. A program whose path
    /// Windows will not give is called by its file name.
    pub fn of(&mut self, process: u32, file: &str) -> Titled {
        let Some(path) = path_of(process) else {
            return Titled {
                title: games::title(None, None, None, file),
                path: None,
                game: false,
            };
        };
        let mut steam = self.steam.title_of(&path).map(str::to_owned);
        if steam.is_none() && in_a_steam_library(&path) {
            // Installed since the records were read.
            self.steam = read_steam();
            steam = self.steam.title_of(&path).map(str::to_owned);
        }
        let (product, description) = if steam.is_some() {
            (None, None)
        } else {
            names_in(&path)
        };
        Titled {
            title: games::title(
                steam.as_deref(),
                product.as_deref(),
                description.as_deref(),
                file,
            ),
            game: steam.is_some() || games::in_a_games_folder(&path),
            path: Some(path),
        }
    }
}

fn read_steam() -> SteamGames {
    steam_folder().map_or_else(SteamGames::default, |steam| SteamGames::read(&steam))
}

fn in_a_steam_library(program: &Path) -> bool {
    program
        .to_string_lossy()
        .to_lowercase()
        .contains("\\steamapps\\common\\")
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Every process id now running.
    fn running() -> Vec<u32> {
        let mut found = Vec::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
            while more {
                found.push(entry.th32ProcessID);
                more = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = CloseHandle(snapshot);
        }
        found
    }

    #[test]
    fn this_program_is_found_by_its_process_id() {
        let here = std::env::current_exe().unwrap();
        let found = path_of(std::process::id()).expect("a path for this process");
        assert_eq!(
            found.to_string_lossy().to_lowercase(),
            here.to_string_lossy().to_lowercase()
        );
    }

    /// Prints what every running program would be called and whether it counts as a game:
    /// `cargo test -p replay-recorder every_running_program -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints the programs running on this PC"]
    fn every_running_program() {
        let mut titles = Titles::new();
        let mut lines = std::collections::BTreeSet::new();
        for process in running() {
            let Some(file) = name_of(process) else {
                continue;
            };
            let titled = titles.of(process, &file);
            lines.insert(format!(
                "{:5} {:34} {:34} {}",
                if titled.game { "game" } else { "" },
                file,
                titled.title,
                titled
                    .path
                    .map_or_else(|| "(no path)".to_owned(), |path| path.display().to_string()),
            ));
        }
        for line in lines {
            println!("{line}");
        }
    }
}
