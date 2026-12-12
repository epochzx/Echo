//! Small pictures of a clip along its length, for the trim bar. They are made on a few
//! threads of their own, one keyframe each, the ones the bar shows first, and kept in
//! memory: nothing of the clip is written anywhere.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use futures::channel::oneshot;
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

/// Starts making, on a thread of its own, the frame of `clip` a player stopped at `time`
/// shows, fitting inside `within`. It is sent on `made` with its own time; nothing is
/// sent if it cannot be made or the `Making` is dropped first, which lets go of the
/// clip's file.
pub fn frame(
    clip: PathBuf,
    time: Duration,
    within: (u32, u32),
    made: oneshot::Sender<(Duration, RenderImage)>,
) -> Making {
    let stop = Arc::new(AtomicBool::new(false));
    let given_up = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("frame".into())
        .spawn(move || {
            unsafe {
                // A game running beside the viewer goes first.
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
                    return;
                }
            }
            let frame =
                Stills::open(&clip, within).and_then(|stills| stills.exactly(time, &given_up));
            match frame {
                Ok((at, picture)) => {
                    let _ = made.send((at, drawable(&picture)));
                }
                Err(e) => eprintln!("no still of the clip: {e}"),
            }
            // The clip's file is let go of before this returns.
            unsafe {
                let _ = MFShutdown();
            }
        });
    if let Err(e) = spawned {
        eprintln!("no still of the clip: {e}");
    }
    Making(stop)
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

    /// The still made for a box over the player is the frame a player stopped at that
    /// time shows: the last frame starting at or before it, keyframe or not, read on a
    /// thread of its own. Times only, on a pattern of 60 frames a second with a keyframe
    /// each second: `cargo test -p echo-viewer the_still -- --ignored`.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn the_still_is_the_frame_a_stopped_player_shows() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let program = crate::compress::program().expect("ffmpeg");
        let folder = std::env::temp_dir().join("echo-still");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("pattern.mp4");
        let made = Command::new(&program)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("testsrc2=s=640x360:r=60:d=4")
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "60"])
            .args(["-pix_fmt", "yuv420p", "-f", "mp4"])
            .arg(&clip)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(made.success());

        // The last two: a clip played to its end stands at its length, or past its last
        // frame's start by a frame.
        for asked in [0., 0.5, 1., 1.009, 1.99, 2.5, 3.2, 3.99, 4.] {
            let (made, frame) = oneshot::channel();
            let making = frame_of(&clip, asked, made);
            let (at, picture) = futures::executor::block_on(frame).expect("a still");
            drop(making);
            let shown = (asked * 60.).floor().min(239.) / 60.;
            assert!(
                (at.as_secs_f64() - shown).abs() < 0.002,
                "asked {asked}: got the frame at {:.4}, not {shown:.4}",
                at.as_secs_f64()
            );
            let size = picture.size(0);
            assert!(size.width.0 <= 320 && size.height.0 <= 180, "{size:?}");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// How long the still under a box takes at the worst, on a 1440p H.265 pattern with a
    /// keyframe each second: the frame just before one, 59 read on. Prints the time:
    /// `cargo test -p echo-viewer how_long_a_still -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn how_long_a_still_takes() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;
        use std::time::Instant;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let program = crate::compress::program().expect("ffmpeg");
        let folder = std::env::temp_dir().join("echo-still-time");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let clip = folder.join("pattern.mp4");
        let made = Command::new(&program)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg("testsrc2=s=2560x1440:r=60:d=2")
            .args(["-c:v", "libx265", "-preset", "ultrafast", "-x265-params"])
            .args(["keyint=60:min-keyint=60:bframes=0:log-level=error"])
            .args(["-pix_fmt", "yuv420p", "-tag:v", "hvc1", "-f", "mp4"])
            .arg(&clip)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(made.success());
        for (asked, within) in [
            (0.99, (1280, 720)),
            (0.99, (2560, 1440)),
            (0.02, (1280, 720)),
        ] {
            let (made, still) = oneshot::channel();
            let started = Instant::now();
            let _making = frame(clip.clone(), Duration::from_secs_f64(asked), within, made);
            let (at, _) = futures::executor::block_on(still).expect("a still");
            println!(
                "asked {asked} within {within:?}: the frame at {:.3} in {} ms",
                at.as_secs_f64(),
                started.elapsed().as_millis()
            );
        }
        let _ = std::fs::remove_dir_all(&folder);
    }

    fn frame_of(
        clip: &std::path::Path,
        seconds: f64,
        made: oneshot::Sender<(Duration, RenderImage)>,
    ) -> Making {
        frame(
            clip.to_owned(),
            Duration::from_secs_f64(seconds),
            (320, 180),
            made,
        )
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
