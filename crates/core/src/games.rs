use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::w;

use crate::library::folder_name;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SteamGames {
    games: Vec<SteamGame>,
    // steam librarycache root
    pictures: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SteamGame {
    // lowercase path with trailing backslash
    folder: String,
    title: String,
    // steam appid
    number: String,
}

impl SteamGames {
    pub fn installed() -> Self {
        steam_folder().map_or_else(Self::default, |steam| Self::read(&steam))
    }

    pub fn read(steam: &Path) -> Self {
        let mut libraries = vec![steam.to_owned()];
        if let Ok(list) = fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")) {
            libraries.extend(values(&list, "path").map(PathBuf::from));
        }
        let mut games = Vec::new();
        for library in libraries {
            let apps = library.join("steamapps");
            for entry in fs::read_dir(&apps).into_iter().flatten().flatten() {
                let file = entry.file_name();
                let file = file.to_string_lossy();
                let Some(number) = file
                    .strip_prefix("appmanifest_")
                    .and_then(|rest| rest.strip_suffix(".acf"))
                else {
                    continue;
                };
                let Ok(record) = fs::read_to_string(entry.path()) else {
                    continue;
                };
                let name = values(&record, "name").next();
                let folder = values(&record, "installdir").next();
                if let (Some(name), Some(folder)) = (name, folder) {
                    let title = as_its_folder_spells_it(tidy(&name), &folder);
                    let folder = comparable(&apps.join("common").join(folder)) + "\\";
                    if !games.iter().any(|known: &SteamGame| known.folder == folder) {
                        games.push(SteamGame {
                            folder,
                            title,
                            number: number.to_owned(),
                        });
                    }
                }
            }
        }
        Self {
            games,
            // normalize forward slashes from steam registry path
            pictures: steam
                .components()
                .collect::<PathBuf>()
                .join("appcache")
                .join("librarycache"),
        }
    }

    pub fn title_of(&self, program: &Path) -> Option<&str> {
        self.game_of(program).map(|game| game.title.as_str())
    }

    // newest 40-hex-digit jpg in undocumented steam librarycache
    pub fn icon_of(&self, program: &Path) -> Option<PathBuf> {
        let game = self.game_of(program)?;
        self.icon_in(&game.number)
    }

    // matches sanitized folder names
    pub fn icon_for(&self, game: &str) -> Option<PathBuf> {
        let game = self.games.iter().find(|known| same(&known.title, game))?;
        self.icon_in(&game.number)
    }

    fn icon_in(&self, number: &str) -> Option<PathBuf> {
        fs::read_dir(self.pictures.join(number))
            .ok()?
            .flatten()
            .filter(|entry| named_as_an_icon(&entry.file_name().to_string_lossy()))
            .max_by_key(|entry| entry.metadata().and_then(|file| file.modified()).ok())
            .map(|entry| entry.path())
    }

    // newest library_hero.jpg in undocumented steam librarycache
    pub fn art_of(&self, program: &Path) -> Option<PathBuf> {
        const ART: &str = "library_hero.jpg";
        let folder = self.pictures.join(&self.game_of(program)?.number);
        let inside = fs::read_dir(&folder)
            .ok()?
            .flatten()
            .map(|entry| entry.path().join(ART));
        std::iter::once(folder.join(ART))
            .chain(inside)
            .filter_map(|file| {
                let about = fs::metadata(&file).ok().filter(fs::Metadata::is_file)?;
                Some((about.modified().ok(), file))
            })
            .max_by_key(|(changed, _)| *changed)
            .map(|(_, file)| file)
    }

    fn game_of(&self, program: &Path) -> Option<&SteamGame> {
        let program = comparable(program);
        self.games
            .iter()
            .find(|game| program.starts_with(game.folder.as_str()))
    }
}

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

// steam icons are 40-char sha1 hex jpgs
fn named_as_an_icon(file: &str) -> bool {
    file.rsplit_once('.').is_some_and(|(name, kind)| {
        kind.eq_ignore_ascii_case("jpg")
            && name.len() == 40
            && name.chars().all(|digit| digit.is_ascii_hexdigit())
    })
}

