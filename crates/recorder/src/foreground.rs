//! Which app is in front and what it is called, for filing a clip under its name.
//!
//! ⚠️ Nothing here opens the process in front. Its id comes from its window, and its file
//! name and path from Windows' own lists of processes, asked by id: anti-cheat refuses
//! handles to a protected game, and nothing here should ask for one. The title is then
//! read from files on disk (Steam's records, the program file's own description).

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
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow,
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

/// Whether a window noted earlier, by its number, still exists and is still that
/// process's. While it is, the process is running.
pub fn is_window_of(window: isize, process: u32) -> bool {
    let window = HWND(window as _);
    let mut owner = 0;
    unsafe {
        IsWindow(Some(window)).as_bool()
            && GetWindowThreadProcessId(window, Some(&mut owner)) != 0
            && owner == process
    }
}

/// Where a process's program file is, or `None` if Windows will not say. Asked of Windows
/// by process id, which needs no handle to the process.
///
/// ⚠️ No sign that the process is running: Windows goes on answering for one that has
/// ended for as long as anything holds on to it, which can be hours. [`running`] is
/// what says so.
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
    let Some(details) = version_details(file) else {
        return (None, None);
    };
    // The names are kept per language; the file lists which it has. US English in
    // Unicode is tried last, for a file that lists none.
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

/// A program file's version details, as Windows reads them from the file on disk.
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

/// What the length `VerQueryValueW` gives counts: letters for the text of a name, bytes
/// for anything else, such as the list of languages.
#[derive(Clone, Copy)]
enum Counted {
    Letters,
    Bytes,
}

/// One value of a file's version details, as 16-bit units.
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
    // The value lies inside `details`, which Windows read it into.
    (found.as_bool() && !value.is_null() && units > 0)
        .then(|| unsafe { std::slice::from_raw_parts(value.cast::<u16>(), units) })
}

/// The languages and code pages a file's names are kept in, as the file lists them.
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

/// What a program is called and whether it is a game.
pub struct Titles {
    steam: SteamGames,
}

/// A program as a clip is filed: by title, and as a game or not.
pub struct Titled {
    pub title: String,
    /// Steam installed it, or it lives where another shop installs games. A game from
    /// anywhere else is known only by its window filling the display.
    pub game: bool,
    /// The files its logo can be taken from, the best first: Steam's small picture of it,
    /// then its program file. None for a program whose path Windows will not give.
    pub logo: Vec<PathBuf>,
    /// The file holding art of it: Steam's wide picture, for a game Steam has one of.
    pub art: Option<PathBuf>,
}

impl Titles {
    pub fn new() -> Self {
        Self {
            steam: SteamGames::installed(),
        }
    }

    /// The title of the program with this process id and file name. A program whose path
    /// Windows will not give is called by its file name.
    pub fn of(&mut self, process: u32, file: &str) -> Titled {
        let Some(path) = path_of(process) else {
            return Titled {
                title: games::title(None, None, None, file),
                game: false,
                logo: Vec::new(),
                art: None,
            };
        };
        let mut steam = self.steam.title_of(&path).map(str::to_owned);
        if steam.is_none() && games::in_a_steam_library(&path) {
            // Installed since the records were read.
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

/// A process's file name without `.exe`, or `None` if it has gone. This walks the whole
/// process list, so it is asked only when the process in front has changed.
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

/// Every process now running, by its id, with its file name without `.exe`. A process
/// that has ended is not among them, whoever still holds on to it. This walks the whole
/// process list.
pub fn running() -> HashMap<u32, String> {
    let mut running = HashMap::new();
    each_process(|id, _, file| {
        running.insert(id, file.to_owned());
        true
    });
    running
}

/// A running process: its id, the id of the process that started it, and its file name
/// without `.exe`.
pub type Listed = (u32, u32, String);

/// Every process now running. This walks the whole process list, and opens nothing.
pub fn listed() -> Vec<Listed> {
    let mut listed = Vec::new();
    each_process(|id, parent, file| {
        listed.push((id, parent, file.to_owned()));
        true
    });
    listed
}

/// The first process of each Discord running (Discord, Discord PTB, Discord Canary), in
/// order of id: the one that started the rest, so all of that Discord's sound comes from
/// it or from the processes it started.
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

/// When each process now running was started, by its id, in 100 ns units. Asked of Windows
/// for all of them at once, which needs no handle to any. Empty if Windows will not say.
pub fn started() -> HashMap<u32, i64> {
    /// The start of what Windows says of each process (`SYSTEM_PROCESS_INFORMATION`).
    #[repr(C)]
    struct Entry {
        /// How many bytes on the next one starts, 0 for the last.
        next: u32,
        threads: u32,
        counts: [u64; 3],
        started: i64,
        times: [i64; 2],
        name: [usize; 2],
        priority: i32,
        process: usize,
    }
    /// `SystemProcessInformation`: every process, one after another.
    const PROCESSES: u32 = 5;
    /// `STATUS_INFO_LENGTH_MISMATCH`: the room given was too small.
    const TOO_SMALL: i32 = 0xC000_0004_u32 as i32;

    // Held as 8-byte numbers, so that what Windows writes is aligned.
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

/// Walks Windows' list of the processes now running, giving each one's id, the id of the
/// process that started it and its file name without `.exe`, until `each` says to stop.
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
        // Discord's helpers are listed before the one that started them.
        let running = listed(&[
            (4, 1, "explorer"),
            (11, 10, "Discord"),
            (12, 10, "Discord"),
            (10, 7, "Discord"),
            (20, 4, "Game"),
        ]);
        assert_eq!(discords(&running), [10]);
        // Its updater has gone, so the parent named is no process at all.
        assert_eq!(
            discords(&listed(&[(30, 999, "DiscordPTB"), (31, 30, "discordptb")])),
            [30]
        );
        assert!(discords(&listed(&[(4, 1, "explorer")])).is_empty());
        // All three at once, each with a helper, listed in any order.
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
        // Windows' own programs keep their names in one language: US English, Unicode.
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let notepad = system.join(r"System32\notepad.exe");
        let details = version_details(&notepad).expect("notepad's version details");
        // The list's length is in bytes, four to a language, not in letters.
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
        // Held on to after it has ended, as a launcher holds on to its game: Windows
        // still gives its path, and the list of what is running no longer has it.
        let mut ended = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        ended.wait().unwrap();
        assert!(path_of(ended.id()).is_some());
        assert!(!running().contains_key(&ended.id()));
        assert_eq!(name_of(ended.id()), None);
    }

    /// Prints the programs that have ended and that Windows still gives a path for, because
    /// something holds on to them: why a path is no sign that a program is running.
    /// `cargo test -p echo-recorder ended_but_still_named -- --ignored --nocapture`.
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

    /// Prints what every running program would be called and whether it counts as a game:
    /// `cargo test -p echo-recorder every_running_program -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints the programs running on this PC"]
    fn every_running_program() {
        let mut titles = Titles::new();
        let mut lines = std::collections::BTreeSet::new();
        for (process, file) in running() {
            let titled = titles.of(process, &file);
            // Its path is the last of the files its logo comes from; its art comes first.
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
