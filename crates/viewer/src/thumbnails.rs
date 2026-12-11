//! Makes the still picture shown for a clip: its first frame, decoded by Windows and saved
//! small as a JPEG in the `Thumbnails` folder beside the settings file. One thread does it,
//! one clip at a time, the clip asked for last going first because it is the one on screen.

use std::error::Error;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use futures::channel::mpsc::UnboundedSender;
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, RgbImage, imageops};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFSTARTUP_FULL, MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{HSTRING, Interface};

/// A thumbnail fits inside this, keeping the clip's shape.
const WIDTH: u32 = 480;
const HEIGHT: u32 = 270;
const JPEG_QUALITY: u8 = 85;
/// Samples read before giving up on a clip that never yields a picture.
const PATIENCE: usize = 240;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub struct Job {
    pub clip: PathBuf,
    /// Where the picture goes.
    pub picture: PathBuf,
}

pub struct Done {
    pub clip: PathBuf,
    pub picture: PathBuf,
    pub made: bool,
}

#[derive(Default)]
struct Queue {
    waiting: Mutex<Vec<Job>>,
    wake: Condvar,
}

/// The handle the gallery asks through.
pub struct Thumbnails {
    queue: Arc<Queue>,
}

impl Thumbnails {
    /// Starts the thread. Each finished job is reported on `done`; the thread ends when
    /// nobody is listening there any more.
    pub fn start(done: UnboundedSender<Done>) -> Self {
        let queue = Arc::new(Queue::default());
        let work = queue.clone();
        std::thread::Builder::new()
            .name("thumbnails".into())
            .spawn(move || run(&work, &done))
            .expect("spawning a thread");
        Self { queue }
    }

    pub fn ask(&self, job: Job) {
        self.queue.waiting.lock().unwrap().push(job);
        self.queue.wake.notify_one();
    }
}

fn run(queue: &Queue, done: &UnboundedSender<Done>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            return;
        }
    }
    loop {
        let job = {
            let mut waiting = queue.waiting.lock().unwrap();
            loop {
                match waiting.pop() {
                    Some(job) => break job,
                    None => waiting = queue.wake.wait(waiting).unwrap(),
                }
            }
        };
        let made = match make(&job.clip, &job.picture) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("no thumbnail for {}: {e}", job.clip.display());
                false
            }
        };
        let done = done.unbounded_send(Done {
            clip: job.clip,
            picture: job.picture,
            made,
        });
        if done.is_err() {
            return;
        }
    }
}

/// Writes the picture for one clip. The file appears whole or not at all.
pub fn make(clip: &Path, picture: &Path) -> Result<(), Box<dyn Error>> {
    let frame = first_frame(clip)?;
    let (width, height) = fit(frame.width(), frame.height());
    let small = if (width, height) == frame.dimensions() {
        frame
    } else {
        imageops::thumbnail(&frame, width, height)
    };

    if let Some(folder) = picture.parent() {
        fs::create_dir_all(folder)?;
    }
    let unfinished = picture.with_extension("jpg.partial");
    let mut file = BufWriter::new(File::create(&unfinished)?);
    JpegEncoder::new_with_quality(&mut file, JPEG_QUALITY).encode(
        small.as_raw(),
        width,
        height,
        ExtendedColorType::Rgb8,
    )?;
    file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    fs::rename(&unfinished, picture)?;
    Ok(())
}

/// The largest size inside the thumbnail's bounds with the same shape as the clip.
fn fit(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (WIDTH, HEIGHT);
    }
    let scale = f64::min(
        f64::from(WIDTH) / f64::from(width),
        f64::from(HEIGHT) / f64::from(height),
    )
    .min(1.);
    (
        ((f64::from(width) * scale).round() as u32).max(1),
        ((f64::from(height) * scale).round() as u32).max(1),
    )
}