// use folder casing when store title is all caps and matches
fn as_its_folder_spells_it(title: String, folder: &str) -> String {
    let shouted = !title.chars().any(char::is_lowercase);
    let same_word = title.to_lowercase() == folder.to_lowercase();
    if shouted && same_word && folder.chars().any(char::is_lowercase) {
        folder.to_owned()
    } else {
        title
    }
}

// lowercase exe stems ignored when fullscreen
const FULL_SCREEN_BUT_NOT_GAMES: [&str; 17] = [
    "chrome",
    "msedge",
    "firefox",
    "brave",
    "opera",
    "vivaldi",
    "arc",
    "vlc",
    "mpv",
    "mpc-hc64",
    "wmplayer",
    "explorer",
    "discord",
    "discordptb",
    "discordcanary",
    "lockapp",
    "logonui",
];

pub fn a_game_when_full_screen(file: &str) -> bool {
    let file = file.to_lowercase();
    !FULL_SCREEN_BUT_NOT_GAMES.contains(&file.as_str())
}

pub const DESKTOP: &str = "Desktop";

const STEAM_GAMES: &str = "\\steamapps\\common\\";

// lowercase path substrings marking game installs
const GAME_FOLDERS: [&str; 9] = [
    STEAM_GAMES,
    "\\epic games\\",
    "\\xboxgames\\",
    "\\ea games\\",
    "\\riot games\\",
    "\\rockstar games\\",
    "\\roblox\\versions\\",
    "\\ubisoft game launcher\\games\\",
    "\\gog galaxy\\games\\",
];

// store launchers inside game install trees
const NOT_GAMES: [&str; 3] = ["\\launcher\\", "\\riot client\\", "\\steamworks shared\\"];

pub fn in_a_games_folder(program: &Path) -> bool {
    let program = comparable(program);
    GAME_FOLDERS.iter().any(|folder| program.contains(folder))
        && !NOT_GAMES.iter().any(|folder| program.contains(folder))
}

pub fn in_a_steam_library(program: &Path) -> bool {
    comparable(program).contains(STEAM_GAMES)
}

pub const MINECRAFT: &str = "Minecraft";

// lowercase path substring of the java modrinth installs for minecraft
const MINECRAFT_JAVA: &str = "\\modrinthapp\\meta\\java_versions\\";

// lowercase starts of java window titles that are not the game's
const NOT_MINECRAFT: [&str; 2] = ["minecraft server", "minecraft launcher"];

fn is_java(file: &str) -> bool {
    file.eq_ignore_ascii_case("javaw") || file.eq_ignore_ascii_case("java")
}

pub fn is_minecrafts_java(program: &Path, file: &str) -> bool {
    is_java(file) && comparable(program).contains(MINECRAFT_JAVA)
}

// minecraft runs as java, told apart by its window title
pub fn is_minecraft(file: &str, window_title: &str) -> bool {
    let title = window_title.trim_start().to_lowercase();
    is_java(file)
        && title.starts_with("minecraft")
        && !NOT_MINECRAFT.iter().any(|other| title.starts_with(other))
}

// matches sanitized title or exe stem case-insensitively
pub fn excluded(excluded: &[String], title: &str, file: &str) -> bool {
    let file = file.to_lowercase();
    excluded
        .iter()
        .any(|name| same(name, title) || name.to_lowercase() == file)
}

// case-insensitive comparison after folder name sanitization
pub fn same(one: &str, other: &str) -> bool {
    folder_name(one).to_lowercase() == folder_name(other).to_lowercase()
}

// normalized lowercase backslash path without duplicate or trailing separators
fn comparable(path: &Path) -> String {
    let mut spelled = String::new();
    for part in path
        .to_string_lossy()
        .split(['\\', '/'])
        .filter(|part| !part.is_empty())
    {
        if !spelled.is_empty() {
            spelled.push('\\');
        }
        spelled.push_str(&part.to_lowercase());
    }
    spelled
}

// parses steam vdf key-value pairs and unescapes backslashes
fn values<'a>(record: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    record.lines().filter_map(move |line| {
        let mut quoted = line.trim().split('"');
        let (_, found, _, value) = (
            quoted.next()?,
            quoted.next()?,
            quoted.next()?,
            quoted.next()?,
        );
        found
            .eq_ignore_ascii_case(key)
            .then(|| value.replace("\\\\", "\\"))
    })
}

