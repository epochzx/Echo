//! Small pictures of a clip along its length, for the trim bar. They are made on a thread
//! of their own, one keyframe each, and kept in memory: nothing of the clip is written
//! anywhere.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use gpui::RenderImage;
use image::{Frame, RgbImage, RgbaImage};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use crate::thumbnails::Stills;

/// The most pictures made of one clip.
const MOST: usize = 32;
/// A picture fits inside this, keeping the clip's shape.
const WITHIN: (u32, u32) = (192, 108);

/// Stops the pictures being made, and lets go of the clip's file, when dropped. The one
/// being made at that moment is finished first.
pub struct Making(Arc<AtomicBool>);

impl Drop for Making {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The times pictures are made for in a clip `length` seconds long: one a second, which
/// is how far apart our clips' keyframes are, up to `MOST` spread evenly.
pub fn times(length: f64) -> Vec<Duration> {
    if !length.is_finite() || length <= 0. {
        return Vec::new();
    }
    let count = (length.ceil() as usize).clamp(1, MOST);
    (0..count)
        .map(|index| Duration::from_secs_f64(length * index as f64 / count as f64))
        .collect()
}

/// How many pictures of `shape` (width over height) fill a strip `width` wide and
/// `height` high side by side.
pub fn across(width: f32, height: f32, shape: f32) -> usize {
    let each = height * shape;
    if each <= 0. || width <= 0. {
        return 0;
    }
    ((width / each).round() as usize).max(1)
}

/// Which of `made` pictures, evenly spread through the clip, goes in place `place` of
/// `shown` across the strip: the one for the time that place starts at.
pub fn picture_for(place: usize, shown: usize, made: usize) -> usize {
    if shown == 0 || made == 0 {
        return 0;
    }
    (place * made / shown).min(made - 1)
}

/// Starts making a picture for each of `times` in `clip`, in order. Each is sent on
/// `made` with its place in `times` as soon as it is ready.
pub fn start(
    clip: PathBuf,
    times: Vec<Duration>,
    made: UnboundedSender<(usize, RenderImage)>,
) -> Making {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("filmstrip".into())
        .spawn(move || run(&clip, &times, &stopped, &made));
    if let Err(e) = spawned {
        eprintln!("no pictures along the trim bar: {e}");
    }
    Making(stop)
}

fn run(
    clip: &std::path::Path,
    times: &[Duration],
    stop: &AtomicBool,
    made: &UnboundedSender<(usize, RenderImage)>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            return;
        }
    }
    match Stills::open(clip, WITHIN) {
        Ok(stills) => {
            for (place, time) in times.iter().enumerate() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // A time with no picture leaves its place empty.
                let Ok((_, picture)) = stills.at(*time) else {
                    continue;
                };
                if made.unbounded_send((place, drawable(&picture))).is_err() {
                    break;
                }
            }
        }
        Err(e) => eprintln!("no pictures along the trim bar: {e}"),
    }
    // The clip's file is let go of before this returns.
    unsafe {
        let _ = MFShutdown();
    }
}

/// A picture as GPUI draws one: blue first, and nothing see-through.
fn drawable(picture: &RgbImage) -> RenderImage {
    let mut pixels = Vec::with_capacity(picture.as_raw().len() / 3 * 4);
    for pixel in picture.pixels() {
        pixels.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
    }
    let picture = RgbaImage::from_raw(picture.width(), picture.height(), pixels)
        .expect("four bytes for every pixel");
    RenderImage::new(vec![Frame::new(picture)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_gets_a_picture_a_second_up_to_a_limit() {
        assert!(times(0.).is_empty());
        assert_eq!(times(0.4), vec![Duration::ZERO]);
        assert_eq!(
            times(3.2),
            [0., 0.8, 1.6, 2.4].map(Duration::from_secs_f64).to_vec()
        );
        let long = times(600.);
        assert_eq!(long.len(), MOST);
        assert_eq!(long[0], Duration::ZERO);
        assert!(long[MOST - 1] < Duration::from_secs(600));
    }

    #[test]
    fn pictures_fill_the_strip_side_by_side() {
        // 16:9 pictures 54 high are 96 wide.
        assert_eq!(across(960., 54., 16. / 9.), 10);
        assert_eq!(across(1000., 54., 16. / 9.), 10);
        assert_eq!(across(20., 54., 16. / 9.), 1);
        assert_eq!(across(0., 54., 16. / 9.), 0);
    }

    #[test]
    fn each_place_shows_the_picture_for_where_it_starts() {
        // As many made as shown: one each.
        assert_eq!(
            (0..4)
                .map(|place| picture_for(place, 4, 4))
                .collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        // Fewer places than pictures: some are passed over.
        assert_eq!(
            (0..3)
                .map(|place| picture_for(place, 3, 6))
                .collect::<Vec<_>>(),
            [0, 2, 4]
        );
        // More places than pictures: some repeat.
        assert_eq!(
            (0..4)
                .map(|place| picture_for(place, 4, 2))
                .collect::<Vec<_>>(),
            [0, 0, 1, 1]
        );
        assert_eq!(picture_for(0, 0, 0), 0);
    }

    #[test]
    fn a_picture_is_handed_over_blue_first() {
        let picture = RgbImage::from_raw(1, 1, vec![10, 20, 30]).unwrap();
        let drawn = drawable(&picture);
        assert_eq!(drawn.as_bytes(0), Some(&[30, 20, 10, 255][..]));
    }

    /// Makes the pictures for a clip with no window open and prints when each was made
    /// and for what time, never the picture: `REPLAY_TEST_CLIP` names the clip.
    #[test]
    #[ignore = "needs a clip named by REPLAY_TEST_CLIP"]
    fn a_real_clip_gives_pictures_along_its_length() {
        let clip = PathBuf::from(std::env::var_os("REPLAY_TEST_CLIP").expect("a clip"));
        let length = replay_core::mp4::duration(&clip)
            .expect("a length")
            .as_secs_f64();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        }
        let started = std::time::Instant::now();
        let stills = Stills::open(&clip, WITHIN).unwrap();
        for time in times(length) {
            let (at, picture) = stills.at(time).unwrap();
            println!(
                "asked {:.3} got {:.3}, {}x{}, {} ms in",
                time.as_secs_f64(),
                at.as_secs_f64(),
                picture.width(),
                picture.height(),
                started.elapsed().as_millis()
            );
        }
    }
}