/// Decodes the clip's first picture. A clip starts on a keyframe, so this is one frame's
/// work however long the clip is.
fn first_frame(clip: &Path) -> Result<RgbImage, Box<dyn Error>> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or("no attributes")?;
        // Lets the reader turn the decoder's output into plain pixels, and scale it.
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader: IMFSourceReader =
            MFCreateSourceReaderFromURL(&HSTRING::from(clip.as_os_str()), &attributes)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;

        let native = size_of_frames(&reader.GetNativeMediaType(VIDEO, 0)?)?;
        // Scaled by the reader if it will, by us afterwards if it will not.
        let wanted = fit(native.0, native.1);
        if reader
            .SetCurrentMediaType(VIDEO, None, &pixels(Some(wanted))?)
            .is_err()
        {
            reader.SetCurrentMediaType(VIDEO, None, &pixels(None)?)?;
        }
        let kind = reader.GetCurrentMediaType(VIDEO)?;
        let (width, height) = size_of_frames(&kind)?;
        let stride = kind
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map_or(width as i32 * 4, |stride| stride as i32);

        for _ in 0..PATIENCE {
            let mut flags = 0;
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if let Some(sample) = sample {
                return picture(&sample, width, height, stride);
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Err("the clip has no picture".into())
    }
}

/// Plain 32-bit pixels, blue first, at `size` if one is given.
unsafe fn pixels(size: Option<(u32, u32)>) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        if let Some((width, height)) = size {
            kind.SetUINT64(
                &MF_MT_FRAME_SIZE,
                u64::from(width) << 32 | u64::from(height),
            )?;
        }
        Ok(kind)
    }
}

unsafe fn size_of_frames(kind: &IMFMediaType) -> Result<(u32, u32), Box<dyn Error>> {
    let packed = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let (width, height) = ((packed >> 32) as u32, packed as u32);
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err("the clip's picture has no sensible size".into());
    }
    Ok((width, height))
}

/// Copies a decoded frame out as red, green, blue, top row first.
unsafe fn picture(
    sample: &IMFSample,
    width: u32,
    height: u32,
    stride: i32,
) -> Result<RgbImage, Box<dyn Error>> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (rows, row_bytes) = (height as usize, width as usize * 4);
        let mut out = Vec::with_capacity(width as usize * rows * 3);
        let mut copy = |first_row: *const u8, pitch: isize| {
            for row in 0..rows as isize {
                let row = std::slice::from_raw_parts(first_row.offset(row * pitch), row_bytes);
                for pixel in row.as_chunks::<4>().0 {
                    out.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
                }
            }
        };

        // The buffer says for itself which row is first and how far apart rows are, where
        // it can. Otherwise the media type's stride does; a negative one is bottom row first.
        if let Ok(planar) = buffer.cast::<IMF2DBuffer>() {
            let mut first_row = std::ptr::null_mut();
            let mut pitch = 0;
            planar.Lock2D(&mut first_row, &mut pitch)?;
            copy(first_row, pitch as isize);
            planar.Unlock2D()?;
        } else {
            let mut start = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let pitch = stride.unsigned_abs() as usize;
            if pitch < row_bytes || (length as usize) < pitch * (rows - 1) + row_bytes {
                buffer.Unlock()?;
                return Err("the decoded picture is smaller than it says".into());
            }
            if stride < 0 {
                copy(start.add(pitch * (rows - 1)), -(pitch as isize));
            } else {
                copy(start, pitch as isize);
            }
            buffer.Unlock()?;
        }
        RgbImage::from_raw(width, height, out).ok_or_else(|| "the picture did not fit".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thumbnail_keeps_the_clips_shape() {
        assert_eq!(fit(2560, 1440), (480, 270));
        assert_eq!(fit(3440, 1440), (480, 201));
        assert_eq!(fit(1080, 1920), (152, 270));
    }

    #[test]
    fn a_small_clip_is_not_blown_up() {
        assert_eq!(fit(320, 180), (320, 180));
        assert_eq!(fit(0, 0), (WIDTH, HEIGHT));
    }

    /// Makes the picture for a real clip with no window open, for checking by numbers:
    /// `REPLAY_TEST_CLIP` names the clip and `REPLAY_TEST_PICTURE` where the JPEG goes.
    /// The picture shows what the clip shows, so it is measured, not looked at.
    #[test]
    #[ignore = "needs a clip named by REPLAY_TEST_CLIP"]
    fn a_real_clip_gives_a_picture() {
        let clip = PathBuf::from(std::env::var_os("REPLAY_TEST_CLIP").expect("a clip"));
        let picture = PathBuf::from(std::env::var_os("REPLAY_TEST_PICTURE").expect("a place"));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        }
        let started = std::time::Instant::now();
        make(&clip, &picture).unwrap();
        println!(
            "picture made in {} ms; the clip runs {:?}",
            started.elapsed().as_millis(),
            replay_core::mp4::duration(&clip)
        );
    }
}
