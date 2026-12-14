//! A game's logo, for beside its name: Steam's small picture of the game, or the icon its
//! program file carries, which is the one Windows shows for it on the taskbar. The art
//! behind the name: a wide picture of the game, dimmed for the words over it. And the
//! game's wordmark, its title drawn on nothing, which stands in for the name when it can
//! be read in the bar.
//!
//! All are read from files on disk. Nothing here goes near a running game, and nothing
//! here is fetched from anywhere: which file holds a game's art is `art.rs`'s to say.

use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;

use gpui::RenderImage;
use image::imageops::FilterType;
use image::{Frame, Rgba, RgbaImage};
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

/// The logo from the first of `files` that gives one: a JPEG as it is, any other file's
/// icon. `None` if none of them does.
pub fn from(files: &[String]) -> Option<RenderImage> {
    let picture = files.iter().find_map(|file| pixels(Path::new(file)))?;
    Some(RenderImage::new(vec![Frame::new(picture)]))
}

/// The size the art behind a game's name is made at, in pixels: twice the place the top
/// bar gives it, so it is sharp on a display scaled up to twice over.
pub const ART: (u32, u32) = (640, 110);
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

/// How solid a pixel must be to count as drawn, out of 255: anything fainter is a soft
/// shadow or glow round the letters, not the letters.
const DRAWN: u8 = 24;
/// The narrowest a wordmark may be, as its width over its height once trimmed to what is
/// drawn: a badge near square, shrunk to the bar's height, cannot be read.
const NARROWEST: f32 = 1.6;
/// The darkest a wordmark may be, as how bright its drawn pixels are on average, from 0
/// for black to 1 for white, each counting for as solid as it is: a darker one is lost on
/// the dark bar.
const DARKEST: f32 = 0.35;
/// How many of a darker wordmark's solid pixels must be light for it to be used all the
/// same: white letters with a dark shadow round them, which the bar does not hide.
const LIGHT_ENOUGH: f32 = 0.25;
/// How bright a pixel must be to count as light, from 0 to 1.
const LIGHT: f32 = 0.5;
/// How much of a wordmark's box must be see-through: one that is not is a picture with
/// the title on it, which would be drawn as a block.
const LEAST_CLEAR: f32 = 0.05;
/// The widest a wordmark is kept, in pixels.
pub const WORDMARK_KEPT: u32 = 1200;

