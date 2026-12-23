use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use echo_core::config::Config;
use echo_core::games::tidy;
use echo_core::library::folder_name;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader, RgbImage, RgbaImage};
use serde_json::Value;

use crate::web::{self, Answer};

// key only sent here
const API: &str = "https://www.steamgriddb.com/api/v2";
const KINDS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
// max response bytes for json lists and images
const MOST_LIST: usize = 4 * 1024 * 1024;
const MOST_PICTURE: usize = 32 * 1024 * 1024;
// max cached image width
const WIDEST: u32 = 1920;
// candidate images tried per lookup
const TRIES: usize = 3;

// serialize lookups so concurrent writes do not race
static LOOKING: Mutex<()> = Mutex::new(());

pub fn folder() -> PathBuf {
    Config::folder().join("Art")
}

// separate from settings file since recorder copies settings into status
fn key_file() -> PathBuf {
    Config::folder().join("steamgriddb.key")
}

// build-time fallback key when local key file missing
const BAKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/steamgriddb.key"));

pub fn key() -> Option<String> {
    key_from(fs::read(key_file()).ok().as_deref(), BAKED)
}

fn key_from(file: Option<&[u8]>, baked: &[u8]) -> Option<String> {
    file.and_then(key_in).or_else(|| key_in(baked))
}

// accepts utf-8 or utf-16le bom, 16-128 ascii alnum chars only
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

// blocks on network when key set, call off ui thread
pub fn find(game: &str, steam: &str, folder: &Path, key: Option<&str>) -> Option<PathBuf> {
    find_with(game, steam, folder, key, web::get)
}

fn find_with(
    game: &str,
    steam: &str,
    folder: &Path,
    key: Option<&str>,
    fetch: impl Fn(&str, Option<&str>, usize) -> Result<Answer, String>,
) -> Option<PathBuf> {
    // prefer steam art over cached
    if !steam.is_empty() {
        return Some(PathBuf::from(steam));
    }
    let name = folder_name(game);
    let file = folder.join(format!("{name}.jpg"));
    if file.is_file() {
        return Some(file);
    }
    let key = key?;
    // recheck after lock in case earlier lookup saved it
    let _looking = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    if file.is_file() {
        return Some(file);
    }
    let nothing = folder.join(format!("{name}.none"));
    if nothing.exists() {
        return None;
    }
    match look_up(game, key, "heroes", pictures_among, picture_in, fetch) {
        Ok(Some(picture)) => match keep(&picture, &file) {
            Ok(()) => Some(file),
            Err(e) => {
                eprintln!("art of {game} could not be kept: {e}");
                None
            }
        },
        Ok(None) => {
            // cache miss so game is not queried again
            let _ = fs::create_dir_all(folder).and_then(|()| fs::write(&nothing, ""));
            None
        }
        // transient error not cached
        Err(why) => {
            eprintln!("art of {game} could not be looked up: {why}");
            None
        }
    }
}

// rgba icon of game, a definite miss marked in folder, blocks on network
pub fn icon(game: &str, folder: &Path, key: Option<&str>) -> Option<RgbaImage> {
    icon_with(game, folder, key, web::get)
}

fn icon_with(
    game: &str,
    folder: &Path,
    key: Option<&str>,
    fetch: impl Fn(&str, Option<&str>, usize) -> Result<Answer, String>,
) -> Option<RgbaImage> {
    let key = key?;
    let nothing = folder.join(format!("{}.none", folder_name(game)));
    let _looking = LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
    if nothing.exists() {
        return None;
    }
    match look_up(game, key, "icons", icons_among, icon_in, fetch) {
        Ok(None) => {
            let _ = fs::create_dir_all(folder).and_then(|()| fs::write(&nothing, ""));
            None
        }
        Ok(found) => found,
        Err(why) => {
            eprintln!("logo of {game} could not be looked up: {why}");
            None
        }
    }
}

// ok(none) means definitive miss, err means network or api failure
fn look_up<P>(
    game: &str,
    key: &str,
    kind: &str,
    among: impl Fn(&[Value]) -> Vec<String>,
    read: impl Fn(&[u8]) -> Result<P, String>,
    fetch: impl Fn(&str, Option<&str>, usize) -> Result<Answer, String>,
) -> Result<Option<P>, String> {
    let ask = |address: &str| listed(&fetch(address, Some(key), MOST_LIST)?);
    let games = ask(&format!(
        "{API}/search/autocomplete/{}",
        in_an_address(game)
    ))?;
    let Some(id) = game_among(&games, game) else {
        return Ok(None);
    };
    let pictures = ask(&format!("{API}/{kind}/game/{id}"))?;
    let mut failed = None;
    for address in among(&pictures).into_iter().take(TRIES) {
        // never send key to image cdn
        let picture = fetch(&address, None, MOST_PICTURE).and_then(|answer| {
            if answer.status == 200 {
                read(&answer.body)
            } else {
                Err(format!("status {} for a picture", answer.status))
            }
        });
        match picture {
            Ok(picture) => return Ok(Some(picture)),
            Err(why) => failed = Some(why),
        }
    }
    failed.map_or(Ok(None), Err)
}

