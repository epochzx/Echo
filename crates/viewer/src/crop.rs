//! Cropping a clip to part of its picture: where the frame is, how dragging its edges,
//! corners and inside moves it, and how a crop is saved.
//!
//! A crop is written into the clip: the picture is encoded again with only that part of
//! it (`compress::crop`), so it is cropped in every program the clip is played or shared
//! in. H.265 and H.264 can say in the stream itself to show only part of the picture,
//! with nothing encoded again, but every program the clip reaches would have to honour
//! that, and the part cut away would stay in the file.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use echo_core::library::{Library, unfinished};
use echo_core::mp4::Muted;

use crate::compress::{self, Stop};
use crate::trim::{self, NewClip};
use crate::work;

/// A crop is never narrower or lower than an eighth of the picture, nor than this many
/// pixels, unless the picture itself is: an encoder refuses a picture that small.
const SMALLEST: u32 = 160;

/// A part of a clip's picture, in the picture's own pixels: every edge on an even pixel,
/// as the picture's colours are kept for two pixels at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    /// All of a picture `size` big, short of a last odd row or column.
    pub fn whole(size: (u32, u32)) -> Self {
        Self {
            left: 0,
            top: 0,
            width: even_down(size.0),
            height: even_down(size.1),
        }
    }

    /// Whether it leaves nothing of a picture `size` big out: no crop at all.
    pub fn is_whole(self, size: (u32, u32)) -> bool {
        self == Self::whole(size)
    }

    fn right(self) -> u32 {
        self.left + self.width
    }

    fn bottom(self) -> u32 {
        self.top + self.height
    }

    /// As much of it as lies inside a picture `size` big: the player is told the size of
    /// a picture by Windows, which can count rows the file's picture does not show.
    pub fn inside(self, size: (u32, u32)) -> Self {
        let whole = Self::whole(size);
        let left = even_down(self.left.min(whole.width.saturating_sub(2)));
        let top = even_down(self.top.min(whole.height.saturating_sub(2)));
        Self {
            left,
            top,
            width: even_down(self.width.min(whole.width - left)),
            height: even_down(self.height.min(whole.height - top)),
        }
    }

    /// Left, top, width and height, as `compress::crop` takes them.
    pub fn as_tuple(self) -> (u32, u32, u32, u32) {
        (self.left, self.top, self.width, self.height)
    }
}

/// What on the frame the mouse has hold of: a corner, an edge, or the inside, which
/// moves the whole frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grip {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Inside,
}

impl Grip {
    /// Whether it moves the left edge, the top, the right and the bottom.
    fn moves(self) -> (bool, bool, bool, bool) {
        match self {
            Grip::TopLeft => (true, true, false, false),
            Grip::Top => (false, true, false, false),
            Grip::TopRight => (false, true, true, false),
            Grip::Right => (false, false, true, false),
            Grip::BottomRight => (false, false, true, true),
            Grip::Bottom => (false, false, false, true),
            Grip::BottomLeft => (true, false, false, true),
            Grip::Left => (true, false, false, false),
            Grip::Inside => (true, true, true, true),
        }
    }
}

/// The smallest width and height a crop of a picture `size` big may have.
pub fn smallest(size: (u32, u32)) -> (u32, u32) {
    let side = |whole: u32| even_down((whole / 8).max(SMALLEST).min(whole));
    (side(size.0), side(size.1))
}

/// What a press at `at` takes hold of, in the picture's own pixels: a corner or an edge
/// of `area` within `reach` of it, the inside, or nothing outside the frame.
pub fn grip_at(area: Area, at: (f32, f32), reach: f32) -> Option<Grip> {
    let (x, y) = at;
    let (left, top) = (area.left as f32, area.top as f32);
    let (right, bottom) = (area.right() as f32, area.bottom() as f32);
    if x < left - reach || x > right + reach || y < top - reach || y > bottom + reach {
        return None;
    }
    // Each edge's reach is the nearer one's where the frame is small enough for the two
    // to meet: a narrow frame can still be taken by either side.
    let near = |at: f32, low: f32, high: f32| {
        let (from_low, from_high) = ((at - low).abs(), (at - high).abs());
        if from_low <= reach && from_low <= from_high {
            Some(false)
        } else if from_high <= reach {
            Some(true)
        } else {
            None
        }
    };
    let across = near(x, left, right);
    let down = near(y, top, bottom);
    Some(match (across, down) {
        (Some(false), Some(false)) => Grip::TopLeft,
        (Some(true), Some(false)) => Grip::TopRight,
        (Some(false), Some(true)) => Grip::BottomLeft,
        (Some(true), Some(true)) => Grip::BottomRight,
        (Some(false), None) => Grip::Left,
        (Some(true), None) => Grip::Right,
        (None, Some(false)) => Grip::Top,
        (None, Some(true)) => Grip::Bottom,
        (None, None) => Grip::Inside,
    })
}

