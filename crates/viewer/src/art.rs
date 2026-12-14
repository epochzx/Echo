//! Where the art behind a game's name comes from: Steam's wide picture of the game on
//! this PC, or, for a game Steam has none of, a picture looked up on SteamGridDB and kept
//! on disk from then on.
//!
//! ⚠️ The lookup is the one thing in this app that goes online. It happens only with a
//! key the user has put in a file, once for each game, and sends SteamGridDB the game's
//! title.

use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use echo_core::config::Config;
use echo_core::games::tidy;
use echo_core::library::folder_name;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader, RgbImage, RgbaImage};
use serde_json::Value;

use crate::logo;
use crate::web::{self, Answer};

/// SteamGridDB's API. The key is sent here and nowhere else.
const API: &str = "https://www.steamgriddb.com/api/v2";
/// The kinds of picture file that can be read, by the end of their names.
const KINDS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
/// Those of them that can be see-through, which a wordmark must be.
const SEE_THROUGH: [&str; 2] = ["png", "webp"];
/// The most a list of games or pictures, and a picture, may weigh.
const MOST_LIST: usize = 4 * 1024 * 1024;
const MOST_PICTURE: usize = 32 * 1024 * 1024;
/// The most pixels a picture may have to be fetched: a small file can hold a huge
/// picture, which would take hundreds of megabytes to read.
const MOST_PIXELS: u64 = 16_000_000;
/// A fetched picture is kept no wider than this: as wide as Steam's own.
const WIDEST: u32 = 1920;
/// How many of a game's pictures are tried before giving up on it for now.
const TRIES: usize = 3;

/// One game is looked up at a time, so that no two write the same picture at once.
static LOOKING: Mutex<()> = Mutex::new(());

/// The folder fetched pictures are kept in, each named after its game.
pub fn folder() -> PathBuf {
    Config::folder().join("Art")
}

/// The file the user puts their SteamGridDB key in, the key and nothing else. It is kept
/// apart from the settings file, which the recorder copies into a note any program can
/// read. ⚠️ The app only ever reads it: there is nowhere in the window to give the key.
fn key_file() -> PathBuf {
    Config::folder().join("steamgriddb.key")
}

/// The key file of whoever built this program, as it was when it was built
/// (`build.rs`), and empty if they had none. It is what the program uses on a PC with no
/// key file of its own. ⚠️ Anyone holding the program can read the key out of it.
const BAKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/steamgriddb.key"));

/// The key to ask SteamGridDB with, if there is one: the key file's on this PC, or else
/// the one baked into the program.
pub fn key() -> Option<String> {
    key_from(fs::read(key_file()).ok().as_deref(), BAKED)
}

/// The key in the key file, or, where there is no file or none that holds a key, the
/// baked one.
fn key_from(file: Option<&[u8]>, baked: &[u8]) -> Option<String> {
    file.and_then(key_in).or_else(|| key_in(baked))
}

/// The key in a file made by hand, however it was saved: as UTF-8 or as the UTF-16 an
/// older PowerShell writes, with or without a mark at its start, and with whatever blank
/// space or line ends around it. `None` unless what is left is one run of 16 to 128
/// letters and digits, so that nothing else put in the file by mistake is ever sent.
fn key_in(file: &[u8]) -> Option<String> {
    let text = match file {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            String::from_utf16(&units).ok()?
        }
        _ => String::from_utf8(file.to_vec()).ok()?,
    };
    let key = text.trim_start_matches('\u{feff}').trim();
    let plain = (16..=128).contains(&key.len()) && key.chars().all(|c| c.is_ascii_alphanumeric());
    plain.then(|| key.to_owned())
}

/// The file to make the art for `game` from, or `None` if there is no art of it. `steam`
/// is Steam's picture of the game, empty if it has none; `folder` is where fetched
/// pictures are kept.
///
/// With a `key`, a game Steam has no picture of is looked up on SteamGridDB, which can
/// take a while: call this off the window's thread.
pub fn find(game: &str, steam: &str, folder: &Path, key: Option<&str>) -> Option<PathBuf> {
    find_with(game, steam, folder, key, web::get)
}