// 404 treated as empty list, other failures return error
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

// exact normalized title match or first search result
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

fn plain(title: &str) -> String {
    tidy(title)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_safe(picture: &Value) -> bool {
    !["nsfw", "humor", "epilepsy"].iter().any(|mark| {
        picture[*mark] == Value::Bool(true)
            || picture["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some(mark)))
    })
}

// address in field if it names a still image that can be read
fn still<'a>(picture: &'a Value, field: &str) -> Option<&'a str> {
    let address = picture[field].as_str()?;
    let file = address.split(['?', '#']).next()?;
    let kind = file.rsplit_once('.')?.1.to_lowercase();
    KINDS.contains(&kind.as_str()).then_some(address)
}

// filter square safe icons, official first then highest score
fn icons_among(pictures: &[Value]) -> Vec<String> {
    let mut usable: Vec<(bool, i64, &str)> = pictures
        .iter()
        .filter(|picture| is_safe(picture) && picture["width"] == picture["height"])
        .filter_map(|picture| {
            // an .ico cannot be read, its thumbnail can
            let address = still(picture, "url").or_else(|| still(picture, "thumb"))?;
            let official = picture["style"].as_str() == Some("official");
            Some((official, picture["score"].as_i64().unwrap_or(0), address))
        })
        .collect();
    usable.sort_by_key(|(official, score, _)| std::cmp::Reverse((*official, *score)));
    usable
        .into_iter()
        .map(|(_, _, address)| address.to_owned())
        .collect()
}

// filter wide safe still images, highest score first
fn pictures_among(pictures: &[Value]) -> Vec<String> {
    let mut usable: Vec<(i64, String)> = pictures
        .iter()
        .filter(|picture| is_safe(picture))
        .filter(|picture| {
            // accept missing dimensions
            match (picture["width"].as_u64(), picture["height"].as_u64()) {
                (Some(width), Some(height)) => width >= 600 && width >= height * 2,
                _ => true,
            }
        })
        .filter_map(|picture| {
            let address = still(picture, "url")?;
            Some((picture["score"].as_i64().unwrap_or(0), address.to_owned()))
        })
        .collect();
    // preserve api order on score ties
    usable.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    usable.into_iter().map(|(_, address)| address).collect()
}

fn decoded(file: &[u8]) -> Result<DynamicImage, String> {
    let picture = ImageReader::new(Cursor::new(file))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| format!("a picture that cannot be read: {e}"))?;
    if picture.width() == 0 || picture.height() == 0 {
        return Err("a picture of no size".to_owned());
    }
    Ok(picture)
}

// keeps see-through edges
fn icon_in(file: &[u8]) -> Result<RgbaImage, String> {
    let icon = decoded(file)?.into_rgba8();
    if icon.width() == icon.height() {
        Ok(icon)
    } else {
        Err("an icon that is not square".to_owned())
    }
}

fn picture_in(file: &[u8]) -> Result<RgbImage, String> {
    let picture = decoded(file)?.into_rgb8();
    Ok(if picture.width() > WIDEST {
        let high = (u64::from(picture.height()) * u64::from(WIDEST) / u64::from(picture.width()))
            .max(1) as u32;
        image::imageops::resize(&picture, WIDEST, high, FilterType::Triangle)
    } else {
        picture
    })
}