/// What `held` becomes with `grip` moved `by` pixels of the picture across and down,
/// inside a picture `size` big: an edge stops at the picture's edge and short of making
/// the frame smaller than `smallest`, and the whole frame moved stops at the picture's
/// edges at its own size.
pub fn dragged(held: Area, grip: Grip, by: (f32, f32), size: (u32, u32)) -> Area {
    let whole = Area::whole(size);
    let (least_wide, least_high) = smallest(size);
    let (mut left, mut top) = (held.left as i64, held.top as i64);
    let (mut right, mut bottom) = (held.right() as i64, held.bottom() as i64);
    let (dx, dy) = (even(by.0), even(by.1));
    let (max_x, max_y) = (whole.width as i64, whole.height as i64);
    if grip == Grip::Inside {
        let dx = dx.clamp(-left, max_x - right);
        let dy = dy.clamp(-top, max_y - bottom);
        (left, right, top, bottom) = (left + dx, right + dx, top + dy, bottom + dy);
    } else {
        let (moves_left, moves_top, moves_right, moves_bottom) = grip.moves();
        let (least_wide, least_high) = (least_wide as i64, least_high as i64);
        if moves_left {
            left = (left + dx).clamp(0, (right - least_wide).max(0));
        }
        if moves_right {
            right = (right + dx).clamp((left + least_wide).min(max_x), max_x);
        }
        if moves_top {
            top = (top + dy).clamp(0, (bottom - least_high).max(0));
        }
        if moves_bottom {
            bottom = (bottom + dy).clamp((top + least_high).min(max_y), max_y);
        }
    }
    Area {
        left: left as u32,
        top: top as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    }
}

/// The even number of pixels nearest `pixels`.
fn even(pixels: f32) -> i64 {
    ((pixels / 2.).round() as i64) * 2
}

fn even_down(pixels: u32) -> u32 {
    pixels & !1
}

/// The picture outside the frame, 62% black, the frame's line, white at 90%, the lines
/// marking it in thirds, white at 35%, and the marks it is taken by, white: each as a
/// pixel blue first with its colour already multiplied by how solid it is.
const DIMMED: u32 = 0x9E00_0000;
const LINE: u32 = 0xE6E6_E6E6;
const THIRDS: u32 = 0x5959_5959;
const MARK: u32 = 0xFFFF_FFFF;
/// A corner's marks: how long each arm is and how thick, in the window's pixels, and how
/// long an edge's mark is. Each lies over the frame's line and reaches this far past it.
const CORNER: (f32, f32) = (22., 3.);
const EDGE: f32 = 26.;
const MARK_OUT: f32 = CORNER.1 - 1.;

/// The crop's frame as it is drawn over the picture: the part kept, as left, top, right
/// and bottom from 0 to 1 of the picture, and how many of the screen's pixels make one of
/// the window's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub kept: (f32, f32, f32, f32),
    pub scale: f32,
}

impl Frame {
    /// `area` of a picture `size` big, at `scale`.
    pub fn of(area: Area, size: (u32, u32), scale: f32) -> Self {
        let (wide, high) = (size.0.max(1) as f32, size.1.max(1) as f32);
        Self {
            kept: (
                area.left as f32 / wide,
                area.top as f32 / high,
                area.right() as f32 / wide,
                area.bottom() as f32 / high,
            ),
            scale,
        }
    }

