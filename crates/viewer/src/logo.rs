//! A game's logo, for beside its name: Steam's small picture of the game, or the icon its
//! program file carries, which is the one Windows shows for it on the taskbar. And the
//! art behind the name: a wide picture of the game, dimmed for the words over it.
//!
//! All are read from files on disk. Nothing here goes near a running game, and nothing
//! here is fetched from anywhere: which file holds a game's art is `art.rs`'s to say.

use std::ffi::c_void;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use echo_core::config::Config;
use echo_core::games::{self, SteamGames};
use echo_core::library::folder_name;
use gpui::RenderImage;
use image::imageops::FilterType;
use image::{Frame, ImageFormat, RgbaImage};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HDC,
};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::HSTRING;

/// The side an icon is asked for at, in pixels. The top bar draws it at half that, so it
/// is sharp on a display scaled up to twice over.
const SIDE: u32 = 32;

/// Where logos of games that have been played are kept, as small PNGs named after the game
/// so the gallery still shows a game's logo when it is not open or not on Steam.
pub fn folder() -> PathBuf {
    Config::folder().join("Logos")
}

/// The logo from the first of `files` that gives one: a picture as it is, any other file's
/// icon. `None` if none of them does.
#[cfg(test)]
fn from(files: &[String]) -> Option<RenderImage> {
    let picture = files.iter().find_map(|file| pixels(Path::new(file)))?;
    Some(RenderImage::new(vec![Frame::new(picture)]))
}

/// As [`from`], and keeps a copy for `game` in `folder` so the gallery can show it later.
pub fn from_for(files: &[String], game: &str, folder: &Path) -> Option<RenderImage> {
    let picture = files.iter().find_map(|file| pixels(Path::new(file)))?;
    if !game.is_empty() && !games::same(game, games::DESKTOP) {
        let file = kept_path(folder, game);
        if let Err(e) = keep(&picture, &file) {
            eprintln!("logo of {game} could not be kept: {e}");
        }
    }
    Some(RenderImage::new(vec![Frame::new(picture)]))
}

/// The logo of `game` for the gallery: Steam's own small picture if Steam has the game
/// installed, else the copy kept in `folder` when the game was played. `None` for Desktop
/// or a game with neither.
pub fn for_game(game: &str, steam: &SteamGames, folder: &Path) -> Option<RenderImage> {
    if game.is_empty() || games::same(game, games::DESKTOP) {
        return None;
    }
    let picture = steam
        .icon_for(game)
        .and_then(|file| pixels(&file))
        .or_else(|| {
            let file = kept_path(folder, game);
            file.is_file().then(|| pixels(&file)).flatten()
        })?;
    Some(RenderImage::new(vec![Frame::new(picture)]))
}

fn kept_path(folder: &Path, game: &str) -> PathBuf {
    folder.join(format!("{}.png", folder_name(game)))
}

/// Writes `picture` (blue first, as GPUI draws) as an RGBA PNG at `file`, whole or not at
/// all: under another name first, then given its own.
fn keep(picture: &RgbaImage, file: &Path) -> io::Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut rgba = picture.clone();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let unfinished = file.with_extension("partial");
    rgba.save_with_format(&unfinished, ImageFormat::Png)
        .map_err(io::Error::other)
        .and_then(|()| fs::rename(&unfinished, file))
        .inspect_err(|_| {
            let _ = fs::remove_file(&unfinished);
        })
}

/// The size the art behind a game's name is made at, in pixels: twice the place the top
/// bar gives it, so it is sharp on a display scaled up to twice over.
pub const ART: (u32, u32) = (480, 110);
/// How much of the art shows through at its left edge, under the words, and at its most.
const DIMMEST: f32 = 0.12;
const BRIGHTEST: f32 = 0.42;

/// The art in `file` as it is drawn behind a game's name, over a bar of the colour `under`
/// (red, green, blue). `None` if the file gives no picture.
pub fn art(file: &Path, under: [u8; 3]) -> Option<RenderImage> {
    let picture = backdrop(file, under)?;
    Some(RenderImage::new(vec![Frame::new(picture)]))
}

