//! Small pictures of a clip along its length, for the trim bar. They are made on a few
//! threads of their own, one keyframe each, the ones the bar shows first, and kept in
//! memory: nothing of the clip is written anywhere.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use gpui::RenderImage;
use image::{Frame, RgbImage, RgbaImage};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use crate::thumbnails::Stills;

/// The most pictures made of one clip.
const MOST: usize = 32;
/// A picture fits inside this, keeping the clip's shape.
const WITHIN: (u32, u32) = (192, 108);
/// The most threads that make one clip's pictures between them.
const MOST_THREADS: usize = 8;

/// How many threads make one clip's pictures: half of what the processor runs at once,
/// since each picture is one thread's work and the time to fill the bar fell with every
/// thread added up to eight.
fn threads() -> usize {
    let at_once = std::thread::available_parallelism().map_or(2, |count| count.get());
    (at_once / 2).clamp(1, MOST_THREADS)
}

/// Stops the pictures being made, and lets go of the clip's file, when dropped. Each
/// thread finishes the one it is making at that moment first.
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

/// The order `made` pictures are made in when `shown` of them fit across the strip:
/// the ones the strip shows first, left to right, then the ones it passes over, which a
/// wider window would show.
pub fn order(made: usize, shown: usize) -> Vec<usize> {
    let mut order: Vec<usize> = Vec::with_capacity(made);
    let mut taken = vec![false; made];
    let first = (0..shown).map(|place| picture_for(place, shown, made));
    for picture in first.chain(0..made) {
        if picture < made && !std::mem::replace(&mut taken[picture], true) {
            order.push(picture);
        }
    }
    order
}

/// What the threads making one clip's pictures share.
struct Work {
    clip: PathBuf,
    times: Vec<Duration>,
    /// The places in `times`, in the order they are made.
    order: Vec<usize>,
    /// How far through `order` the threads have got between them.
    next: AtomicUsize,
    stop: Arc<AtomicBool>,
}

/// Starts making a picture for each of `times` in `clip`, taking them in `order`. Each
/// is sent on `made` with its place in `times` as soon as it is ready; `made` closes
/// when the last has been.
pub fn start(
    clip: PathBuf,
    times: Vec<Duration>,
    order: Vec<usize>,
    made: UnboundedSender<(usize, RenderImage)>,
) -> Making {
    start_on(threads(), clip, times, order, made)
}

fn start_on(
    threads: usize,
    clip: PathBuf,
    times: Vec<Duration>,
    order: Vec<usize>,
    made: UnboundedSender<(usize, RenderImage)>,
) -> Making {
    let stop = Arc::new(AtomicBool::new(false));
    let threads = threads.min(order.len());
    let work = Arc::new(Work {
        clip,
        times,
        order,
        next: AtomicUsize::new(0),
        stop: stop.clone(),
    });
    for _ in 0..threads {
        let (work, made) = (work.clone(), made.clone());
        let spawned = std::thread::Builder::new()
            .name("filmstrip".into())
            .spawn(move || run(&work, &made));
        if let Err(e) = spawned {
            eprintln!("no pictures along the trim bar: {e}");
        }
    }
    Making(stop)
}