    /// How far the drawing reaches past the picture on every side, in the screen's
    /// pixels: a mark on a corner of the frame lies partly outside it, and the frame can
    /// be on the picture's edge.
    pub fn margin(self) -> i32 {
        (MARK_OUT * self.scale).ceil() as i32
    }
}

/// The crop's frame drawn over a picture `picture` big in the screen's pixels, with
/// `frame.margin()` round it: the picture outside the frame dimmed, a line round the frame
/// and two each way across it, marking it in thirds, and marks on its corners and the
/// middles of its edges, which are what it is taken by. The rest is clear, and so is
/// each of `holes` (left, top, right and bottom from the picture's own corner). Each
/// pixel is as `DIMMED` is, row by row from the top.
pub fn shade(picture: (i32, i32), frame: Frame, holes: &[(i32, i32, i32, i32)]) -> Vec<u32> {
    let (wide, high) = (picture.0.max(0), picture.1.max(0));
    let margin = frame.margin();
    let (across, down) = (wide + 2 * margin, high + 2 * margin);
    let mut pixels = vec![0; (across * down) as usize];
    let mut fill = |(left, top, right, bottom): (i32, i32, i32, i32), colour: u32| {
        let (left, right) = (
            (left + margin).clamp(0, across),
            (right + margin).clamp(0, across),
        );
        let (top, bottom) = (
            (top + margin).clamp(0, down),
            (bottom + margin).clamp(0, down),
        );
        if left >= right {
            return;
        }
        for row in top..bottom {
            let at = (row * across) as usize;
            pixels[at + left as usize..at + right as usize].fill(colour);
        }
    };
    let (l, t, r, b) = (
        (frame.kept.0 * wide as f32).round() as i32,
        (frame.kept.1 * high as f32).round() as i32,
        (frame.kept.2 * wide as f32).round() as i32,
        (frame.kept.3 * high as f32).round() as i32,
    );
    let scaled = |pixels: f32| (pixels * frame.scale).round().max(1.) as i32;
    let line = scaled(1.);
    fill((0, 0, wide, high), DIMMED);
    fill((l, t, r, b), 0);
    // The line round the frame, inside it.
    fill((l, t, r, t + line), LINE);
    fill((l, b - line, r, b), LINE);
    fill((l, t, l + line, b), LINE);
    fill((r - line, t, r, b), LINE);
    // Thirds, each way.
    for third in [1, 2] {
        let x = l + (r - l) * third / 3;
        let y = t + (b - t) * third / 3;
        fill((x, t + line, x + line, b - line), THIRDS);
        fill((l + line, y, r - line, y + line), THIRDS);
    }
    // The corners, two arms each, and the edges' middles.
    let (arm, thick, edge, out) = (
        scaled(CORNER.0),
        scaled(CORNER.1),
        scaled(EDGE),
        scaled(MARK_OUT),
    );
    let (outer_l, outer_t, outer_r, outer_b) = (l - out, t - out, r + out, b + out);
    for (x, y, sign_x, sign_y) in [
        (outer_l, outer_t, 1, 1),
        (outer_r, outer_t, -1, 1),
        (outer_l, outer_b, 1, -1),
        (outer_r, outer_b, -1, -1),
    ] {
        let span = |from: i32, sign: i32, length: i32| {
            if sign > 0 {
                (from, from + length)
            } else {
                (from - length, from)
            }
        };
        let (x0, x1) = span(x, sign_x, arm);
        let (y0, y1) = span(y, sign_y, thick);
        fill((x0, y0, x1, y1), MARK);
        let (x0, x1) = span(x, sign_x, thick);
        let (y0, y1) = span(y, sign_y, arm);
        fill((x0, y0, x1, y1), MARK);
    }
    let (middle_x, middle_y) = ((l + r) / 2 - edge / 2, (t + b) / 2 - edge / 2);
    fill((middle_x, outer_t, middle_x + edge, outer_t + thick), MARK);
    fill((middle_x, outer_b - thick, middle_x + edge, outer_b), MARK);
    fill((outer_l, middle_y, outer_l + thick, middle_y + edge), MARK);
    fill((outer_r - thick, middle_y, outer_r, middle_y + edge), MARK);
    for &hole in holes {
        fill(hole, 0);
    }
    pixels
}