// strips trademark symbols and collapses whitespace
pub fn tidy(title: &str) -> String {
    let plain: String = title
        .chars()
        .filter(|mark| !matches!(mark, '\u{2122}' | '\u{ae}' | '\u{a9}' | '\u{2120}'))
        .collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

// prefers steam, then product (skipping windows os), description, exe stem
pub fn title(
    steam: Option<&str>,
    product: Option<&str>,
    description: Option<&str>,
    file: &str,
) -> String {
    if let Some(steam) = steam.map(tidy).filter(|title| !title.is_empty()) {
        return steam;
    }
    if file.eq_ignore_ascii_case("explorer") {
        return DESKTOP.to_owned();
    }
    let product = product
        .map(tidy)
        .filter(|product| !product.is_empty() && !product.contains("Operating System"));
    let description = description.map(tidy).filter(|said| !said.is_empty());
    product.or(description).unwrap_or_else(|| file.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shop_marks_are_dropped_from_a_title() {
        assert_eq!(tidy("Battlefield\u{2122} 6"), "Battlefield 6");
        assert_eq!(tidy("Call of Duty\u{ae}"), "Call of Duty");
        assert_eq!(
            tidy("The Last of Us\u{2122} Part II  Remastered"),
            "The Last of Us Part II Remastered"
        );
        assert_eq!(tidy("WARDOGS"), "WARDOGS");
    }

    #[test]
    fn a_title_in_capitals_is_spelled_as_its_folder_spells_it() {
        let spelled = |title: &str, folder: &str| as_its_folder_spells_it(title.to_owned(), folder);
        assert_eq!(spelled("WARDOGS", "Wardogs"), "Wardogs");
        assert_eq!(spelled("DOOM", "DOOM"), "DOOM");
        assert_eq!(
            spelled("PUBG: BATTLEGROUNDS", "PUBG"),
            "PUBG: BATTLEGROUNDS"
        );
        assert_eq!(spelled("Battlefield 6", "battlefield 6"), "Battlefield 6");
    }

    #[test]
    fn a_browser_filling_the_display_is_not_a_game() {
        assert!(!a_game_when_full_screen("chrome"));
        assert!(!a_game_when_full_screen("Explorer"));
        assert!(!a_game_when_full_screen("Discord"));
        assert!(!a_game_when_full_screen("LockApp"));
        assert!(a_game_when_full_screen("RobloxPlayerBeta"));
    }

    #[test]
    fn a_steam_record_gives_up_its_values() {
        let record = "\"AppState\"\n{\n\t\"appid\"\t\t\"2807960\"\n\t\"name\"\t\t\"Battlefield\u{2122} 6\"\n\t\"installdir\"\t\t\"Battlefield 6\"\n}\n";
        assert_eq!(
            values(record, "name").collect::<Vec<_>>(),
            ["Battlefield\u{2122} 6"]
        );
        assert_eq!(
            values(record, "installdir").collect::<Vec<_>>(),
            ["Battlefield 6"]
        );
        assert_eq!(values(record, "AppState").count(), 0);
        let list = "\t\t\"path\"\t\t\"E:\\\\SteamLibrary\"\n";
        assert_eq!(
            values(list, "path").collect::<Vec<_>>(),
            ["E:\\SteamLibrary"]
        );
    }

    #[test]
    fn a_program_in_a_steam_game_has_that_games_title() {
        let root = std::env::temp_dir().join(format!("echo-games-test-{}", std::process::id()));
        let steam = root.join("Steam");
        let second = root.join("Second Library");
        fs::create_dir_all(steam.join("steamapps")).unwrap();
        fs::create_dir_all(second.join("steamapps")).unwrap();
        fs::write(
            steam.join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                steam.display().to_string().replace('\\', "\\\\"),
                second.display().to_string().replace('\\', "\\\\"),
            ),
        )
        .unwrap();
        fs::write(
            steam.join("steamapps").join("appmanifest_1.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\t\"Battlefield\u{2122} 6\"\n\t\"installdir\"\t\t\"Battlefield 6\"\n}\n",
        )
        .unwrap();
        fs::write(
            second.join("steamapps").join("appmanifest_2.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\t\"WARDOGS\"\n\t\"installdir\"\t\t\"Wardogs\"\n}\n",
        )
        .unwrap();

        let games = SteamGames::read(&steam);
        let common = steam.join("steamapps").join("common");
        assert_eq!(
            games.title_of(&common.join("Battlefield 6").join("bf6.exe")),
            Some("Battlefield 6")
        );
        let deep = second
            .join("STEAMAPPS")
            .join("common")
            .join("wardogs")
            .join("Wardogs")
            .join("Binaries")
            .join("Win64")
            .join("WardogsClient-Win64-Shipping.exe");
        assert_eq!(games.title_of(&deep), Some("Wardogs"));
        assert_eq!(
            games.title_of(&common.join("Battlefield 6 Beta").join("bf6.exe")),
            None
        );
        assert_eq!(games.title_of(Path::new("C:\\Windows\\notepad.exe")), None);

        let bf6 = common.join("Battlefield 6").join("bf6.exe");
        assert_eq!(games.icon_of(&bf6), None);
        let pictures = steam.join("appcache").join("librarycache").join("1");
        fs::create_dir_all(pictures.join("5efba891507f611d94ef6685cc2af7cd0640f55d")).unwrap();
        fs::write(pictures.join("header.jpg"), "").unwrap();
        fs::write(pictures.join("logo.png"), "").unwrap();
        assert_eq!(games.icon_of(&bf6), None);
        let icon = pictures.join("3059e94fb89816fe1929a238ac2b55e8be348408.jpg");
        fs::write(&icon, "").unwrap();
        assert_eq!(games.icon_of(&bf6), Some(icon.clone()));
        assert_eq!(games.icon_for("Battlefield 6"), Some(icon.clone()));
        assert_eq!(games.icon_for("battlefield 6"), Some(icon));
        assert_eq!(games.icon_for("Wardogs"), None);
        assert_eq!(games.icon_for("Desktop"), None);
        assert_eq!(games.icon_of(&deep), None);
        assert_eq!(games.icon_of(Path::new("C:\\Windows\\notepad.exe")), None);

        assert_eq!(games.art_of(&bf6), None);
        let inside = pictures.join("5efba891507f611d94ef6685cc2af7cd0640f55d");
        fs::write(inside.join("library_hero_blur.jpg"), "").unwrap();
        fs::write(inside.join("library_capsule.jpg"), "").unwrap();
        assert_eq!(games.art_of(&bf6), None);
        fs::write(inside.join("library_hero.jpg"), "").unwrap();
        assert_eq!(games.art_of(&bf6), Some(inside.join("library_hero.jpg")));
        fs::remove_file(inside.join("library_hero.jpg")).unwrap();
        fs::write(pictures.join("library_hero.jpg"), "").unwrap();
        assert_eq!(games.art_of(&bf6), Some(pictures.join("library_hero.jpg")));
        assert_eq!(games.art_of(&deep), None);
        assert_eq!(games.art_of(Path::new("C:\\Windows\\notepad.exe")), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_a_file_named_by_forty_digits_is_a_games_small_picture() {
        assert!(named_as_an_icon(
            "3478031915eb3bbb2e8835a209aeafe066cb0d92.jpg"
        ));
        assert!(named_as_an_icon(
            "3478031915EB3BBB2E8835A209AEAFE066CB0D92.JPG"
        ));
        for other in [
            "header.jpg",
            "library_600x900.jpg",
            "logo.png",
            "3478031915eb3bbb2e8835a209aeafe066cb0d92.png",
            "3478031915eb3bbb2e8835a209aeafe066cb0d92",
            "3478031915eb3bbb2e8835a209aeafe066cb0d9.jpg",
            "3478031915eb3bbb2e8835a209aeafe066cb0d9z.jpg",
        ] {
            assert!(!named_as_an_icon(other), "{other}");
        }
    }

    #[test]
    fn a_program_in_a_shops_folder_is_a_game() {
        for game in [
            "C:\\Games\\Steam\\steamapps\\common\\Battlefield 6\\bf6.exe",
            "C:\\Program Files\\Epic Games\\Fortnite\\FortniteGame\\Binaries\\Win64\\FortniteClient-Win64-Shipping.exe",
            "C:\\Riot Games\\VALORANT\\live\\ShooterGame\\Binaries\\Win64\\VALORANT-Win64-Shipping.exe",
            "C:\\Users\\someone\\AppData\\Local\\Roblox\\Versions\\version-1\\RobloxPlayerBeta.exe",
            "C:\\XboxGames\\Some Game\\Content\\game.exe",
            "C:\\Program Files\\Rockstar Games\\Grand Theft Auto V\\GTA5.exe",
        ] {
            assert!(in_a_games_folder(Path::new(game)), "{game}");
        }
        for other in [
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "C:\\Program Files (x86)\\Epic Games\\Launcher\\Portal\\Binaries\\Win64\\EpicGamesLauncher.exe",
            "C:\\Riot Games\\Riot Client\\RiotClientServices.exe",
            "C:\\Program Files\\Rockstar Games\\Launcher\\Launcher.exe",
            "C:\\Games\\Steam\\steam.exe",
        ] {
            assert!(!in_a_games_folder(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn java_with_minecrafts_window_is_minecraft() {
        for title in [
            "Minecraft* 26.3 - Multiplayer (3rd-party Server)",
            "Minecraft 1.8.9",
            "Minecraft: NeoForge Loading...",
        ] {
            assert!(is_minecraft("javaw", title), "{title}");
            assert!(is_minecraft("Java", title), "{title}");
            assert!(!is_minecraft("chrome", title), "{title}");
        }
        for title in [
            "",
            "IntelliJ IDEA",
            "How to play Minecraft",
            "Minecraft server",
            "Minecraft Launcher 1.6.93",
        ] {
            assert!(!is_minecraft("javaw", title), "{title}");
        }
    }

    #[test]
    fn the_java_modrinth_installs_is_minecrafts() {
        let modrinth = Path::new(
            "C:\\Users\\someone\\AppData\\Roaming\\ModrinthApp\\meta\\java_versions\\zulu25\\bin\\javaw.exe",
        );
        assert!(is_minecrafts_java(modrinth, "javaw"));
        assert!(!is_minecrafts_java(modrinth, "keytool"));
        assert!(!is_minecrafts_java(
            Path::new("C:\\Program Files\\Java\\jdk-25\\bin\\javaw.exe"),
            "javaw"
        ));
    }

    #[test]
    fn a_game_is_excluded_by_its_title_its_folder_or_its_file() {
        let list = [
            "Mini Metro".to_owned(),
            "Call of Duty Black Ops 7".to_owned(),
            "robloxplayerbeta".to_owned(),
        ];
        assert!(excluded(&list, "Mini Metro", "MiniMetro"));
        assert!(excluded(&list, "mini metro", "MiniMetro"));
        assert!(excluded(&list, "Call of Duty: Black Ops 7", "cod"));
        assert!(excluded(&list, "Roblox", "RobloxPlayerBeta"));
        assert!(!excluded(&list, "Battlefield 6", "bf6"));
        assert!(!excluded(&list, "Mini Metro 2", "MiniMetro2"));
        assert!(!excluded(&[], "Mini Metro", "MiniMetro"));
    }

    #[test]
    fn no_steam_is_no_games() {
        let games = SteamGames::read(Path::new("Q:\\no\\steam\\here"));
        assert!(games.games.is_empty());
        assert_eq!(games.icon_of(Path::new("C:\\Windows\\notepad.exe")), None);
    }

    #[test]
    fn the_best_name_on_offer_is_the_title() {
        assert_eq!(
            title(Some("Battlefield\u{2122} 6"), Some("x"), Some("y"), "bf6"),
            "Battlefield 6"
        );
        assert_eq!(
            title(
                None,
                Some("Roblox"),
                Some("Roblox Game Client"),
                "RobloxPlayerBeta"
            ),
            "Roblox"
        );
        assert_eq!(
            title(
                None,
                Some("Microsoft\u{ae} Windows\u{ae} Operating System"),
                Some("Notepad"),
                "notepad"
            ),
            "Notepad"
        );
        assert_eq!(
            title(
                None,
                Some("Microsoft\u{ae} Windows\u{ae} Operating System"),
                Some("Windows Explorer"),
                "explorer"
            ),
            "Desktop"
        );
        assert_eq!(title(None, None, Some("  "), "game"), "game");
        assert_eq!(title(None, Some(""), None, "game"), "game");
    }
}
