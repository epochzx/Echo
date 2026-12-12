//! The cursor while the middle button is held to scroll (`widgets::Autoscroll`): a round
//! white mark with an arrow up, down or both, drawn here, as GPUI's own cursors have none
//! like it.
//!
//! GPUI sets the window's cursor only when Windows asks for it (`WM_SETCURSOR`), and
//! Windows does not ask while the mouse is captured, which GPUI does on every press: one
//! set here holds until the button is let go.

use std::cell::RefCell;
use std::ffi::c_void;

use gpui::Rgba;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HCURSOR, ICONINFO, IDC_ARROW, LoadCursorW, SetCursor,
};

/// Which way the page is moving, which is the arrow the cursor shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heading {
    Still,
    Up,
    Down,
}

/// How wide the mark is at 100% scaling.
const MARK: f32 = 22.;

thread_local! {
    /// Cursors made so far, by size and heading: they are kept for the life of the window.
    static MADE: RefCell<Vec<(u32, Heading, HCURSOR)>> = const { RefCell::new(Vec::new()) };
}

/// Makes the cursor the mark for `heading`, at the window's `scale`. Called each frame
/// the button is held, so the arrow follows the mouse.
pub fn show(heading: Heading, scale: f32) {
    let size = size_at(scale);
    let made = MADE.with_borrow_mut(|made| {
        if let Some((_, _, cursor)) = made.iter().find(|(s, h, _)| *s == size && *h == heading) {
            return Some(*cursor);
        }
        let cursor = make(size, &picture(size, heading))?;
        made.push((size, heading, cursor));
        Some(cursor)
    });
    if let Some(cursor) = made {
        // SAFETY: a cursor of ours, kept for the life of the window.
        unsafe { SetCursor(Some(cursor)) };
    }
}

/// Puts the arrow back as the button is let go. GPUI gives the cursor that belongs where
/// the mouse is as soon as it moves.
pub fn restore() {
    // SAFETY: a cursor of Windows' own, which is never freed.
    if let Ok(arrow) = unsafe { LoadCursorW(None, IDC_ARROW) } {
        unsafe { SetCursor(Some(arrow)) };
    }
}

/// How many pixels square the cursor is at a scaling: the mark, with a pixel round it
/// for its soft edge.
fn size_at(scale: f32) -> u32 {
    (MARK * scale.max(1.)).ceil() as u32 + 2
}

/// The mark, `size` pixels square, top row first, each pixel blue, green, red and alpha,
/// alpha not multiplied in. As a browser's scroll cursor is: still, a solid white round
/// with a thin dark rim, a black dot in the middle and a black triangle above and below
/// it; moving, the dot alone and one triangle the way the page goes, dark inside a white
/// line. Either shows on dark clips and light ones alike.
fn picture(size: u32, heading: Heading) -> Vec<[u8; 4]> {
    let scale = (size - 2) as f32 / MARK;
    let middle = size as f32 / 2.;
    let outer = MARK / 2. * scale;
    let rim = scale.max(1.);
    let dot = 1.6 * scale;
    // A triangle: half as wide as its base, where its point is and where its base is,
    // from the middle.
    let (half, point, base) = (4. * scale, 8. * scale, 3.6 * scale);
    // Moving, it is a browser's too: no round, a dot where the mouse points and a
    // triangle beside it the way the page goes, both dark inside a white line.
    let (moving_dot, gap, moving_half, moving_tall) =
        (3. * scale, 1. * scale, 5. * scale, 6. * scale);
    let way = match heading {
        Heading::Still => 0.,
        Heading::Up => -1.,
        Heading::Down => 1.,
    };
    let mut pixels = Vec::with_capacity((size * size) as usize);
    for row in 0..size {
        for column in 0..size {
            let x = column as f32 + 0.5 - middle;
            let y = row as f32 + 0.5 - middle;
            let from_middle = (x * x + y * y).sqrt();
            let mut pixel = [0.; 4];
            if heading == Heading::Still {
                let all = covered(outer - from_middle);
                let fill = covered(outer - rim - from_middle);
                over(&mut pixel, WHITE, fill);
                over(&mut pixel, RIM, all - fill);
                let up = triangle(x, y, [(0., -point), (half, -base), (-half, -base)]);
                let down = triangle(x, y, [(0., point), (-half, base), (half, base)]);
                let ink = covered(dot - from_middle)
                    .max(covered(up))
                    .max(covered(down));
                over(&mut pixel, BLACK, ink.min(fill));
            } else {
                // Drawn pointing down, and turned over for up.
                let y = y * way;
                let near = moving_dot + gap;
                let arrow = triangle(
                    x,
                    y,
                    [
                        (0., near + moving_tall),
                        (-moving_half, near),
                        (moving_half, near),
                    ],
                );
                let inside = (moving_dot - from_middle).max(arrow);
                over(&mut pixel, WHITE, covered(inside));
                over(&mut pixel, RIM, covered(inside - rim));
            }
            let [r, g, b, a] = pixel.map(|channel| (channel * 255.).round() as u8);
            pixels.push([b, g, r, a]);
        }
    }
    pixels
}