/// The wordmark in `picture` (red, green, blue, how solid), trimmed to what is drawn and
/// no wider than [`WORDMARK_KEPT`], if it can stand for a game's name in the bar: wide,
/// light, and on nothing. `None` if it cannot.
pub fn wordmark(picture: &RgbaImage) -> Option<RgbaImage> {
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, pixel) in picture.enumerate_pixels() {
        if pixel[3] >= DRAWN {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if right == 0 {
        return None;
    }
    let (wide, high) = (right - left, bottom - top);
    let trimmed = image::imageops::crop_imm(picture, left, top, wide, high).to_image();
    if (wide as f32) < high as f32 * NARROWEST {
        return None;
    }
    let clear = trimmed.pixels().filter(|pixel| pixel[3] < 128).count();
    if (clear as f32) < LEAST_CLEAR * (wide * high) as f32 {
        return None;
    }
    if brightness(&trimmed) < DARKEST && light(&trimmed) < LIGHT_ENOUGH {
        return None;
    }
    Some(if wide > WORDMARK_KEPT {
        shrink(
            &trimmed,
            WORDMARK_KEPT,
            (high * WORDMARK_KEPT / wide).max(1),
        )
    } else {
        trimmed
    })
}

/// How bright the drawn part of a picture is on average, from 0 for black to 1 for white,
/// each pixel counting for as solid as it is.
fn brightness(picture: &RgbaImage) -> f32 {
    let (mut light, mut solid) = (0., 0.);
    for pixel in picture.pixels() {
        let how_solid = f64::from(pixel[3]);
        light += f64::from(luminance(pixel)) * how_solid;
        solid += how_solid;
    }
    if solid == 0. {
        0.
    } else {
        (light / solid) as f32
    }
}

/// How bright a pixel's colour is, from 0 for black to 1 for white.
fn luminance(pixel: &Rgba<u8>) -> f32 {
    let [red, green, blue, _] = pixel.0.map(f32::from);
    (0.2126 * red + 0.7152 * green + 0.0722 * blue) / 255.
}

/// How many of a picture's solid pixels are light, from 0 to 1.
fn light(picture: &RgbaImage) -> f32 {
    let solid = picture.pixels().filter(|pixel| pixel[3] >= 128);
    let (mut light, mut all) = (0, 0);
    for pixel in solid {
        all += 1;
        light += usize::from(luminance(pixel) >= LIGHT);
    }
    if all == 0 {
        0.
    } else {
        light as f32 / all as f32
    }
}

/// A picture made `wide` by `high`, with how solid each pixel is multiplied into its
/// colours while it is resized, so the colours of see-through pixels do not bleed into the
/// edges of the letters as a dark rim. Given back with it taken out again.
fn shrink(picture: &RgbaImage, wide: u32, high: u32) -> RgbaImage {
    let multiplied = RgbaImage::from_fn(picture.width(), picture.height(), |x, y| {
        let pixel = picture.get_pixel(x, y);
        let solid = u32::from(pixel[3]);
        let times = |colour: u8| ((u32::from(colour) * solid + 127) / 255) as u8;
        Rgba([times(pixel[0]), times(pixel[1]), times(pixel[2]), pixel[3]])
    });
    let mut resized = image::imageops::resize(&multiplied, wide, high, FilterType::Triangle);
    for pixel in resized.pixels_mut() {
        let solid = u32::from(pixel[3]);
        for colour in &mut pixel.0[..3] {
            // A pixel with nothing solid in it keeps its colour, which is not seen.
            if let Some(taken_out) = (u32::from(*colour) * 255 + solid / 2).checked_div(solid) {
                *colour = taken_out.min(255) as u8;
            }
        }
    }
    resized
}

/// The tallest and the widest a wordmark is drawn in the top bar, in pixels, and the
/// room it is given: a wider one is drawn lower, so that a long title is no bigger to the
/// eye than a short one.
const WORDMARK_HIGHEST: f32 = 24.;
const WORDMARK_WIDEST: f32 = 200.;
const WORDMARK_ROOM: f32 = 2600.;
/// How much bigger than its place in the top bar a wordmark is made: sharp there on a
/// display scaled up to twice over, and on the card of a recording, which draws it bigger.
const WORDMARK_SHARP: f32 = 3.;

/// A game's wordmark as GPUI draws it, and its shape.
#[derive(Clone)]
pub struct Wordmark {
    pub image: Arc<RenderImage>,
    /// Its width over its height.
    ratio: f32,
}

impl Wordmark {
    /// A wordmark [`wordmark`] has passed, made to be drawn.
    pub fn new(picture: &RgbaImage) -> Self {
        let ratio = picture.width() as f32 / picture.height().max(1) as f32;
        let (wide, high) = drawn_at(ratio, WORDMARK_SHARP);
        // Never made bigger than it is.
        let mut made = if (high.round() as u32) < picture.height() {
            shrink(
                picture,
                (wide.round() as u32).max(1),
                (high.round() as u32).max(1),
            )
        } else {
            picture.clone()
        };
        for pixel in made.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Self {
            image: Arc::new(RenderImage::new(vec![Frame::new(made)])),
            ratio,
        }
    }

    /// Its width and height where it is drawn `scale` times as big as in the top bar.
    pub fn size(&self, scale: f32) -> (f32, f32) {
        drawn_at(self.ratio, scale)
    }
}

/// The width and height a wordmark of this shape is drawn at, `scale` times as big as in
/// the top bar: the room it is given, no taller than the tallest and no wider than the
/// widest.
fn drawn_at(ratio: f32, scale: f32) -> (f32, f32) {
    let high = (WORDMARK_ROOM / ratio)
        .sqrt()
        .min(WORDMARK_HIGHEST)
        .min(WORDMARK_WIDEST / ratio);
    (high * ratio * scale, high * scale)
}

/// A file's picture as GPUI draws one: blue, green, red, then how solid, which is not
/// multiplied into the colours.
fn pixels(file: &Path) -> Option<RgbaImage> {
    let jpeg = file
        .extension()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("jpg") || kind.eq_ignore_ascii_case("jpeg"));
    if jpeg {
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

    /// A wordmark of a solid block of `colour`, `wide` by `high` with every other column
    /// left clear, as letters leave gaps, on a clear picture with a margin of 20 round it.
    fn drawn(wide: u32, high: u32, colour: [u8; 3]) -> RgbaImage {
        RgbaImage::from_fn(wide + 40, high + 40, |x, y| {
            let inside = (20..wide + 20).contains(&x) && (20..high + 20).contains(&y);
            if inside && (x % 2 == 0 || x == wide + 19) {
                Rgba([colour[0], colour[1], colour[2], 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        })
    }

    #[test]
    fn a_wordmark_is_trimmed_to_what_is_drawn() {
        let kept = wordmark(&drawn(300, 60, [240, 240, 240])).expect("a wide light wordmark");
        assert_eq!((kept.width(), kept.height()), (300, 60));
        // A faint glow round it is not part of it.
        let mut glowing = drawn(300, 60, [240, 240, 240]);
        glowing.put_pixel(0, 0, Rgba([255, 255, 255, DRAWN - 1]));
        assert_eq!(wordmark(&glowing).unwrap().dimensions(), (300, 60));
    }

    #[test]
    fn a_wordmark_that_cannot_be_read_in_the_bar_is_not_used() {
        // Near square, the margin round it not counting.
        assert!(wordmark(&drawn(90, 60, [240, 240, 240])).is_none());
        assert!(wordmark(&drawn(100, 60, [240, 240, 240])).is_some());
        // Dark, which the bar would hide.
        assert!(wordmark(&drawn(300, 60, [40, 30, 30])).is_none());
        assert!(wordmark(&drawn(300, 60, [200, 40, 40])).is_none());
        assert!(wordmark(&drawn(300, 60, [240, 200, 40])).is_some());
        // Dark on the whole, but for white letters in a black shadow, a third of it.
        let shadowed = RgbaImage::from_fn(300, 60, |x, _| match x % 4 {
            0 => Rgba([255, 255, 255, 255]),
            1 | 2 => Rgba([0, 0, 0, 255]),
            _ => Rgba([0, 0, 0, 0]),
        });
        assert!(brightness(&shadowed) < DARKEST);
        assert!(wordmark(&shadowed).is_some());
        // A picture with no clear pixels, and one with nothing drawn.
        let block = RgbaImage::from_pixel(300, 60, Rgba([240, 240, 240, 255]));
        assert!(wordmark(&block).is_none());
        assert!(wordmark(&RgbaImage::from_pixel(300, 60, Rgba([255, 255, 255, 0]))).is_none());
    }

    #[test]
    fn a_big_wordmark_is_kept_smaller_with_no_dark_rim() {
        let kept = wordmark(&drawn(4000, 800, [255, 255, 255])).unwrap();
        assert_eq!(kept.dimensions(), (WORDMARK_KEPT, 240));
        // Its colours come from the white letters, not the black of the clear pixels.
        let rim = kept
            .pixels()
            .filter(|pixel| pixel[3] > 0)
            .map(|pixel| pixel[0])
            .min()
            .unwrap();
        assert!(rim >= 250, "a rim of {rim}");
    }

    #[test]
    fn a_wordmark_is_drawn_in_the_room_it_is_given() {
        // Short and wide alike stay within the tallest and the widest.
        let (wide, high) = drawn_at(2.5, 1.);
        assert!((high - WORDMARK_HIGHEST).abs() < 0.01 && (wide - 60.).abs() < 0.01);
        let (wide, high) = drawn_at(6., 1.);
        assert!((wide * high - WORDMARK_ROOM).abs() < 1., "{wide}x{high}");
        let (wide, high) = drawn_at(18., 1.);
        assert!(
            (wide - WORDMARK_WIDEST).abs() < 0.01 && high < 12.,
            "{wide}x{high}"
        );
        let (wide, high) = drawn_at(6., 1.5);
        assert!((wide * high - WORDMARK_ROOM * 2.25).abs() < 2.);
        // Made three times its place, blue first, and never made bigger than it is.
        let made = Wordmark::new(&wordmark(&drawn(1200, 200, [255, 200, 0])).unwrap());
        let size = made.image.size(0);
        assert_eq!((size.width.0, size.height.0), (375, 62));
        let small = Wordmark::new(&wordmark(&drawn(60, 10, [255, 200, 0])).unwrap());
        assert_eq!(small.image.size(0).height.0, 10);
        assert_eq!(small.image.as_bytes(0).unwrap()[..4], [0, 200, 255, 255]);
    }

    /// Says how many of Steam's wordmarks on this PC would be used, and which are not and
    /// why: `cargo test -p echo-viewer counts_steams_wordmarks -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads this PC's Steam pictures"]
    fn counts_steams_wordmarks() {
        let folder = "c:\\games\\steam\\appcache\\librarycache";
        let mut files = Vec::new();
        for game in std::fs::read_dir(folder).unwrap().flatten() {
            let path = game.path();
            files.push(path.join("logo.png"));
            for inside in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                files.push(inside.path().join("logo.png"));
            }
        }
        let (mut used, mut all) = (0, 0);
        for file in files.iter().filter(|file| file.is_file()) {
            all += 1;
            let picture = image::open(file).unwrap().into_rgba8();
            match wordmark(&picture) {
                Some(_) => used += 1,
                None => println!("not used: {}", file.display()),
            }
        }
        println!("{used} of {all} used");
    }

    /// Writes the pictures the top bar draws for Steam games, by their numbers, at twice
    /// their size there, for a picture of the bar to be put together from: the art, the
    /// logo and the wordmark, if one can be used, as `<number>-art.png` and so on. Files
    /// in `ECHO_TEST_WORDMARKS` give `<name>-wordmark.png`. `ECHO_TEST_STEAM=<librarycache>
    /// ECHO_TEST_GAMES=<n,n> ECHO_TEST_PICTURE=<folder> cargo test -p echo-viewer
    /// writes_the_top_bars_pictures -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ECHO_TEST_STEAM, ECHO_TEST_GAMES and ECHO_TEST_PICTURE"]
    fn writes_the_top_bars_pictures() {
        let steam = std::path::PathBuf::from(std::env::var("ECHO_TEST_STEAM").unwrap());
        let to = std::path::PathBuf::from(std::env::var("ECHO_TEST_PICTURE").unwrap());
        let in_order = |picture: &RgbaImage| {
            let mut picture = picture.clone();
            for pixel in picture.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            picture
        };
        let wordmark_to = |file: &Path, named: &str| {
            let picture = image::open(file).unwrap().into_rgba8();
            match wordmark(&picture) {
                Some(kept) => {
                    let ratio = kept.width() as f32 / kept.height() as f32;
                    let (wide, high) = drawn_at(ratio, 2.);
                    let made = shrink(&kept, wide.round() as u32, high.round() as u32);
                    made.save(to.join(format!("{named}-wordmark.png"))).unwrap();
                    println!("{named}: wordmark {}x{}", made.width(), made.height());
                }
                None => println!("{named}: no wordmark that can be used"),
            }
        };
        for number in std::env::var("ECHO_TEST_GAMES").unwrap().split(',') {
            let folder = steam.join(number);
            let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&folder)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .collect();
            let inside: Vec<_> = files
                .iter()
                .filter(|path| path.is_dir())
                .flat_map(|path| std::fs::read_dir(path).unwrap().flatten())
                .map(|entry| entry.path())
                .collect();
            files.extend(inside);
            let named = |name: &str| files.iter().find(|file| file.ends_with(name)).cloned();
            if let Some(hero) = named("library_hero.jpg") {
                let made = backdrop(&hero, [0x16, 0x17, 0x1c]).unwrap();
                in_order(&made)
                    .save(to.join(format!("{number}-art.png")))
                    .unwrap();
            }
            let icon = files.iter().find(|file| {
                file.file_name()
                    .is_some_and(|name| echo_core_icon_name(&name.to_string_lossy()))
            });
            if let Some(icon) = icon.and_then(|icon| pixels(icon)) {
                in_order(&icon)
                    .save(to.join(format!("{number}-icon.png")))
                    .unwrap();
            }
            if let Some(logo) = named("logo.png") {
                wordmark_to(&logo, number);
            }
        }
        for file in std::env::var("ECHO_TEST_WORDMARKS")
            .unwrap_or_default()
            .split(',')
        {
            if !file.is_empty() {
                let file = Path::new(file);
                wordmark_to(file, &file.file_stem().unwrap().to_string_lossy());
            }
        }
    }

    /// Whether a file is Steam's small picture of a game: a JPEG named by forty hexadecimal
    /// digits.
    fn echo_core_icon_name(file: &str) -> bool {
        file.rsplit_once('.').is_some_and(|(name, kind)| {
            kind == "jpg" && name.len() == 40 && name.chars().all(|c| c.is_ascii_hexdigit())
        })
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