/// [`find`], fetching with `fetch` (an address, the key to send with it, the most bytes).
fn find_with(
    game: &str,
    steam: &str,
    folder: &Path,
    key: Option<&str>,
    fetch: impl Fn(&str, Option<&str>, usize) -> Result<Answer, String>,
) -> Option<PathBuf> {
    // Steam's own comes first, so that a game Steam gains a picture of shows that one.
    if !steam.is_empty() {
        return Some(PathBuf::from(steam));
    }
    let name = folder_name(game);
    // Fetched before.
    let file = folder.join(format!("{name}.jpg"));
    if file.is_file() {
        return Some(file);
    }
    let key = key?;
    // Whoever was looking a game up first may have just kept this one's picture.
    let _looking = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    if file.is_file() {
        return Some(file);
    }
    // Looked up before, and SteamGridDB had nothing.
    let nothing = folder.join(format!("{name}.none"));
    if nothing.exists() {
        return None;
    }
    match look_up(game, key, HEROES, fetch) {
        Ok(Some(picture)) => match keep(&picture, &file) {
            Ok(()) => Some(file),
            Err(e) => {
                eprintln!("art of {game} could not be kept: {e}");
                None
            }
        },
        Ok(None) => {
            // Remembered, so the same game is not asked after again.
            let _ = fs::create_dir_all(folder).and_then(|()| fs::write(&nothing, ""));
            None
        }
        // Not remembered: the internet, or the key, may be right next time.
        Err(why) => {
            eprintln!("art of {game} could not be looked up: {why}");
            None
        }
    }
}

/// The game's wordmark, its title drawn on nothing, as it is kept: trimmed to what is
/// drawn, and only one that can stand for the name in the bar (`logo::wordmark`). `steam`
/// is Steam's wordmark of the game, empty if it has none; `folder` is where fetched
/// pictures are kept. `None` if there is none that can be used.
///
/// With a `key`, a game with none that can be used is looked up on SteamGridDB, which can
/// take a while: call this off the window's thread.
pub fn find_wordmark(
    game: &str,
    steam: &str,
    folder: &Path,
    key: Option<&str>,
) -> Option<RgbaImage> {
    find_wordmark_with(game, steam, folder, key, web::get)
}

/// [`find_wordmark`], fetching with `fetch` (an address, the key to send with it, the most
/// bytes).
fn find_wordmark_with(
    game: &str,
    steam: &str,
    folder: &Path,
    key: Option<&str>,
    fetch: impl Fn(&str, Option<&str>, usize) -> Result<Answer, String>,
) -> Option<RgbaImage> {
    let read = |file: &Path| {
        let picture = image::open(file).ok()?.into_rgba8();
        logo::wordmark(&picture)
    };
    // Steam's own comes first, as its wide picture does.
    if !steam.is_empty()
        && let Some(wordmark) = read(Path::new(steam))
    {
        return Some(wordmark);
    }
    let name = folder_name(game);
    // Fetched before. Named apart from the wide picture, which is looked for by its own
    // name alone.
    let file = folder.join(format!("{name}.logo.png"));
    if file.is_file() {
        return read(&file);
    }
    let key = key?;
    let _looking = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    if file.is_file() {
        return read(&file);
    }
    // Looked up before, and SteamGridDB had none that can be used. Apart from the wide
    // picture's mark: a game can have the one and not the other.
    let nothing = folder.join(format!("{name}.logo.none"));
    if nothing.exists() {
        return None;
    }
    match look_up(game, key, LOGOS, fetch) {
        Ok(Some(wordmark)) => {
            if let Err(e) = keep_png(&wordmark, &file) {
                eprintln!("wordmark of {game} could not be kept: {e}");
            }
            Some(wordmark)
        }
        Ok(None) => {
            let _ = fs::create_dir_all(folder).and_then(|()| fs::write(&nothing, ""));
            None
        }
        Err(why) => {
            eprintln!("wordmark of {game} could not be looked up: {why}");
            None
        }
    }
}

/// A kind of picture SteamGridDB keeps of a game, and how one is told apart and read.
struct Kind<T> {
    /// Its part of the address: `/<it>/game/<id>`.
    called: &'static str,
    /// The addresses of the ones worth trying, the best first.
    sift: fn(&[Value]) -> Vec<String>,
    /// The picture in a fetched file: `Ok(None)` for one that can be read but not used.
    read: fn(&[u8]) -> Result<Option<T>, String>,
    /// How many are tried before giving up on the game for now.
    tries: usize,
}

/// The wide picture behind a game's name.
const HEROES: Kind<RgbImage> = Kind {
    called: "heroes",
    sift: |pictures| pictures_among(pictures, Shape::Wide),
    read: |file| picture_in(file).map(Some),
    tries: TRIES,
};