/// One thread's share: its own reader on the clip, and whichever picture is next until
/// none is left.
fn run(work: &Work, made: &UnboundedSender<(usize, RenderImage)>) {
    unsafe {
        // A game running beside the viewer goes first.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            return;
        }
    }
    match Stills::open(&work.clip, WITHIN) {
        Ok(stills) => {
            while !work.stop.load(Ordering::Relaxed) {
                let Some(&place) = work.order.get(work.next.fetch_add(1, Ordering::Relaxed)) else {
                    break;
                };
                // A time with no picture leaves its place empty.
                let Some(Ok((_, picture))) = work.times.get(place).map(|time| stills.at(*time))
                else {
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

/// Makes a picture of the frame showing at `time` in `clip`, fitting inside `within`, on
/// a thread of its own below normal priority, and sends it to `made`: nothing if the clip
/// gives none. The clip's file is held open until it has been sent. `shape` is the
/// picture's width and height as the file says, where it does: ⚠️ Windows hands over an
/// H.265 picture with the rows its encoder added to make up a whole block (1088 of a
/// 1080 picture), and they are cut off its foot.
pub fn still(
    clip: PathBuf,
    time: Duration,
    within: (u32, u32),
    shape: Option<(u32, u32)>,
    made: futures::channel::oneshot::Sender<Option<RenderImage>>,
) {
    let spawned = std::thread::Builder::new()
        .name("still".into())
        .spawn(move || {
            let picture = unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
                    None
                } else {
                    let picture = Stills::open(&clip, within)
                        .and_then(|stills| stills.exactly(time))
                        .inspect_err(|e| eprintln!("no still of the clip to crop: {e}"))
                        .ok()
                        .map(|(_, picture)| drawable(&shown_part(picture, shape)));
                    let _ = MFShutdown();
                    picture
                }
            };
            let _ = made.send(picture);
        });
    if let Err(e) = spawned {
        eprintln!("no still of the clip to crop: {e}");
    }
}

/// The part of a decoded picture a clip of `shape` shows: rows past that shape at the
/// picture's foot cut off.
fn shown_part(picture: RgbImage, shape: Option<(u32, u32)>) -> RgbImage {
    let Some((wide, high)) = shape.filter(|(wide, high)| *wide > 0 && *high > 0) else {
        return picture;
    };
    let rows = (u64::from(picture.width()) * u64::from(high)).div_ceil(u64::from(wide)) as u32;
    if rows == 0 || rows >= picture.height() {
        return picture;
    }
    image::imageops::crop_imm(&picture, 0, 0, picture.width(), rows).to_image()
}

/// A picture as GPUI draws one: blue first, and nothing see-through.
pub fn drawable(picture: &RgbImage) -> RenderImage {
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
    fn a_still_loses_the_rows_the_clip_does_not_show() {
        // 1088 rows handed over, scaled to 1906 by 1080, of a 1920 by 1080 clip.
        let handed = RgbImage::new(1906, 1080);
        assert_eq!(
            shown_part(handed.clone(), Some((1920, 1080))).dimensions(),
            (1906, 1073)
        );
        // A picture of the clip's own shape, or a clip that does not say, is left whole.
        assert_eq!(
            shown_part(handed.clone(), Some((1906, 1080))).dimensions(),
            (1906, 1080)
        );
        assert_eq!(shown_part(handed, None).dimensions(), (1906, 1080));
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

    #[test]
    fn the_pictures_shown_are_made_first() {
        // Three places across six pictures: the three shown, then the rest.
        assert_eq!(order(6, 3), [0, 2, 4, 1, 3, 5]);
        // Every picture shown, or more places than pictures: plainly in order.
        assert_eq!(order(4, 4), [0, 1, 2, 3]);
        assert_eq!(order(2, 5), [0, 1]);
        // Nothing known of the strip yet.
        assert_eq!(order(3, 0), [0, 1, 2]);
        assert!(order(0, 4).is_empty());
    }

    /// Makes the pictures for a clip with no window open and prints the time each is
    /// for, never the picture, then how long they take to arrive on one thread and on
    /// several: `ECHO_TEST_CLIP` names the clip, `ECHO_TEST_SHOWN` how many fit
    /// across the bar (13 if not given).
    #[test]
    #[ignore = "needs a clip named by ECHO_TEST_CLIP"]
    fn a_real_clip_gives_pictures_along_its_length() {
        use futures::StreamExt;
        use std::time::Instant;

        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("a clip"));
        let shown = std::env::var("ECHO_TEST_SHOWN").map_or(13, |shown| shown.parse().unwrap());
        let length = echo_core::mp4::duration(&clip)
            .expect("a length")
            .as_secs_f64();
        let times = times(length);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        }
        {
            let stills = Stills::open(&clip, WITHIN).unwrap();
            for time in &times {
                let (at, picture) = stills.at(*time).unwrap();
                println!(
                    "asked {:.3} got {:.3}, {}x{}",
                    time.as_secs_f64(),
                    at.as_secs_f64(),
                    picture.width(),
                    picture.height(),
                );
            }
        }

        let order = order(times.len(), shown);
        let on_show: Vec<usize> = order.iter().copied().take(shown.min(times.len())).collect();
        for threads in [1, 2, 4, 8] {
            let (made, pictures) = futures::channel::mpsc::unbounded();
            let started = Instant::now();
            let _making = start_on(threads, clip.clone(), times.clone(), order.clone(), made);
            let arrived: Vec<(usize, Duration)> = futures::executor::block_on(
                pictures
                    .map(|(place, _)| (place, started.elapsed()))
                    .collect(),
            );
            let mut places: Vec<usize> = arrived.iter().map(|(place, _)| *place).collect();
            places.sort_unstable();
            assert_eq!(places, (0..times.len()).collect::<Vec<_>>(), "each once");
            let bar_full = arrived
                .iter()
                .filter(|(place, _)| on_show.contains(place))
                .map(|(_, at)| *at)
                .max();
            println!(
                "{threads} threads: first {} ms, the {} shown {} ms, all {} {} ms",
                arrived[0].1.as_millis(),
                on_show.len(),
                bar_full.unwrap_or_default().as_millis(),
                arrived.len(),
                arrived.last().unwrap().1.as_millis()
            );
        }
    }
}