// atomic jpeg write via partial file
fn keep(picture: &RgbImage, file: &Path) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let unfinished = file.with_extension("partial");
    let written = fs::File::create(&unfinished).and_then(|to| {
        JpegEncoder::new_with_quality(io::BufWriter::new(to), 88)
            .encode_image(picture)
            .map_err(io::Error::other)
    });
    written
        .and_then(|()| fs::rename(&unfinished, file))
        .inspect_err(|_| {
            let _ = fs::remove_file(&unfinished);
        })
}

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
        assert_eq!(key_in(format!("  {KEY}\r\n").as_bytes()), key);
        assert_eq!(key_in(format!("\u{feff}{KEY}\n").as_bytes()), key);
        // utf-16le with bom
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
        assert_eq!(key_from(None, baked.as_bytes()), Some(KEY.to_owned()));
        assert_eq!(
            key_from(Some(b"not a key"), baked.as_bytes()),
            Some(KEY.to_owned())
        );
        assert_eq!(key_from(None, b""), None);
        assert_eq!(key_from(Some(own.as_bytes()), b""), Some(own.to_owned()));
    }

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
                {"id": 8, "score": 60}]"#,
        );
        assert_eq!(
            pictures_among(&pictures),
            [
                "https://cdn.example/b.jpg?x=1",
                "https://cdn.example/a.png",
                "https://cdn.example/g.WEBP"
            ]
        );
        assert!(pictures_among(&[]).is_empty());
    }

    #[test]
    fn an_answer_gives_its_list_or_says_why_not() {
        let found = answer(200, r#"{"success": true, "data": [{"id": 1}, {"id": 2}]}"#).unwrap();
        assert_eq!(listed(&found).unwrap().len(), 2);
        let none = answer(200, r#"{"success": true, "data": []}"#).unwrap();
        assert!(listed(&none).unwrap().is_empty());
        let unknown = answer(404, r#"{"success": false, "errors": ["Game not found"]}"#).unwrap();
        assert!(listed(&unknown).unwrap().is_empty());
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
        assert_eq!(
            find_with("PUBG: BATTLEGROUNDS", steam, &folder, None, never),
            Some(PathBuf::from(steam))
        );
        assert_eq!(
            find_with("PUBG: BATTLEGROUNDS", "", &folder, None, never),
            None
        );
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
        fs::write(folder.join("Mini Metro.png"), "").unwrap();
        assert_eq!(find_with("Mini Metro", "", &folder, None, never), None);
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
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 4);
        for (address, key) in &asked {
            assert_eq!(key.is_some(), address.starts_with(API), "{address}");
            assert!(!address.contains(KEY));
        }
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
        let unknown =
            |_: &str, _: Option<&str>, _: usize| answer(200, r#"{"success": true, "data": []}"#);
        assert_eq!(find_with("Notepad", "", &folder, Some(KEY), unknown), None);
        assert!(folder.join("Notepad.none").exists());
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
        match look_up(&game, &key, "heroes", pictures_among, picture_in, fetch) {
            Ok(Some(picture)) => println!("a picture {}x{}", picture.width(), picture.height()),
            Ok(None) => println!("no picture of {game}"),
            Err(why) => println!("could not be looked up: {why}"),
        }
        match look_up(&game, &key, "icons", icons_among, icon_in, fetch) {
            Ok(Some(icon)) => {
                println!("an icon {}x{}", icon.width(), icon.height());
                if let Ok(to) = std::env::var("ECHO_TEST_PICTURE") {
                    icon.save(to).unwrap();
                }
            }
            Ok(None) => println!("no icon of {game}"),
            Err(why) => println!("the icon could not be looked up: {why}"),
        }
    }

    #[test]
    fn an_official_square_icon_is_tried_first_and_an_ico_by_its_thumbnail() {
        let icons = values(
            r#"[{"score": 9, "style": "custom", "url": "https://cdn.example/a.png", "width": 512, "height": 512},
                {"score": 1, "style": "official", "url": "https://cdn.example/b.ico", "thumb": "https://cdn.example/b.png", "width": 256, "height": 256},
                {"score": 50, "url": "https://cdn.example/c.png", "width": 512, "height": 256},
                {"score": 40, "url": "https://cdn.example/d.png", "nsfw": true},
                {"score": 30, "url": "https://cdn.example/e.ico"},
                {"score": 12, "url": "https://cdn.example/f.webp"}]"#,
        );
        assert_eq!(
            icons_among(&icons),
            [
                "https://cdn.example/b.png",
                "https://cdn.example/f.webp",
                "https://cdn.example/a.png"
            ]
        );
    }

    #[test]
    fn an_icon_is_looked_up_with_its_clear_parts_and_a_definite_nothing_is_remembered() {
        let folder = scratch("icon-fetched");
        let mut png = Vec::new();
        let mut picture = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 0]));
        picture.put_pixel(1, 1, image::Rgba([200, 40, 10, 255]));
        picture
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let fetch = |address: &str, key: Option<&str>, _: usize| {
            assert_eq!(key.is_some(), address.starts_with(API), "{address}");
            if address.ends_with("/search/autocomplete/Minecraft") {
                answer(
                    200,
                    r#"{"success": true, "data": [{"id": 5, "name": "Minecraft"}]}"#,
                )
            } else if address.ends_with("/icons/game/5") {
                answer(
                    200,
                    r#"{"success": true, "data": [{"url": "https://cdn.example/icon.png"}]}"#,
                )
            } else {
                Ok(Answer {
                    status: 200,
                    body: png.clone(),
                })
            }
        };
        assert_eq!(
            icon_with("Minecraft", &folder, Some(KEY), fetch),
            Some(picture)
        );
        assert!(!folder.join("Minecraft.none").exists());
        let never = |_: &str, _: Option<&str>, _: usize| -> Result<Answer, String> {
            panic!("nothing should be fetched")
        };
        assert_eq!(icon_with("Minecraft", &folder, None, never), None);
        let offline = |_: &str, _: Option<&str>, _: usize| -> Result<Answer, String> {
            Err("no internet".to_owned())
        };
        assert_eq!(icon_with("Notepad", &folder, Some(KEY), offline), None);
        assert!(!folder.join("Notepad.none").exists());
        let unknown =
            |_: &str, _: Option<&str>, _: usize| answer(200, r#"{"success": true, "data": []}"#);
        assert_eq!(icon_with("Notepad", &folder, Some(KEY), unknown), None);
        assert_eq!(icon_with("Notepad", &folder, Some(KEY), never), None);
        fs::remove_dir_all(&folder).unwrap();
    }
}