/// What is asked of a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    /// The part of the picture kept.
    pub area: Area,
    /// The part of the clip kept, from and to, if the trim handles were moved.
    pub part: Option<(Duration, Duration)>,
    /// What the saved clip says is muted: as the clip is in the player.
    pub muted: Muted,
    /// It takes the clip's place, as Save does; otherwise it is a new clip, as Save copy.
    pub over: bool,
}

/// Saves `clip`, one of `game`'s, cropped as `asked`, and cut down too if a part is
/// asked for: cut first, which copies frames, then cropped, which encodes the picture
/// again. Returns where the saved clip is. Nothing must hold the clip open by the end if
/// it is to be replaced. `progress` hears how far along the crop is, from 0 to 1.
pub fn save(
    clip: &Path,
    library: &Library,
    game: &str,
    asked: Asked,
    stop: &Stop,
    progress: impl FnMut(f32),
) -> Result<PathBuf, String> {
    let _work = work::begin();
    let saved = fs::metadata(clip)
        .and_then(|file| file.modified())
        .map_err(|e| e.to_string())?;
    // A new clip's name is held from here.
    let copy = if asked.over {
        None
    } else {
        Some(NewClip::claim(library, game).map_err(|e| e.to_string())?)
    };
    let target = copy.as_ref().map_or(clip, NewClip::path).to_owned();
    // Written under other names and renamed when whole, so the gallery never lists half
    // a clip: neither name ends in `.mp4`.
    let partial = unfinished(&target);
    let cut = cut_first(&target);
    let source = match asked.part {
        Some((start, end)) => {
            trim::trim(clip, &cut, start, end).map_err(|e| e.to_string())?;
            cut.clone()
        }
        None => clip.to_owned(),
    };
    let area = match echo_core::mp4::streams(&source).and_then(|holds| holds.size) {
        Some(size) => asked.area.inside(size),
        None => asked.area,
    };
    let cropped = compress::crop(
        &source,
        &partial,
        area.as_tuple(),
        asked.muted,
        stop,
        progress,
    );
    if source == cut {
        let _ = fs::remove_file(&cut);
    }
    cropped.map_err(|e| e.to_string())?;
    // What the gallery shows a cropped clip by. The clip is whole and plays without it.
    if let Err(e) = echo_core::mp4::mark_cropped(&partial) {
        eprintln!("the clip is not marked as cropped: {e}");
    }
    if let Some(copy) = copy {
        return copy.place().map_err(|e| e.to_string());
    }
    if let Err(e) = trim::take_the_place_of(&partial, clip, saved) {
        // Left where it is only if the clip has already gone to the bin for it.
        if clip.exists() {
            let _ = fs::remove_file(&partial);
        }
        return Err(e.to_string());
    }
    Ok(target)
}

