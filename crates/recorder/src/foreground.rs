use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use echo_core::games::{self, SteamGames};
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
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow,
};
use windows::core::HSTRING;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        class: u32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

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

// exact monitor rect match excludes maximized windows with border overhang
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

// windows' own copy of the title, no message sent to the program
pub fn title_of(window: HWND) -> String {
    let mut letters = [0u16; 256];
    let length = unsafe { GetWindowTextW(window, &mut letters) };
    String::from_utf16_lossy(&letters[..usize::try_from(length).unwrap_or(0)])
}

pub fn window_size(window: HWND) -> (i32, i32) {
    let mut place = RECT::default();
    let _ = unsafe { GetWindowRect(window, &mut place) };
    (place.right - place.left, place.bottom - place.top)
}

pub fn is_window_of(window: isize, process: u32) -> bool {
    let window = HWND(window as _);
    let mut owner = 0;
    unsafe {
        IsWindow(Some(window)).as_bool()
            && GetWindowThreadProcessId(window, Some(&mut owner)) != 0
            && owner == process
    }
}

pub fn is_minimized(window: isize) -> bool {
    unsafe { IsIconic(HWND(window as _)).as_bool() }
}

// queries image path by pid without opening process; still succeeds for exited zombies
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
    // system process id information class
    const PROCESS_IMAGE: u32 = 0x58;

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

// converts nt device path to drive letter path
fn with_drive_letter(by_disk: &str) -> Option<PathBuf> {
    let mut disk = [0u16; 512];
    for letter in 'A'..='Z' {
        let drive = format!("{letter}:");
        let length = unsafe { QueryDosDeviceW(&HSTRING::from(&drive), Some(&mut disk)) } as usize;
        if length == 0 {
            continue;
        }
        // first null-terminated target in list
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

// product name and file description from exe version info
pub fn names_in(file: &Path) -> (Option<String>, Option<String>) {
    let Some(details) = version_details(file) else {
        return (None, None);
    };
    // fallback to us english utf-16 if translation table missing
    let mut languages = languages_in(&details);
    languages.push((0x0409, 1200));
    let named = |name: &str| {
        languages.iter().find_map(|(language, code_page)| {
            let said = version_value(
                &details,
                &format!("\\StringFileInfo\\{language:04x}{code_page:04x}\\{name}"),
                Counted::Letters,
            )?;
            let end = said.iter().position(|&c| c == 0).unwrap_or(said.len());
            let said = String::from_utf16_lossy(&said[..end]);
            (!said.trim().is_empty()).then_some(said)
        })
    };
    (named("ProductName"), named("FileDescription"))
}

fn version_details(file: &Path) -> Option<Vec<u8>> {
    let path = HSTRING::from(file.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut details = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, details.as_mut_ptr().cast()).ok()?;
        Some(details)
    }
}

// ver query value length unit: utf-16 chars for strings, bytes for binary
#[derive(Clone, Copy)]
enum Counted {
    Letters,
    Bytes,
}

fn version_value<'a>(details: &'a [u8], what: &str, counted: Counted) -> Option<&'a [u16]> {
    let mut value = std::ptr::null_mut::<c_void>();
    let mut length = 0u32;
    let found = unsafe {
        VerQueryValueW(
            details.as_ptr().cast(),
            &HSTRING::from(what),
            &mut value,
            &mut length,
        )
    };
    let units = match counted {
        Counted::Letters => length as usize,
        Counted::Bytes => length as usize / 2,
    };
    // returned pointer aliases details buffer
    (found.as_bool() && !value.is_null() && units > 0)
        .then(|| unsafe { std::slice::from_raw_parts(value.cast::<u16>(), units) })
}

fn languages_in(details: &[u8]) -> Vec<(u16, u16)> {
    version_value(details, "\\VarFileInfo\\Translation", Counted::Bytes).map_or_else(
        Vec::new,
        |pairs| {
            pairs
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| (p[0], p[1]))
                .collect()
        },
    )
}

