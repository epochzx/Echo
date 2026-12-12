//! A game's logo, for beside its name: Steam's small picture of the game, or the icon its
//! program file carries, which is the one Windows shows for it on the taskbar.
//!
//! Both are files on disk, named by the recorder. Nothing here goes near a running game,
//! and nothing is fetched from anywhere.

use std::ffi::c_void;
use std::path::Path;

use gpui::RenderImage;
use image::{Frame, RgbaImage};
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
        let file = std::env::temp_dir().join(format!("replay-logo-{}.txt", std::process::id()));
        std::fs::write(&file, "no icon in here").unwrap();
        assert!(icon(&file, SIDE).is_none());
        assert!(from(&[file.display().to_string()]).is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(from(&["Q:\\no\\such\\game.exe".to_owned()]).is_none());
        assert!(from(&[]).is_none());
    }

    #[test]
    fn the_first_file_that_gives_a_logo_is_the_one_used() {
        let folder = std::env::temp_dir().join(format!("replay-logo-{}", std::process::id()));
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

    /// Writes a file's logo as a JPEG over grey, to be looked at or measured:
    /// `REPLAY_TEST_LOGO=<program or jpg> REPLAY_TEST_PICTURE=<jpg> cargo test -p
    /// replay-viewer writes_a_logo -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs REPLAY_TEST_LOGO and REPLAY_TEST_PICTURE"]
    fn writes_a_logo() {
        let file = std::env::var("REPLAY_TEST_LOGO").expect("REPLAY_TEST_LOGO");
        let to = std::env::var("REPLAY_TEST_PICTURE").expect("REPLAY_TEST_PICTURE");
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