/// The game's wordmark. More are tried than of the wide pictures, as many are stacked
/// on lines or dark, which are found only once fetched.
const LOGOS: Kind<RgbaImage> = Kind {
    called: "logos",
    sift: |pictures| pictures_among(pictures, Shape::OnNothing),
    read: |file| Ok(logo::wordmark(&decoded(file)?.into_rgba8())),
    tries: 6,
};

/// Asks SteamGridDB for a picture of `game` of this kind. `Ok(None)` when it knows no
/// such game or has no picture of it that can be used; an error when it could not be
/// asked.
fn look_up<T>(
    game: &str,
    key: &str,
    kind: Kind<T>,
    fetch: impl Fn(&str, Option<&str>, usize) -> Result<Answer, String>,
) -> Result<Option<T>, String> {
    let ask = |address: &str| listed(&fetch(address, Some(key), MOST_LIST)?);
    let games = ask(&format!(
        "{API}/search/autocomplete/{}",
        in_an_address(game)
    ))?;
    let Some(id) = game_among(&games, game) else {
        return Ok(None);
    };
    let pictures = ask(&format!("{API}/{}/game/{id}", kind.called))?;
    let mut failed = None;
    for address in (kind.sift)(&pictures).into_iter().take(kind.tries) {
        // The picture itself is fetched without the key.
        let read = fetch(&address, None, MOST_PICTURE).and_then(|answer| {
            if answer.status == 200 {
                (kind.read)(&answer.body)
            } else {
                Err(format!("status {} for a picture", answer.status))
            }
        });
        match read {
            Ok(Some(picture)) => return Ok(Some(picture)),
            // Read, and of no use: no reason to ask again.
            Ok(None) => {}
            Err(why) => failed = Some(why),
        }
    }
    failed.map_or(Ok(None), Err)
}