pub struct Titles {
    steam: SteamGames,
}

pub struct Titled {
    pub title: String,
    // installed in steam or known game library
    pub game: bool,
    // logo sources in priority order: steam icon then exe
    pub logo: Vec<PathBuf>,
    // steam wide header art
    pub art: Option<PathBuf>,
}

impl Titles {
    pub fn new() -> Self {
        Self {
            steam: SteamGames::installed(),
        }
    }

    pub fn of(&mut self, process: u32, file: &str) -> Titled {
        let Some(path) = path_of(process) else {
            return Titled {
                title: games::title(None, None, None, file),
                game: false,
                logo: Vec::new(),
                art: None,
            };
        };
        if games::is_minecrafts_java(&path, file) {
            return Titled {
                title: games::MINECRAFT.to_owned(),
                game: true,
                // the program's icon is java's
                logo: Vec::new(),
                art: None,
            };
        }
        let mut steam = self.steam.title_of(&path).map(str::to_owned);
        if steam.is_none() && games::in_a_steam_library(&path) {
            // rescan steam libraries for newly installed game
            self.steam = SteamGames::installed();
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
            art: self.steam.art_of(&path),
            logo: self
                .steam
                .icon_of(&path)
                .into_iter()
                .chain([path])
                .collect(),
        }
    }
}

// exe stem by pid via process snapshot
pub fn name_of(process: u32) -> Option<String> {
    let mut name = None;
    each_process(|id, _, file| {
        if id == process {
            name = Some(file.to_owned());
        }
        name.is_none()
    });
    name
}

// active pids to exe stems; excludes exited zombies
pub fn running() -> HashMap<u32, String> {
    let mut running = HashMap::new();
    each_process(|id, _, file| {
        running.insert(id, file.to_owned());
        true
    });
    running
}

// (pid, parent pid, exe stem)
pub type Listed = (u32, u32, String);

pub fn listed() -> Vec<Listed> {
    let mut listed = Vec::new();
    each_process(|id, parent, file| {
        listed.push((id, parent, file.to_owned()));
        true
    });
    listed
}

// root pid of each running discord instance, sorted
pub fn discords(listed: &[Listed]) -> Vec<u32> {
    let is_discord = |file: &str| {
        ["Discord", "DiscordPTB", "DiscordCanary"]
            .iter()
            .any(|name| file.eq_ignore_ascii_case(name))
    };
    let discord: Vec<u32> = listed
        .iter()
        .filter(|(_, _, file)| is_discord(file))
        .map(|(id, _, _)| *id)
        .collect();
    let mut first: Vec<u32> = listed
        .iter()
        .filter(|(_, parent, file)| is_discord(file) && !discord.contains(parent))
        .map(|(id, _, _)| *id)
        .collect();
    first.sort_unstable();
    first
}

// process start times by pid in 100 ns units without opening processes
pub fn started() -> HashMap<u32, i64> {
    // prefix of system process information
    #[repr(C)]
    struct Entry {
        // byte offset to next entry, 0 on last
        next: u32,
        threads: u32,
        counts: [u64; 3],
        started: i64,
        times: [i64; 2],
        name: [usize; 2],
        priority: i32,
        process: usize,
    }
    // system process information class
    const PROCESSES: u32 = 5;
    // status info length mismatch
    const TOO_SMALL: i32 = 0xC000_0004_u32 as i32;

    // 8-byte aligned buffer
    let mut room = vec![0u64; 1 << 16];
    for _ in 0..6 {
        let bytes = room.len() * size_of::<u64>();
        let status = unsafe {
            NtQuerySystemInformation(
                PROCESSES,
                room.as_mut_ptr().cast(),
                bytes as u32,
                std::ptr::null_mut(),
            )
        };
        if status == TOO_SMALL {
            room = vec![0; room.len() * 2];
            continue;
        }
        if status < 0 {
            break;
        }
        let mut started = HashMap::new();
        let mut at = 0;
        while at + size_of::<Entry>() <= bytes {
            let entry: Entry = unsafe {
                room.as_ptr()
                    .cast::<u8>()
                    .add(at)
                    .cast::<Entry>()
                    .read_unaligned()
            };
            started.insert(entry.process as u32, entry.started);
            if entry.next == 0 {
                break;
            }
            at += entry.next as usize;
        }
        return started;
    }
    HashMap::new()
}

