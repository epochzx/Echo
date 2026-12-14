//! What a game is called. A clip is filed under the game's title ("Battlefield 6"), not
//! its program's file name ("bf6").
//!
//! The title comes from what is already on disk: Steam's own record of what it installed
//! where, and failing that the name the program's file gives itself. Nothing here looks at
//! a running game.

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::w;

use crate::library::folder_name;

/// The games Steam has installed, by the folder each lives in.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SteamGames {
    games: Vec<SteamGame>,
    /// Where Steam keeps its pictures of games, a folder for each by its number.
    pictures: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SteamGame {
    /// The game's folder, lower case with a trailing backslash.
    folder: String,
    title: String,
    /// The number Steam knows the game by.
    number: String,
}

impl SteamGames {
    /// Reads Steam's records from wherever Steam is installed on this PC, by its own note
    /// in the registry. No Steam installed gives no games.
    pub fn installed() -> Self {
        steam_folder().map_or_else(Self::default, |steam| Self::read(&steam))
    }

    /// Reads Steam's records under `steam`, the folder Steam itself is installed in. Steam
    /// keeps a list of its libraries there, and in each library one small file per game
    /// naming the game and its folder. A Steam that is not there gives no games.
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
                // The record is named by the game's number.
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
            // Steam writes its own folder with forward slashes; taken apart and put back
            // together it is spelled as Windows spells a path.
            pictures: steam
                .components()
                .collect::<PathBuf>()
                .join("appcache")
                .join("librarycache"),
        }
    }

    /// The title of the Steam game `program` belongs to, if it belongs to one.
    pub fn title_of(&self, program: &Path) -> Option<&str> {
        self.game_of(program).map(|game| game.title.as_str())
    }

    /// Steam's own small picture of the game `program` belongs to, the one beside the
    /// game's name in Steam's list, if Steam has it on disk: a JPEG named by forty
    /// hexadecimal digits in the game's folder of pictures. The newest, if there are several.
    ///
    /// ⚠️ Steam does not document where it keeps these. One that is not found is no
    /// picture, never an error.
    pub fn icon_of(&self, program: &Path) -> Option<PathBuf> {
        let game = self.game_of(program)?;
        self.icon_in(&game.number)
    }

    /// Steam's own small picture of the game named `game`, if Steam has it installed and
    /// its picture on disk. Names are compared as clip folders are ([`same`]), so a clip's
    /// folder name matches a title that holds characters Windows forbids.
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

    /// Steam's wide picture of the game `program` belongs to, the art across the top of
    /// the game's page in Steam's library, with no title written on it: `library_hero.jpg`
    /// in the game's folder of pictures, or in a folder inside that one. The newest, if
    /// there are several.
    ///
    /// ⚠️ As little documented as [`Self::icon_of`]'s.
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

/// Whether a file in a game's folder of Steam's pictures is the game's small picture, which
/// alone is named by forty hexadecimal digits: the others are `header.jpg`, `logo.png` and
/// the like.
fn named_as_an_icon(file: &str) -> bool {
    file.rsplit_once('.').is_some_and(|(name, kind)| {
        kind.eq_ignore_ascii_case("jpg")
            && name.len() == 40
            && name.chars().all(|digit| digit.is_ascii_hexdigit())
    })
}

/// A shop title written all in capitals ("WARDOGS") as the game's own folder writes the
/// same word ("Wardogs"). A title the folder does not repeat is left alone: "DOOM" in a
/// folder called "DOOM" stays "DOOM".
fn as_its_folder_spells_it(title: String, folder: &str) -> String {
    let shouted = !title.chars().any(char::is_lowercase);
    let same_word = title.to_lowercase() == folder.to_lowercase();
    if shouted && same_word && folder.chars().any(char::is_lowercase) {
        folder.to_owned()
    } else {
        title
    }
}

/// Programs whose window can fill the display without being a game, by file name, lower
/// case: browsers and players showing a video full screen, Discord showing a stream, and
/// Windows' own lock and sign-in screens, whose processes never end.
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

/// Whether a program filling the display counts as a game. True for all but the few
/// programs known to fill it with something else.
pub fn a_game_when_full_screen(file: &str) -> bool {
    let file = file.to_lowercase();
    !FULL_SCREEN_BUT_NOT_GAMES.contains(&file.as_str())
}

/// What is filed under and shown for the desktop itself, when no game is being recorded.
pub const DESKTOP: &str = "Desktop";