/// The list in one of SteamGridDB's answers, which are `{"success": true, "data": [..]}`.
/// "Not found" is an empty list; any other refusal is an error, with the reason it gave.
fn listed(answer: &Answer) -> Result<Vec<Value>, String> {
    if answer.status == 404 {
        return Ok(Vec::new());
    }
    let said: Value = serde_json::from_slice(&answer.body).map_err(|e| {
        format!(
            "status {}, and no answer that can be read: {e}",
            answer.status
        )
    })?;
    if answer.status == 200 && said["success"] == Value::Bool(true) {
        return Ok(said["data"].as_array().cloned().unwrap_or_default());
    }
    let reasons: Vec<&str> = said["errors"]
        .as_array()
        .map(|errors| errors.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    Err(format!("status {}: {}", answer.status, reasons.join(", ")))
}

/// Which of the games a search found is `title`: the one of the same name, or failing
/// that the first, taken on trust to be the nearest. Its id there.
fn game_among(games: &[Value], title: &str) -> Option<u64> {
    let wanted = plain(title);
    games
        .iter()
        .find(|game| {
            game["name"]
                .as_str()
                .is_some_and(|name| plain(name) == wanted)
        })
        .or_else(|| games.first())
        .and_then(|game| game["id"].as_u64())
}

/// A title as two spellings of it share: no shop marks, no punctuation, lower case.
fn plain(title: &str) -> String {
    tidy(title)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// What is asked of a picture before it is fetched.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// Wide, as the art behind the name is: by the size SteamGridDB gives.
    Wide,
    /// On nothing, as a wordmark is: a kind of file that can be see-through. Its shape is
    /// told only once it is fetched and trimmed.
    OnNothing,
}

/// The addresses of a game's pictures worth trying, the best liked first. Left out: one
/// that is not a still picture this app can read, not of that shape, or marked as not
/// for everyone.
fn pictures_among(pictures: &[Value], shape: Shape) -> Vec<String> {
    let marked = |picture: &Value, mark: &str| {
        picture[mark] == Value::Bool(true)
            || picture["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some(mark)))
    };
    let mut usable: Vec<(i64, String)> = pictures
        .iter()
        .filter(|picture| {
            !["nsfw", "humor", "epilepsy"]
                .iter()
                .any(|mark| marked(picture, mark))
        })
        .filter(|picture| {
            // A size that is not given is taken on trust.
            match (picture["width"].as_u64(), picture["height"].as_u64()) {
                (Some(width), Some(height)) if width * height > MOST_PIXELS => false,
                (Some(width), Some(height)) if shape == Shape::Wide => {
                    width >= 600 && width >= height * 2
                }
                _ => true,
            }
        })
        // A wordmark in another language than the window's spells another name.
        .filter(|picture| {
            shape == Shape::Wide || picture["language"].as_str().is_none_or(|it| it == "en")
        })
        .filter_map(|picture| {
            let address = picture["url"].as_str()?;
            let file = address.split(['?', '#']).next()?;
            let kind = file.rsplit_once('.')?.1.to_lowercase();
            let kinds: &[&str] = match shape {
                Shape::Wide => &KINDS,
                Shape::OnNothing => &SEE_THROUGH,
            };
            kinds
                .contains(&kind.as_str())
                .then(|| (picture["score"].as_i64().unwrap_or(0), address.to_owned()))
        })
        .collect();
    // In the order given where they are liked alike.
    usable.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    usable.into_iter().map(|(_, address)| address).collect()
}

/// The picture in a fetched file, as it is.
fn decoded(file: &[u8]) -> Result<DynamicImage, String> {
    ImageReader::new(Cursor::new(file))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| format!("a picture that cannot be read: {e}"))
}

/// The picture in a fetched file, no wider than [`WIDEST`].
fn picture_in(file: &[u8]) -> Result<RgbImage, String> {
    let picture = decoded(file)?.into_rgb8();
    if picture.width() == 0 || picture.height() == 0 {
        return Err("a picture of no size".to_owned());
    }
    Ok(if picture.width() > WIDEST {
        let high = (u64::from(picture.height()) * u64::from(WIDEST) / u64::from(picture.width()))
            .max(1) as u32;
        image::imageops::resize(&picture, WIDEST, high, FilterType::Triangle)
    } else {
        picture
    })
}

/// Writes a picture as a JPEG at `file`, whole or not at all.
fn keep(picture: &RgbImage, file: &Path) -> io::Result<()> {
    keep_with(file, |to| {
        JpegEncoder::new_with_quality(to, 88)
            .encode_image(picture)
            .map_err(io::Error::other)
    })
}

/// Writes a picture as a PNG at `file`, see-through where it is, whole or not at all.
fn keep_png(picture: &RgbaImage, file: &Path) -> io::Result<()> {
    keep_with(file, |to| {
        picture
            .write_with_encoder(PngEncoder::new(to))
            .map_err(io::Error::other)
    })
}

/// Writes a file at `file` with `write`, whole or not at all: under another name first,
/// then given its own.
fn keep_with(
    file: &Path,
    write: impl FnOnce(io::BufWriter<fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let unfinished = file.with_extension("partial");
    let written = fs::File::create(&unfinished).and_then(|to| write(io::BufWriter::new(to)));
    written
        .and_then(|()| fs::rename(&unfinished, file))
        .inspect_err(|_| {
            let _ = fs::remove_file(&unfinished);
        })
}

/// A game's title as part of an address: everything but letters, digits and `-._~`
/// written as `%` and its bytes.
fn in_an_address(text: &str) -> String {
    let mut written = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            written.push(char::from(byte));
        } else {
            written.push_str(&format!("%{byte:02X}"));
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    fn answer(status: u32, body: &str) -> Result<Answer, String> {
        Ok(Answer {
            status,
            body: body.as_bytes().to_vec(),
        })
    }

    fn values(text: &str) -> Vec<Value> {
        serde_json::from_str::<Value>(text)
            .unwrap()
            .as_array()
            .cloned()
            .unwrap()
    }

    /// A wide picture of one colour, as a JPEG file's bytes.
    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut file = Vec::new();
        JpegEncoder::new(&mut file)
            .encode_image(&RgbImage::from_pixel(
                width,
                height,
                image::Rgb([200, 60, 20]),
            ))
            .unwrap();
        file
    }

    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("echo-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn the_key_is_read_from_a_file_however_it_was_saved() {
        let key = Some(KEY.to_owned());
        assert_eq!(key_in(KEY.as_bytes()), key);
        // A line end, blank space, and the mark Notepad can put at the start.
        assert_eq!(key_in(format!("  {KEY}\r\n").as_bytes()), key);
        assert_eq!(key_in(format!("\u{feff}{KEY}\n").as_bytes()), key);
        // The UTF-16 an older PowerShell writes with `>`.
        let wide: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                format!("{KEY}\r\n")
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        assert_eq!(key_in(&wide), key);
        for other in [
            "",
            "short",
            "0123456789abcdef 0123456789abcdef",
            "0123456789abcdef\n0123456789abcdef",
            "key = 0123456789abcdef0123456789abcdef",
            "https://www.steamgriddb.com/profile/preferences",
            &"a".repeat(200),
        ] {
            assert_eq!(key_in(other.as_bytes()), None, "{other}");
        }
        assert_eq!(key_in(&[0xFF, 0xFE, 0x00]), None);
        assert_eq!(key_in(&[0xC3, 0x28]), None);
    }

    #[test]
    fn the_key_file_comes_before_the_key_baked_into_the_program() {
        let own = "ffffffffffffffffffffffffffffffff";
        let baked = format!("{KEY}\n");
        assert_eq!(
            key_from(Some(own.as_bytes()), baked.as_bytes()),
            Some(own.to_owned())
        );
        // No key file, as on the PC of someone the program was given to, and one that
        // holds no key: the baked one.
        assert_eq!(key_from(None, baked.as_bytes()), Some(KEY.to_owned()));
        assert_eq!(
            key_from(Some(b"not a key"), baked.as_bytes()),
            Some(KEY.to_owned())
        );
        // Built by someone with no key.
        assert_eq!(key_from(None, b""), None);
        assert_eq!(key_from(Some(own.as_bytes()), b""), Some(own.to_owned()));
    }

    /// Says whether this build has a key baked in, without printing it:
    /// `cargo test -p echo-viewer says_whether_a_key_is_baked_in -- --ignored --nocapture`.
    #[test]
    #[ignore = "says what this PC's build holds"]
    fn says_whether_a_key_is_baked_in() {
        println!("a key is baked in: {}", key_in(BAKED).is_some());
        println!(
            "it is the key file's: {}",
            fs::read(key_file()).ok().and_then(|file| key_in(&file)) == key_in(BAKED)
        );
    }

    #[test]
    fn a_title_is_written_safely_into_an_address() {
        assert_eq!(in_an_address("Roblox"), "Roblox");
        assert_eq!(in_an_address("Half-Life 2"), "Half-Life%202");
        assert_eq!(
            in_an_address("PUBG: BATTLEGROUNDS/?#"),
            "PUBG%3A%20BATTLEGROUNDS%2F%3F%23"
        );
        assert_eq!(in_an_address("Pok\u{e9}mon"), "Pok%C3%A9mon");
    }

    #[test]
    fn the_game_of_the_same_name_is_the_one_meant() {
        let games = values(
            r#"[{"id": 11, "name": "Half-Life 2: Episode One", "types": ["steam"], "verified": true},
                {"id": 22, "name": "Half-Life\u2122 2", "types": ["steam"], "verified": true},
                {"name": "No id"}]"#,
        );
        assert_eq!(game_among(&games, "Half-Life 2"), Some(22));
        assert_eq!(game_among(&games, "half life 2"), Some(22));
        // No game of that name: the first.
        assert_eq!(game_among(&games, "Half-Life"), Some(11));
        assert_eq!(game_among(&[], "Half-Life 2"), None);
    }

    #[test]
    fn the_best_liked_wide_still_picture_is_tried_first() {
        let pictures = values(
            r#"[{"id": 1, "score": 2, "url": "https://cdn.example/a.png", "width": 1920, "height": 620},
                {"id": 2, "score": 9, "url": "https://cdn.example/b.jpg?x=1", "width": 3840, "height": 1240},
                {"id": 3, "score": 50, "url": "https://cdn.example/c.webm", "width": 1920, "height": 620},
                {"id": 4, "score": 40, "url": "https://cdn.example/d.png", "nsfw": true},
                {"id": 5, "score": 30, "url": "https://cdn.example/e.png", "tags": ["humor"]},
                {"id": 6, "score": 20, "url": "https://cdn.example/f.png", "width": 600, "height": 900},
                {"id": 7, "score": 2, "url": "https://cdn.example/g.WEBP"},
                {"id": 8, "score": 60},
                {"id": 9, "score": 70, "url": "https://cdn.example/h.png", "width": 20000, "height": 3690},
                {"id": 10, "score": 1, "url": "https://cdn.example/i.png", "language": "zh"}]"#,
        );
        assert_eq!(
            pictures_among(&pictures, Shape::Wide),
            [
                "https://cdn.example/b.jpg?x=1",
                "https://cdn.example/a.png",
                "https://cdn.example/g.WEBP",
                "https://cdn.example/i.png"
            ]
        );
        assert!(pictures_among(&[], Shape::Wide).is_empty());
        // A wordmark may be of any shape until it is trimmed, and never a JPEG, which
        // cannot be see-through, nor in another language.
        assert_eq!(
            pictures_among(&pictures, Shape::OnNothing),
            [
                "https://cdn.example/f.png",
                "https://cdn.example/a.png",
                "https://cdn.example/g.WEBP"
            ]
        );
    }

    /// A wordmark of white bars on nothing, `wide` by `high`, as a PNG file's bytes.
    fn wordmark_png(wide: u32, high: u32) -> Vec<u8> {
        let picture = RgbaImage::from_fn(wide, high, |x, _| {
            image::Rgba(if x % 2 == 0 {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 0]
            })
        });
        let mut file = Vec::new();
        picture
            .write_with_encoder(PngEncoder::new(&mut file))
            .unwrap();
        file
    }

    #[test]
    fn steams_wordmark_comes_first_if_it_can_be_used() {
        let folder = scratch("wordmark-steam");
        fs::create_dir_all(&folder).unwrap();
        let never = |_: &str, _: Option<&str>, _: usize| -> Result<Answer, String> {
            panic!("nothing should be fetched")
        };
        let steam = folder.join("logo.png");
        fs::write(&steam, wordmark_png(400, 100)).unwrap();
        let steam = steam.display().to_string();
        let found = find_wordmark_with("Battlefield 6", &steam, &folder, Some(KEY), never);
        assert_eq!(found.map(|it| it.dimensions()), Some((399, 100)));
        // A stacked one of Steam's, with no key: none, and the name stands alone.
        let stacked = folder.join("stacked.png");
        fs::write(&stacked, wordmark_png(100, 100)).unwrap();
        let stacked = stacked.display().to_string();
        assert!(find_wordmark_with("Battlefield 6", &stacked, &folder, None, never).is_none());
        // One kept before is used without a key, and the wide picture's is not taken
        // for it, nor its mark of having none.
        fs::write(folder.join("Mini Metro.jpg"), jpeg(1920, 620)).unwrap();
        fs::write(folder.join("Mini Metro.none"), "").unwrap();
        assert!(find_wordmark_with("Mini Metro", "", &folder, None, never).is_none());
        fs::write(folder.join("Mini Metro.logo.png"), wordmark_png(300, 60)).unwrap();
        assert!(find_wordmark_with("Mini Metro", "", &folder, None, never).is_some());
        fs::write(folder.join("Roblox.logo.none"), "").unwrap();
        assert!(find_wordmark_with("Roblox", "", &folder, Some(KEY), never).is_none());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_wordmark_is_looked_up_past_those_that_cannot_be_used() {
        let folder = scratch("wordmark-fetched");
        let asked = RefCell::new(Vec::new());
        let fetch = |address: &str, key: Option<&str>, _: usize| {
            asked
                .borrow_mut()
                .push((address.to_owned(), key.map(str::to_owned)));
            match address.rsplit('/').next().unwrap() {
                "Mini%20Metro" => answer(
                    200,
                    r#"{"success": true, "data": [{"id": 77, "name": "Mini Metro"}]}"#,
                ),
                "77" if address.contains("/logos/") => answer(
                    200,
                    r#"{"success": true, "data": [
                        {"score": 9, "url": "https://cdn.example/stacked.png"},
                        {"score": 5, "url": "https://cdn.example/photo.jpg"},
                        {"score": 1, "url": "https://cdn.example/wide.png"}]}"#,
                ),
                "stacked.png" => Ok(Answer {
                    status: 200,
                    body: wordmark_png(120, 120),
                }),
                "wide.png" => Ok(Answer {
                    status: 200,
                    body: wordmark_png(500, 100),
                }),
                _ => answer(404, "{}"),
            }
        };
        let found = find_wordmark_with("Mini Metro", "", &folder, Some(KEY), fetch).unwrap();
        assert_eq!(found.dimensions(), (499, 100));
        // Kept as a PNG, see-through, under its own name.
        let kept = image::open(folder.join("Mini Metro.logo.png"))
            .unwrap()
            .into_rgba8();
        assert_eq!(kept.dimensions(), (499, 100));
        assert_eq!(kept.get_pixel(1, 50)[3], 0);
        let asked = asked.into_inner();
        assert!(!asked.iter().any(|(address, _)| address.ends_with(".jpg")));
        for (address, key) in &asked {
            assert_eq!(key.is_some(), address.starts_with(API), "{address}");
        }
        // Every one of a game's wordmarks of no use: remembered as none.
        let stacked_only = |address: &str, _: Option<&str>, _: usize| {
            if address.contains("/search/") {
                answer(
                    200,
                    r#"{"success": true, "data": [{"id": 5, "name": "Notepad"}]}"#,
                )
            } else if address.contains("/logos/") {
                answer(
                    200,
                    r#"{"success": true, "data": [{"url": "https://cdn.example/s.png"}]}"#,
                )
            } else {
                Ok(Answer {
                    status: 200,
                    body: wordmark_png(120, 120),
                })
            }
        };
        assert!(find_wordmark_with("Notepad", "", &folder, Some(KEY), stacked_only).is_none());
        assert!(folder.join("Notepad.logo.none").exists());
        assert!(!folder.join("Notepad.none").exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_answer_gives_its_list_or_says_why_not() {
        let found = answer(200, r#"{"success": true, "data": [{"id": 1}, {"id": 2}]}"#).unwrap();
        assert_eq!(listed(&found).unwrap().len(), 2);
        let none = answer(200, r#"{"success": true, "data": []}"#).unwrap();
        assert!(listed(&none).unwrap().is_empty());
        let unknown = answer(404, r#"{"success": false, "errors": ["Game not found"]}"#).unwrap();
        assert!(listed(&unknown).unwrap().is_empty());
        // What SteamGridDB says to a key it does not know.
        let refused = answer(401, r#"{"success":false,"errors":["Invalid API key"]}"#);
        assert_eq!(
            listed(&refused.unwrap()).unwrap_err(),
            "status 401: Invalid API key"
        );
        assert!(listed(&answer(500, "<html>").unwrap()).is_err());
    }

    #[test]
    fn a_fetched_picture_is_kept_no_wider_than_steams() {
        let wide = picture_in(&jpeg(3840, 1240)).unwrap();
        assert_eq!((wide.width(), wide.height()), (1920, 620));
        let small = picture_in(&jpeg(960, 310)).unwrap();
        assert_eq!((small.width(), small.height()), (960, 310));
        // Not every picture there is a JPEG.
        let mut png = Vec::new();
        RgbImage::from_pixel(1200, 400, image::Rgb([10, 200, 90]))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let read = picture_in(&png).unwrap();
        assert_eq!((read.width(), read.height()), (1200, 400));
        assert_eq!(read.get_pixel(600, 200).0, [10, 200, 90]);
        assert!(picture_in(b"not a picture").is_err());
    }

    #[test]
    fn steams_picture_comes_first_and_nothing_is_asked_without_need() {
        let folder = scratch("art-kept");
        let never = |_: &str, _: Option<&str>, _: usize| -> Result<Answer, String> {
            panic!("nothing should be fetched")
        };
        let steam = "C:\\Steam\\library_hero.jpg";
        // No folder yet, and no key: Steam's picture, or none.
        assert_eq!(
            find_with("PUBG: BATTLEGROUNDS", steam, &folder, None, never),
            Some(PathBuf::from(steam))
        );
        assert_eq!(
            find_with("PUBG: BATTLEGROUNDS", "", &folder, None, never),
            None
        );
        // One fetched before, named as the game's folder of clips is, is used without a
        // key, and Steam's is used before it once Steam has one.
        fs::create_dir_all(&folder).unwrap();
        let fetched = folder.join("PUBG BATTLEGROUNDS.jpg");
        fs::write(&fetched, "").unwrap();
        assert_eq!(
            find_with("PUBG: BATTLEGROUNDS", "", &folder, None, never),
            Some(fetched)
        );
        assert_eq!(
            find_with("PUBG: BATTLEGROUNDS", steam, &folder, Some(KEY), never),
            Some(PathBuf::from(steam))
        );
        // Only a picture this app kept is looked for.
        fs::write(folder.join("Mini Metro.png"), "").unwrap();
        assert_eq!(find_with("Mini Metro", "", &folder, None, never), None);
        // A game marked as having none is not asked after again.
        fs::write(folder.join("Roblox.none"), "").unwrap();
        assert_eq!(find_with("Roblox", "", &folder, Some(KEY), never), None);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_game_with_no_picture_is_looked_up_once_and_its_picture_kept() {
        let folder = scratch("art-fetched");
        let asked = RefCell::new(Vec::new());
        let picture = jpeg(1920, 620);
        let fetch = |address: &str, key: Option<&str>, _: usize| {
            asked
                .borrow_mut()
                .push((address.to_owned(), key.map(str::to_owned)));
            if address.ends_with("/search/autocomplete/Mini%20Metro") {
                answer(
                    200,
                    r#"{"success": true, "data": [{"id": 77, "name": "Mini Metro"}]}"#,
                )
            } else if address.ends_with("/heroes/game/77") {
                answer(
                    200,
                    r#"{"success": true, "data": [
                        {"score": 1, "url": "https://cdn.example/broken.png"},
                        {"score": 0, "url": "https://cdn.example/hero.jpg"}]}"#,
                )
            } else if address == "https://cdn.example/hero.jpg" {
                Ok(Answer {
                    status: 200,
                    body: picture.clone(),
                })
            } else {
                answer(200, "not a picture")
            }
        };
        let kept = folder.join("Mini Metro.jpg");
        assert_eq!(
            find_with("Mini Metro", "", &folder, Some(KEY), fetch),
            Some(kept.clone())
        );
        let read = image::open(&kept).unwrap();
        assert_eq!((read.width(), read.height()), (1920, 620));
        assert!(!folder.join("Mini Metro.partial").exists());
        // The key went to SteamGridDB's API and not with the pictures.
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 4);
        for (address, key) in &asked {
            assert_eq!(key.is_some(), address.starts_with(API), "{address}");
            assert!(!address.contains(KEY));
        }
        // Kept, it is found again without asking.
        let never = |_: &str, _: Option<&str>, _: usize| -> Result<Answer, String> {
            panic!("nothing should be fetched")
        };
        assert_eq!(
            find_with("Mini Metro", "", &folder, Some(KEY), never),
            Some(kept)
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_a_definite_nothing_is_remembered() {
        let folder = scratch("art-nothing");
        // A game SteamGridDB does not know.
        let unknown =
            |_: &str, _: Option<&str>, _: usize| answer(200, r#"{"success": true, "data": []}"#);
        assert_eq!(find_with("Notepad", "", &folder, Some(KEY), unknown), None);
        assert!(folder.join("Notepad.none").exists());
        // A key it refuses, and no internet: neither is held against the game.
        let refused = |_: &str, _: Option<&str>, _: usize| {
            answer(401, r#"{"success":false,"errors":["Invalid API key"]}"#)
        };
        assert_eq!(find_with("Roblox", "", &folder, Some(KEY), refused), None);
        let offline = |_: &str, _: Option<&str>, _: usize| -> Result<Answer, String> {
            Err("reaching www.steamgriddb.com: no internet".to_owned())
        };
        assert_eq!(find_with("Roblox", "", &folder, Some(KEY), offline), None);
        assert!(!folder.join("Roblox.none").exists());
        fs::remove_dir_all(&folder).unwrap();
    }

    /// Looks a game up on SteamGridDB for real, with the key in the user's key file, and
    /// prints how it went, its wide picture and then its wordmark. Nothing is kept unless
    /// `ECHO_TEST_PICTURE` names a PNG to write the wordmark to, and the key is never
    /// printed: `ECHO_TEST_GAME=<title> cargo test -p echo-viewer looks_a_game_up --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "goes online with the user's key: needs ECHO_TEST_GAME"]
    fn looks_a_game_up() {
        let game = std::env::var("ECHO_TEST_GAME").expect("ECHO_TEST_GAME");
        let key = key().expect("a key in the key file");
        let fetch = |address: &str, key: Option<&str>, most: usize| {
            let answer = web::get(address, key, most);
            match &answer {
                Ok(answer) => println!(
                    "{address}: status {}, {} bytes",
                    answer.status,
                    answer.body.len()
                ),
                Err(why) => println!("{address}: {why}"),
            }
            answer
        };
        match look_up(&game, &key, HEROES, fetch) {
            Ok(Some(picture)) => println!("a picture {}x{}", picture.width(), picture.height()),
            Ok(None) => println!("no picture of {game}"),
            Err(why) => println!("could not be looked up: {why}"),
        }
        // What SteamGridDB says of each wordmark, which the sifting goes by.
        let print = |address: &str, key: Option<&str>, most: usize| {
            let answer = fetch(address, key, most);
            if address.contains("/logos/")
                && let Ok(answer) = &answer
                && let Ok(list) = listed(answer)
            {
                for logo in list {
                    println!(
                        "  score {} style {} language {} {}x{} {}",
                        logo["score"],
                        logo["style"],
                        logo["language"],
                        logo["width"],
                        logo["height"],
                        logo["url"]
                    );
                }
            }
            answer
        };
        match look_up(&game, &key, LOGOS, print) {
            Ok(Some(wordmark)) => {
                println!("a wordmark {}x{}", wordmark.width(), wordmark.height());
                if let Ok(to) = std::env::var("ECHO_TEST_PICTURE") {
                    wordmark.save(to).unwrap();
                }
            }
            Ok(None) => println!("no wordmark of {game} that can be used"),
            Err(why) => println!("could not be looked up: {why}"),
        }
    }
}