fn each_process(mut each: impl FnMut(u32, u32, &str) -> bool) {
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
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
            if !each(entry.th32ProcessID, entry.th32ParentProcessID, stem) {
                break;
            }
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_is_the_process_that_started_the_others() {
        let listed = |rows: &[(u32, u32, &str)]| -> Vec<(u32, u32, String)> {
            rows.iter()
                .map(|(id, parent, file)| (*id, *parent, (*file).to_owned()))
                .collect()
        };
        let running = listed(&[
            (4, 1, "explorer"),
            (11, 10, "Discord"),
            (12, 10, "Discord"),
            (10, 7, "Discord"),
            (20, 4, "Game"),
        ]);
        assert_eq!(discords(&running), [10]);
        assert_eq!(
            discords(&listed(&[(30, 999, "DiscordPTB"), (31, 30, "discordptb")])),
            [30]
        );
        assert!(discords(&listed(&[(4, 1, "explorer")])).is_empty());
        assert_eq!(
            discords(&listed(&[
                (50, 4, "DiscordCanary"),
                (51, 50, "DiscordCanary"),
                (31, 30, "DiscordPTB"),
                (30, 4, "DiscordPTB"),
                (10, 7, "Discord"),
                (11, 10, "Discord"),
            ])),
            [10, 30, 50]
        );
    }

    #[test]
    fn this_program_is_said_to_have_started_after_the_one_that_started_it() {
        let started = started();
        let (_, parent, _) = listed()
            .into_iter()
            .find(|(id, _, _)| *id == std::process::id())
            .unwrap();
        assert!(started[&parent] <= started[&std::process::id()]);
    }

    #[test]
    fn a_files_languages_are_read_as_long_as_the_list_is() {
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let notepad = system.join(r"System32\notepad.exe");
        let details = version_details(&notepad).expect("notepad's version details");
        assert_eq!(languages_in(&details), [(0x0409, 1200)]);
        let (product, described) = names_in(&notepad);
        assert!(product.is_some_and(|product| product.contains("Windows")));
        assert!(described.is_some());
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

    #[test]
    fn this_program_is_among_those_running_and_one_that_ended_is_not() {
        let here = std::env::current_exe().unwrap();
        let file = here.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!(running().get(&std::process::id()), Some(&file));
        assert_eq!(name_of(std::process::id()), Some(file));
        let mut ended = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        ended.wait().unwrap();
        assert!(path_of(ended.id()).is_some());
        assert!(!running().contains_key(&ended.id()));
        assert_eq!(name_of(ended.id()), None);
    }

    #[test]
    #[ignore = "prints the programs that have ended on this PC"]
    fn ended_but_still_named() {
        let running = running();
        for process in (4..100_000).step_by(4) {
            if !running.contains_key(&process)
                && let Some(path) = path_of(process)
            {
                println!("{process:6} {}", path.display());
            }
        }
    }

    #[test]
    #[ignore = "prints the programs running on this PC"]
    fn every_running_program() {
        let mut titles = Titles::new();
        let mut lines = std::collections::BTreeSet::new();
        for (process, file) in running() {
            let titled = titles.of(process, &file);
            let logo: Vec<String> = titled
                .art
                .iter()
                .chain(&titled.logo)
                .map(|file| file.display().to_string())
                .collect();
            lines.insert(format!(
                "{:5} {:34} {:34} {}",
                if titled.game { "game" } else { "" },
                file,
                titled.title,
                if logo.is_empty() {
                    "(no path)".to_owned()
                } else {
                    logo.join(" | ")
                },
            ));
        }
        for line in lines {
            println!("{line}");
        }
    }
}