/// Where a Steam library keeps its games, as it appears in a program's path, lower case.
const STEAM_GAMES: &str = "\\steamapps\\common\\";

/// Folders the game shops install games into, as they appear in a program's path, lower
/// case. A program under one of these is a game.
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

/// The shops' own programs, which live in those folders too and are not games.
const NOT_GAMES: [&str; 3] = ["\\launcher\\", "\\riot client\\", "\\steamworks shared\\"];

/// Whether a program lives where a game shop installs games. This is one of the ways a
/// game is known; Steam's records and a window filling the display are the others.
pub fn in_a_games_folder(program: &Path) -> bool {
    let program = comparable(program);
    GAME_FOLDERS.iter().any(|folder| program.contains(folder))
        && !NOT_GAMES.iter().any(|folder| program.contains(folder))
}

/// Whether a program lives in a Steam library, whatever Steam's records say of it.
pub fn in_a_steam_library(program: &Path) -> bool {
    comparable(program).contains(STEAM_GAMES)
}

/// Whether the settings exclude a program: one of `excluded` names it, by its title or by
/// its file name without `.exe`. Names are compared as the folders clips are filed in and
/// with capitals ignored, so a game is excluded by its title ("Call of Duty: Black Ops 7")
/// and by the name of its folder of clips ("Call of Duty Black Ops 7") alike.
pub fn excluded(excluded: &[String], title: &str, file: &str) -> bool {
    let file = file.to_lowercase();
    excluded
        .iter()
        .any(|name| same(name, title) || name.to_lowercase() == file)
}

/// Whether two names are one game's: the same once each is spelled as its folder of clips
/// is, with capitals ignored.
pub fn same(one: &str, other: &str) -> bool {
    folder_name(one).to_lowercase() == folder_name(other).to_lowercase()
}

/// A path in the one spelling two paths to the same place share: lower case, backslashes,
/// none doubled and none at the end.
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

/// Every value written against `key` in one of Steam's records, which are lines of
/// `"key"  "value"` with backslashes doubled.
fn values<'a>(record: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    record.lines().filter_map(move |line| {
        let mut quoted = line.trim().split('"');
        // Split on quotes: before the key, the key, between, the value.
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

/// A title without the marks a shop puts on it: "Battlefield™ 6" is "Battlefield 6".
pub fn tidy(title: &str) -> String {
    let plain: String = title
        .chars()
        .filter(|mark| !matches!(mark, '\u{2122}' | '\u{ae}' | '\u{a9}' | '\u{2120}'))
        .collect();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The title to show for a program, from the best source there is: Steam's name for the
/// game, then the product the file says it is part of, then what the file says it is, then
/// the file's own name.
///
/// Windows' own programs all give Windows as their product, so for them the description is
/// the name ("Notepad"), and the desktop itself is "Desktop".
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
        // However the path is spelled, and however deep the program sits.
        let deep = second
            .join("STEAMAPPS")
            .join("common")
            .join("wardogs")
            .join("Wardogs")
            .join("Binaries")
            .join("Win64")
            .join("WardogsClient-Win64-Shipping.exe");
        assert_eq!(games.title_of(&deep), Some("Wardogs"));
        // A folder that only starts with a game's name is not that game.
        assert_eq!(
            games.title_of(&common.join("Battlefield 6 Beta").join("bf6.exe")),
            None
        );
        assert_eq!(games.title_of(Path::new("C:\\Windows\\notepad.exe")), None);

        // Steam's small picture of a game is the file named by forty digits in the folder
        // of pictures named by the game's number, and no other file there.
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
        // A game with no folder of pictures has none, and neither has what is no game.
        assert_eq!(games.icon_of(&deep), None);
        assert_eq!(games.icon_of(Path::new("C:\\Windows\\notepad.exe")), None);

        // Its wide picture is the one called `library_hero.jpg`, in that folder or in a
        // folder inside it, and not the blurred one beside it.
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
    fn a_game_is_excluded_by_its_title_its_folder_or_its_file() {
        let list = [
            "Mini Metro".to_owned(),
            "Call of Duty Black Ops 7".to_owned(),
            "robloxplayerbeta".to_owned(),
        ];
        assert!(excluded(&list, "Mini Metro", "MiniMetro"));
        assert!(excluded(&list, "mini metro", "MiniMetro"));
        // Named as its folder of clips is, which has lost what Windows forbids in a name.
        assert!(excluded(&list, "Call of Duty: Black Ops 7", "cod"));
        // Named by its program's file.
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