const WHITE: Rgba = Rgba {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
const BLACK: Rgba = Rgba {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
/// Dark enough to edge the white on a light picture, not so black it reads as a ring.
const RIM: Rgba = Rgba {
    r: 0.15,
    g: 0.15,
    b: 0.15,
    a: 1.,
};

/// How much of a pixel an edge `inside` pixels further out covers.
fn covered(inside: f32) -> f32 {
    (inside + 0.5).clamp(0., 1.)
}

/// How far inside a triangle the pixel at `x`, `y` is, by its nearest edge: less than
/// nothing outside it. Its corners are given clockwise on the screen (y down).
fn triangle(x: f32, y: f32, corners: [(f32, f32); 3]) -> f32 {
    let mut inside = f32::MAX;
    for edge in 0..3 {
        let (from, to) = (corners[edge], corners[(edge + 1) % 3]);
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = (dx * dx + dy * dy).sqrt();
        inside = inside.min((dx * (y - from.1) - dy * (x - from.0)) / length);
    }
    inside
}

/// Lays `color`, covering `amount` of the pixel, over what the pixel holds.
fn over(pixel: &mut [f32; 4], color: Rgba, amount: f32) {
    let amount = amount.clamp(0., 1.) * color.a;
    if amount <= 0. {
        return;
    }
    let below = pixel[3] * (1. - amount);
    let alpha = amount + below;
    for (channel, value) in [color.r, color.g, color.b].into_iter().enumerate() {
        pixel[channel] = (value * amount + pixel[channel] * below) / alpha;
    }
    pixel[3] = alpha;
}

/// A cursor of `pixels`, `size` square, its point in the middle.
fn make(size: u32, pixels: &[[u8; 4]]) -> Option<HCURSOR> {
    let header = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            // Top row first.
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // The mask is ignored where the colours carry alpha, but a cursor needs one: all clear.
    let mask_bits = vec![0u8; size.div_ceil(16) as usize * 2 * size as usize];
    // SAFETY: the bits Windows hands back are `size` square at 4 bytes a pixel, and
    // `pixels` is as many; both bitmaps are freed once the cursor has copied them.
    unsafe {
        let mut bits: *mut c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() || pixels.len() != (size * size) as usize {
            let _ = DeleteObject(color.into());
            return None;
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr().cast::<u8>(), bits.cast(), pixels.len() * 4);
        let mask = CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            Some(mask_bits.as_ptr().cast()),
        );
        let cursor = CreateIconIndirect(&ICONINFO {
            fIcon: false.into(),
            xHotspot: size / 2,
            yHotspot: size / 2,
            hbmMask: mask,
            hbmColor: color,
        });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        cursor.ok().map(|icon| HCURSOR(icon.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pixels: &[[u8; 4]], size: u32, x: u32, y: u32) -> [u8; 4] {
        pixels[(y * size + x) as usize]
    }

    #[test]
    fn the_cursor_is_a_round_mark_its_size_at_the_windows_scaling() {
        assert_eq!(size_at(1.), 24);
        assert_eq!(size_at(1.5), 35);
        let size = size_at(1.);
        let pixels = picture(size, Heading::Still);
        assert_eq!(pixels.len(), (size * size) as usize);
        // Clear in the corners, solid in the middle.
        assert_eq!(at(&pixels, size, 0, 0)[3], 0);
        assert_eq!(at(&pixels, size, size - 1, size - 1)[3], 0);
        assert_eq!(at(&pixels, size, size / 2, size / 2)[3], 255);
    }

    #[test]
    fn windows_takes_each_picture_as_a_cursor() {
        for scale in [1., 1.25, 1.5, 2.] {
            for heading in [Heading::Still, Heading::Up, Heading::Down] {
                let size = size_at(scale);
                assert!(make(size, &picture(size, heading)).is_some());
            }
        }
    }

    /// `ECHO_CURSOR_PNG=<file> cargo test -p echo-viewer cursor_picture -- --ignored`
    /// writes the three cursors side by side at 200%, eight times over, to look at.
    #[test]
    #[ignore]
    fn cursor_picture() {
        let path = std::env::var("ECHO_CURSOR_PNG").expect("ECHO_CURSOR_PNG");
        let size = size_at(2.);
        let zoom = 8;
        let headings = [Heading::Still, Heading::Up, Heading::Down];
        let mut sheet = image::RgbaImage::new(size * zoom * 3, size * zoom);
        for (place, heading) in headings.into_iter().enumerate() {
            let pixels = picture(size, heading);
            for (x, y, pixel) in sheet.enumerate_pixels_mut() {
                if x / (size * zoom) != place as u32 {
                    continue;
                }
                let [b, g, r, a] = at(&pixels, size, x % (size * zoom) / zoom, y / zoom);
                // On grey, so the white mark and its rim both show.
                let mix = |c: u8| ((c as u32 * a as u32 + 96 * (255 - a as u32)) / 255) as u8;
                *pixel = image::Rgba([mix(r), mix(g), mix(b), 255]);
            }
        }
        sheet.save(path).unwrap();
    }

    #[test]
    fn still_the_cursor_is_a_white_round_with_both_arrows() {
        let size = size_at(1.);
        // Black on the white: a pixel in the middle of each triangle, and the dot.
        let black = |pixels: &[[u8; 4]], y: u32| at(pixels, size, size / 2, y)[1] < 0x40;
        let (top, bottom) = (size / 2 - 6, size / 2 + 5);
        let still = picture(size, Heading::Still);
        assert!(black(&still, top) && black(&still, bottom));
        assert!(black(&still, size / 2));
        assert_ne!(picture(size, Heading::Up), still);
        // White between them.
        assert_eq!(
            at(&still, size, size / 2 + 6, size / 2),
            [255, 255, 255, 255]
        );
    }

    #[test]
    fn moving_the_cursor_is_a_dot_and_one_arrow_dark_inside_a_white_line() {
        let size = size_at(1.);
        let middle = size / 2;
        let alpha = |pixels: &[[u8; 4]], x: u32, y: u32| at(pixels, size, x, y)[3];
        let dark = |pixels: &[[u8; 4]], x: u32, y: u32| {
            let [b, g, r, a] = at(pixels, size, x, y);
            a == 255 && r < 0x40 && g < 0x40 && b < 0x40
        };
        let down = picture(size, Heading::Down);
        // The dot, and the arrow below it, each dark in the middle.
        assert!(dark(&down, middle, middle));
        assert!(dark(&down, middle, middle + 5));
        // The arrow's top is its white line.
        assert_eq!(at(&down, size, middle, middle + 4), [255, 255, 255, 255]);
        // Nothing above, and no round round them.
        assert_eq!(alpha(&down, middle, middle - 5), 0);
        assert_eq!(alpha(&down, middle + 8, middle), 0);
        // Up is the same turned over.
        let up = picture(size, Heading::Up);
        assert!(dark(&up, middle, middle - 6));
        assert_eq!(alpha(&up, middle, middle + 6), 0);
    }
}