/// Where the cut a crop is made from is written, beside the clip it will become.
fn cut_first(target: &Path) -> PathBuf {
    target.with_extension("mp4.cut.partial")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (2560, 1440);

    fn area(left: u32, top: u32, width: u32, height: u32) -> Area {
        Area {
            left,
            top,
            width,
            height,
        }
    }

    #[test]
    fn the_whole_picture_is_no_crop() {
        assert_eq!(Area::whole(SIZE), area(0, 0, 2560, 1440));
        assert!(Area::whole(SIZE).is_whole(SIZE));
        assert!(!area(2, 0, 2558, 1440).is_whole(SIZE));
        // A last odd row or column is left out: the picture's colours come in twos.
        assert_eq!(Area::whole((1921, 1081)), area(0, 0, 1920, 1080));
    }

    #[test]
    fn a_crop_keeps_inside_the_picture_the_file_holds() {
        // Windows counted 1088 rows of a picture of 1080.
        let asked = area(400, 600, 1200, 488);
        assert_eq!(asked.inside((1920, 1080)), area(400, 600, 1200, 480));
        assert_eq!(asked.inside((1920, 1088)), asked);
    }

    #[test]
    fn a_crop_is_never_smaller_than_an_eighth_or_too_small_to_encode() {
        assert_eq!(smallest(SIZE), (320, 180));
        assert_eq!(smallest((1280, 720)), (160, 160));
        // A picture smaller than that is its own smallest.
        assert_eq!(smallest((120, 90)), (120, 90));
    }

    #[test]
    fn a_press_takes_the_corner_edge_or_inside_it_is_on() {
        let frame = area(400, 200, 1200, 800);
        let reach = 12.;
        assert_eq!(grip_at(frame, (405., 195.), reach), Some(Grip::TopLeft));
        assert_eq!(
            grip_at(frame, (1600., 1000.), reach),
            Some(Grip::BottomRight)
        );
        assert_eq!(grip_at(frame, (1590., 210.), reach), Some(Grip::TopRight));
        assert_eq!(grip_at(frame, (395., 990.), reach), Some(Grip::BottomLeft));
        assert_eq!(grip_at(frame, (1000., 205.), reach), Some(Grip::Top));
        assert_eq!(grip_at(frame, (1000., 1008.), reach), Some(Grip::Bottom));
        assert_eq!(grip_at(frame, (390., 600.), reach), Some(Grip::Left));
        assert_eq!(grip_at(frame, (1611., 600.), reach), Some(Grip::Right));
        assert_eq!(grip_at(frame, (1000., 600.), reach), Some(Grip::Inside));
        // Outside the frame and its reach, nothing.
        assert_eq!(grip_at(frame, (300., 600.), reach), None);
        assert_eq!(grip_at(frame, (1000., 1100.), reach), None);
        // A frame narrower than two reaches: the nearer edge.
        let narrow = area(400, 200, 16, 800);
        assert_eq!(grip_at(narrow, (406., 600.), reach), Some(Grip::Left));
        assert_eq!(grip_at(narrow, (411., 600.), reach), Some(Grip::Right));
    }

    #[test]
    fn an_edge_moves_on_even_pixels_and_stops_at_the_picture_and_the_smallest() {
        let frame = area(400, 200, 1200, 800);
        // Moved in, on an even pixel.
        assert_eq!(
            dragged(frame, Grip::Left, (101., 0.), SIZE),
            area(502, 200, 1098, 800)
        );
        // Out past the picture's edge, it stops there.
        assert_eq!(
            dragged(frame, Grip::TopLeft, (-900., -900.), SIZE),
            area(0, 0, 1600, 1000)
        );
        assert_eq!(
            dragged(frame, Grip::BottomRight, (5000., 5000.), SIZE),
            area(400, 200, 2160, 1240)
        );
        // In past the other edge, it stops the smallest frame short of it.
        assert_eq!(
            dragged(frame, Grip::Right, (-5000., 0.), SIZE),
            area(400, 200, 320, 800)
        );
        assert_eq!(
            dragged(frame, Grip::Top, (0., 5000.), SIZE),
            area(400, 820, 1200, 180)
        );
    }

    #[test]
    fn the_inside_moves_the_frame_whole_up_to_the_picture_edges() {
        let frame = area(400, 200, 1200, 800);
        assert_eq!(
            dragged(frame, Grip::Inside, (-33., 51.), SIZE),
            area(366, 252, 1200, 800)
        );
        assert_eq!(
            dragged(frame, Grip::Inside, (-5000., 5000.), SIZE),
            area(0, 640, 1200, 800)
        );
        assert_eq!(
            dragged(frame, Grip::Inside, (5000., -5000.), SIZE),
            area(1360, 0, 1200, 800)
        );
    }

    #[test]
    fn a_cropped_cut_is_written_where_no_clip_is_listed() {
        assert_eq!(
            cut_first(Path::new(r"D:\Clips\Game\a clip.mp4")),
            PathBuf::from(r"D:\Clips\Game\a clip.mp4.cut.partial")
        );
    }

    /// The pixel at `(x, y)` from the picture's own corner, in a drawing of it.
    fn pixel(pixels: &[u32], picture: (i32, i32), frame: Frame, (x, y): (i32, i32)) -> u32 {
        let margin = frame.margin();
        pixels[((y + margin) * (picture.0 + 2 * margin) + x + margin) as usize]
    }

    #[test]
    fn the_frame_dims_what_is_cut_off_and_leaves_the_rest_clear() {
        // 300 by 150 of a 1200 by 600 picture, from 300, 150, drawn at 600 by 300.
        let picture = (600, 300);
        let frame = Frame::of(area(300, 150, 600, 300), (1200, 600), 1.);
        assert_eq!(frame.kept, (0.25, 0.25, 0.75, 0.75));
        let pixels = shade(picture, frame, &[]);
        let at = |x, y| pixel(&pixels, picture, frame, (x, y));
        assert_eq!(pixels.len(), (604 * 304) as usize);
        // Outside the frame, dimmed; inside it, clear; past the picture, nothing.
        assert_eq!(at(10, 10), DIMMED);
        assert_eq!(at(590, 290), DIMMED);
        assert_eq!(at(100, 150), DIMMED);
        assert_eq!(at(260, 100), 0);
        assert_eq!(at(-1, 10), 0);
        assert_eq!(at(600, 290), 0);
        // Its line, inside its edges, and its thirds.
        assert_eq!(at(150, 100), LINE);
        assert_eq!(at(449, 100), LINE);
        assert_eq!(at(250, 75), LINE);
        assert_eq!(at(250, 224), LINE);
        assert_eq!(at(250, 225), DIMMED);
        assert_eq!(at(250, 125), THIRDS);
        assert_eq!(at(250, 175), THIRDS);
        assert_eq!(at(200, 125), THIRDS);
        assert_eq!(at(350, 120), THIRDS);
        // The corners' marks reach 2 px out and 20 px in, 3 px thick.
        assert_eq!(at(148, 73), MARK);
        assert_eq!(at(169, 75), MARK);
        assert_eq!(at(170, 75), LINE);
        assert_eq!(at(150, 94), MARK);
        assert_eq!(at(152, 90), 0);
        assert_eq!(at(451, 226), MARK);
        // The edges' middles: 26 long, about the middle.
        assert_eq!(at(287, 73), MARK);
        assert_eq!(at(312, 73), MARK);
        assert_eq!(at(286, 73), DIMMED);
        assert_eq!(at(148, 150), MARK);
    }

    #[test]
    fn the_frame_round_the_whole_picture_has_its_marks_past_the_edges() {
        let picture = (400, 200);
        let frame = Frame::of(Area::whole((800, 400)), (800, 400), 1.);
        let pixels = shade(picture, frame, &[]);
        let at = |x, y| pixel(&pixels, picture, frame, (x, y));
        assert_eq!(at(-2, -2), MARK);
        assert_eq!(at(401, 201), MARK);
        assert_eq!(at(-2, 30), 0);
        assert_eq!(at(0, 30), LINE);
        assert_eq!(at(10, 30), 0);
        assert!(!pixels.contains(&DIMMED));
    }

    #[test]
    fn the_frame_is_drawn_to_the_screens_scale() {
        // At 150%, a line is 2 px (1.5 rounded) and a mark reaches 3 px out, 5 px thick.
        let picture = (900, 450);
        let frame = Frame::of(area(400, 200, 400, 200), (1200, 600), 1.5);
        assert_eq!(frame.margin(), 3);
        let pixels = shade(picture, frame, &[]);
        let at = |x, y| pixel(&pixels, picture, frame, (x, y));
        assert_eq!(at(300, 190), LINE);
        assert_eq!(at(301, 190), LINE);
        assert_eq!(at(302, 190), 0);
        assert_eq!(at(297, 160), MARK);
        assert_eq!(at(301, 160), MARK);
        assert_eq!(at(302, 160), 0);
    }

    #[test]
    fn a_hole_in_the_picture_is_left_clear() {
        let picture = (600, 300);
        let frame = Frame::of(area(300, 150, 600, 300), (1200, 600), 1.);
        let pixels = shade(picture, frame, &[(0, 260, 600, 300)]);
        let at = |x, y| pixel(&pixels, picture, frame, (x, y));
        assert_eq!(at(10, 259), DIMMED);
        assert_eq!(at(10, 260), 0);
        assert_eq!(at(599, 299), 0);
    }
}