/// A band across the middle of the picture in `file`, in the shape of [`ART`], dimmed
/// into the bar's colour for the words over it: see [`shown`]. The dimming is in the
/// pixels, so what is made here is what is seen. Blue first, as GPUI draws.
fn backdrop(file: &Path, under: [u8; 3]) -> Option<RgbaImage> {
    let whole = image::open(file).ok()?.into_rgb8();
    let (wide, high) = ART;
    // The largest band of that shape the picture holds.
    let band_high = (whole.width() * high / wide).clamp(1, whole.height());
    let band_wide = (band_high * wide / high).clamp(1, whole.width());
    let band = image::imageops::crop_imm(
        &whole,
        (whole.width() - band_wide) / 2,
        (whole.height() - band_high) / 2,
        band_wide,
        band_high,
    )
    .to_image();
    let band = image::imageops::resize(&band, wide, high, FilterType::Triangle);
    Some(RgbaImage::from_fn(wide, high, |x, y| {
        let shown = shown(x as f32 / (wide - 1) as f32);
        let art = band.get_pixel(x, y);
        let mixed = |colour: usize| {
            (f32::from(art[colour]) * shown + f32::from(under[colour]) * (1. - shown)).round() as u8
        };
        image::Rgba([mixed(2), mixed(1), mixed(0), 255])
    }))
}

/// How much of the art shows `across` it, from 0 at its left edge to 1 at its right: the
/// least on the left, where the words are, rising to the most past the middle, and
/// falling away to none over the last quarter, so the art ends in the bar's own colour.
fn shown(across: f32) -> f32 {
    let smooth = |along: f32| {
        let along = along.clamp(0., 1.);
        along * along * (3. - 2. * along)
    };
    let rise = smooth(across / 0.6);
    let fall = 1. - smooth((across - 0.75) / 0.25);
    (DIMMEST + (BRIGHTEST - DIMMEST) * rise) * fall
}

/// A file's picture as GPUI draws one: blue, green, red, then how solid, which is not
/// multiplied into the colours.
fn pixels(file: &Path) -> Option<RgbaImage> {
    let image = file.extension().is_some_and(|kind| {
        kind.eq_ignore_ascii_case("jpg")
            || kind.eq_ignore_ascii_case("jpeg")
            || kind.eq_ignore_ascii_case("png")
    });
    if image {
        let mut picture = image::open(file).ok()?.into_rgba8();
        for pixel in picture.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Some(picture)
    } else {
        icon(file, SIDE)
    }
}

/// The icon a program file carries, `side` pixels square. `None` for a file with no icon
/// of its own.
fn icon(file: &Path, side: u32) -> Option<RgbaImage> {
    unsafe {
        let mut icon = HICON::default();
        // Windows picks the icon's picture nearest this size and fits it. A file with no
        // icon succeeds and gives none.
        SHDefExtractIconW(
            &HSTRING::from(file.as_os_str()),
            0,
            0,
            Some(&mut icon),
            None,
            side,
        )
        .ok()
        .ok()?;
        if icon.is_invalid() {
            return None;
        }
        let mut parts = ICONINFO::default();
        let picture = GetIconInfo(icon, &mut parts)
            .ok()
            .and_then(|()| drawn(&parts));
        let _ = DeleteObject(parts.hbmColor.into());
        let _ = DeleteObject(parts.hbmMask.into());
        let _ = DestroyIcon(icon);
        picture
    }
}

/// An icon's two bitmaps as one picture. The colours hold how solid each pixel is, except
/// in an icon from before Windows XP, whose mask says which pixels show at all.
unsafe fn drawn(parts: &ICONINFO) -> Option<RgbaImage> {
    // An icon of black and white alone keeps both halves in its mask.
    if parts.hbmColor.is_invalid() {
        return None;
    }
    unsafe {
        let mut shape = BITMAP::default();
        let read = GetObjectW(
            parts.hbmColor.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut shape).cast()),
        );
        if read == 0 || shape.bmWidth <= 0 || shape.bmHeight <= 0 {
            return None;
        }
        let (width, height) = (shape.bmWidth as u32, shape.bmHeight as u32);
        let screen = CreateCompatibleDC(None);
        let colours = bits(screen, parts.hbmColor, width, height);
        let mask = bits(screen, parts.hbmMask, width, height);
        let _ = DeleteDC(screen);
        let mut colours = colours?;
        if colours.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
            // In the mask, black shows and white does not.
            let mask = mask?;
            let pixels = colours.as_chunks_mut::<4>().0.iter_mut();
            for (pixel, masked) in pixels.zip(mask.as_chunks::<4>().0) {
                pixel[3] = if masked[0] == 0 { 255 } else { 0 };
            }
        }
        RgbaImage::from_raw(width, height, colours)
    }
}

/// A bitmap's pixels, four bytes each, from the top row down.
unsafe fn bits(screen: HDC, bitmap: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    let mut wanted = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Negative for the top row first.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let rows = unsafe {
        GetDIBits(
            screen,
            bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr().cast::<c_void>()),
            &mut wanted,
            DIB_RGB_COLORS,
        )
    };
    (rows == height as i32).then_some(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windows() -> std::path::PathBuf {
        std::env::var_os("SystemRoot")
            .map_or_else(|| "C:\\Windows".into(), std::path::PathBuf::from)
    }

    #[test]
    fn a_programs_icon_is_read_with_its_see_through_edges() {
        let picture = icon(&windows().join("explorer.exe"), SIDE).expect("Explorer's icon");
        assert_eq!((picture.width(), picture.height()), (SIDE, SIDE));
        let solid = picture.pixels().filter(|pixel| pixel[3] == 255).count();
        let clear = picture.pixels().filter(|pixel| pixel[3] == 0).count();
        assert!(solid > 100, "{solid} solid pixels");
        assert!(clear > 100, "{clear} clear pixels");
        // How solid a pixel is is not multiplied into its colours, which is how GPUI wants
        // it: on the folder's soft edge a colour is brighter than the pixel is solid.
        let brighter = picture
            .pixels()
            .filter(|pixel| pixel[3] > 0 && pixel.0[..3].iter().any(|colour| *colour > pixel[3]))
            .count();
        assert!(brighter > 0, "no pixel brighter than it is solid");
    }

    #[test]
    fn a_file_with_no_icon_has_no_logo() {
        let file = std::env::temp_dir().join(format!("echo-logo-{}.txt", std::process::id()));
        std::fs::write(&file, "no icon in here").unwrap();
        assert!(icon(&file, SIDE).is_none());
        assert!(from(&[file.display().to_string()]).is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(from(&["Q:\\no\\such\\game.exe".to_owned()]).is_none());
        assert!(from(&[]).is_none());
    }

    #[test]
    fn the_first_file_that_gives_a_logo_is_the_one_used() {
        let folder = std::env::temp_dir().join(format!("echo-logo-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // A JPEG of one colour: red 200, green 40, blue 10.
        let jpeg = folder.join("3478031915eb3bbb2e8835a209aeafe066cb0d92.jpg");
        image::RgbImage::from_pixel(8, 8, image::Rgb([200, 40, 10]))
            .save(&jpeg)
            .unwrap();
        let broken = folder.join("broken.jpg");
        std::fs::write(&broken, "not a picture").unwrap();

        // Blue comes first in what GPUI is given.
        let picture = pixels(&jpeg).unwrap();
        let pixel = picture.get_pixel(4, 4);
        assert!(
            pixel[0] < 40 && pixel[2] > 170 && pixel[3] == 255,
            "{pixel:?}"
        );

        let explorer = windows().join("explorer.exe").display().to_string();
        let named = |file: &Path| file.display().to_string();
        let side = |files: &[String]| from(files).map(|logo| logo.size(0).width.0);
        assert_eq!(side(&[named(&jpeg), explorer.clone()]), Some(8));
        // A picture that cannot be read gives way to the next file.
        assert_eq!(side(&[named(&broken), explorer]), Some(SIDE as i32));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_played_games_logo_is_kept_and_read_back_for_the_gallery() {
        let root = std::env::temp_dir().join(format!("echo-logo-keep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let logos = root.join("Logos");
        // A PNG with one solid pixel (red 200, green 40, blue 10) and one clear pixel.
        let source = root.join("source.png");
        fs::create_dir_all(&root).unwrap();
        let mut sample = RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 0, 0]));
        sample.put_pixel(1, 1, image::Rgba([200, 40, 10, 255]));
        sample.save(&source).unwrap();

        let files = [source.display().to_string()];
        // A title with characters Windows forbids is kept under its folder name.
        assert!(from_for(&files, "Call of Duty: Black Ops 7", &logos).is_some());
        let saved = logos.join("Call of Duty Black Ops 7.png");
        assert!(saved.is_file());
        // Colours and transparency survive the round trip, blue first for GPUI.
        let read = pixels(&saved).unwrap();
        assert_eq!(read.get_pixel(1, 1).0, [10, 40, 200, 255]);
        assert_eq!(read.get_pixel(0, 0).0, [0, 0, 0, 0]);

        // Found again by clip folder name with no Steam installed, and Desktop gets none.
        let no_steam = SteamGames::default();
        assert!(for_game("Call of Duty Black Ops 7", &no_steam, &logos).is_some());
        assert!(for_game("Unknown Game", &no_steam, &logos).is_none());
        assert!(from_for(&files, games::DESKTOP, &logos).is_some());
        assert!(!logos.join("Desktop.png").exists());
        assert!(for_game(games::DESKTOP, &no_steam, &logos).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_art_is_dimmest_under_the_words_and_ends_in_the_bars_colour() {
        assert!((shown(0.) - DIMMEST).abs() < 0.001);
        assert!((shown(0.7) - BRIGHTEST).abs() < 0.001);
        assert!(shown(1.).abs() < 0.001);
        let most = (0..=100)
            .map(|step| shown(step as f32 / 100.))
            .fold(0., f32::max);
        assert!(most <= BRIGHTEST + 0.001, "{most}");
        // It only rises to its most, and only falls after it.
        assert!(shown(0.2) < shown(0.4) && shown(0.4) < shown(0.6));
        assert!(shown(0.8) > shown(0.9) && shown(0.9) > shown(1.));
    }

    #[test]
    fn art_is_a_band_of_the_picture_dimmed_into_the_bar() {
        let folder = std::env::temp_dir().join(format!("echo-art-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // Steam's shape of picture, in one colour: red 240, green 120, blue 20.
        let file = folder.join("library_hero.jpg");
        image::RgbImage::from_pixel(1920, 620, image::Rgb([240, 120, 20]))
            .save(&file)
            .unwrap();
        let under = [22, 23, 28];
        let made = backdrop(&file, under).unwrap();
        assert_eq!((made.width(), made.height()), ART);
        assert!(made.pixels().all(|pixel| pixel[3] == 255));
        // Blue first. At its right edge it is the bar; at its most it is 42% the picture.
        let near = |pixel: &image::Rgba<u8>, red: i32, green: i32, blue: i32| {
            (i32::from(pixel[2]) - red).abs() <= 3
                && (i32::from(pixel[1]) - green).abs() <= 3
                && (i32::from(pixel[0]) - blue).abs() <= 3
        };
        let edge = made.get_pixel(ART.0 - 1, 40);
        assert!(near(edge, 22, 23, 28), "{edge:?}");
        let most = made.get_pixel(ART.0 * 7 / 10, 40);
        assert!(near(most, 114, 64, 25), "{most:?}");
        let left = made.get_pixel(0, 40);
        assert!(near(left, 48, 35, 27), "{left:?}");

        // A picture taller than the bar's shape gives its middle, and one that cannot be
        // read gives none.
        let tall = folder.join("tall.jpg");
        image::RgbImage::from_fn(64, 640, |_, y| {
            image::Rgb(if (300..340).contains(&y) {
                [255, 255, 255]
            } else {
                [0, 0, 0]
            })
        })
        .save(&tall)
        .unwrap();
        let made = backdrop(&tall, [0, 0, 0]).unwrap();
        assert!(made.get_pixel(ART.0 * 7 / 10, ART.1 / 2)[0] > 90);
        let broken = folder.join("broken.jpg");
        std::fs::write(&broken, "not a picture").unwrap();
        assert!(backdrop(&broken, under).is_none());
        assert!(art(Path::new("Q:\\no\\such\\library_hero.jpg"), under).is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Writes the art in a file as it is drawn behind a game's name, to be looked at:
    /// `ECHO_TEST_ART=<jpg> ECHO_TEST_PICTURE=<jpg> cargo test -p echo-viewer
    /// writes_the_art -- --ignored`.
    #[test]
    #[ignore = "needs ECHO_TEST_ART and ECHO_TEST_PICTURE"]
    fn writes_the_art() {
        let file = std::env::var("ECHO_TEST_ART").expect("ECHO_TEST_ART");
        let to = std::env::var("ECHO_TEST_PICTURE").expect("ECHO_TEST_PICTURE");
        let made = backdrop(Path::new(&file), [0x16, 0x17, 0x1c]).expect("art");
        image::RgbImage::from_fn(made.width(), made.height(), |x, y| {
            let pixel = made.get_pixel(x, y);
            image::Rgb([pixel[2], pixel[1], pixel[0]])
        })
        .save(&to)
        .unwrap();
    }

    /// Writes a file's logo as a JPEG over grey, to be looked at or measured:
    /// `ECHO_TEST_LOGO=<program or jpg> ECHO_TEST_PICTURE=<jpg> cargo test -p
    /// echo-viewer writes_a_logo -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ECHO_TEST_LOGO and ECHO_TEST_PICTURE"]
    fn writes_a_logo() {
        let file = std::env::var("ECHO_TEST_LOGO").expect("ECHO_TEST_LOGO");
        let to = std::env::var("ECHO_TEST_PICTURE").expect("ECHO_TEST_PICTURE");
        let logo = pixels(Path::new(&file)).expect("a logo");
        let flat = image::RgbImage::from_fn(logo.width(), logo.height(), |x, y| {
            let pixel = logo.get_pixel(x, y);
            let over = |colour: u8| {
                let solid = u32::from(pixel[3]);
                ((u32::from(colour) * solid + 40 * (255 - solid)) / 255) as u8
            };
            image::Rgb([over(pixel[2]), over(pixel[1]), over(pixel[0])])
        });
        flat.save(&to).unwrap();
        let solid = logo.pixels().filter(|pixel| pixel[3] == 255).count();
        println!("{}x{}, {solid} solid pixels", logo.width(), logo.height());
    }
}
