use std::error::Error;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, RgbImage, imageops};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFMediaType, IMFSample, IMFSourceReader, MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION,
    MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromByteStream, MFMediaType_Video,
    MFSTARTUP_FULL, MFStartup, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::Interface;

use crate::{sharing, trim};

// max thumbnail bounds preserving aspect ratio
const WIDTH: u32 = 480;
const HEIGHT: u32 = 270;
const JPEG_QUALITY: u8 = 85;
// max reads before giving up on video sample
const PATIENCE: usize = 240;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub struct Job {
    pub clip: PathBuf,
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

pub struct Thumbnails {
    queue: Arc<Queue>,
}

impl Thumbnails {
    // lifo worker thread, exits when channel closes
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

// atomic write via partial file and rename
pub fn make(clip: &Path, picture: &Path) -> Result<(), Box<dyn Error>> {
    let (_, frame) = Stills::open(clip, (WIDTH, HEIGHT))?.read()?;
    let (width, height) = fit((frame.width(), frame.height()), (WIDTH, HEIGHT));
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

// aspect-preserving scale down, never upscales
fn fit(size: (u32, u32), within: (u32, u32)) -> (u32, u32) {
    let (width, height) = size;
    if width == 0 || height == 0 {
        return within;
    }
    let scale = f64::min(
        f64::from(within.0) / f64::from(width),
        f64::from(within.1) / f64::from(height),
    )
    .min(1.);
    (
        ((f64::from(width) * scale).round() as u32).max(1),
        ((f64::from(height) * scale).round() as u32).max(1),
    )
}

// requires com and media foundation initialized on calling thread
pub struct Stills {
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    stride: i32,
}

impl Stills {
    // lets reader scale to within, falls back to native size
    pub fn open(clip: &Path, within: (u32, u32)) -> Result<Self, Box<dyn Error>> {
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.ok_or("no attributes")?;
            // enable rgb conversion and scaling in reader
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            // flush decoded frame immediately after seek
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            // shared byte stream so file stays writable while open
            let reader: IMFSourceReader =
                MFCreateSourceReaderFromByteStream(&sharing::stream(clip)?, &attributes)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;

            let native = reader.GetNativeMediaType(VIDEO, 0)?;
            let native = shown_size(&native).map_or_else(|| size_of_frames(&native), Ok)?;
            if reader
                .SetCurrentMediaType(VIDEO, None, &pixels(Some(fit(native, within)))?)
                .is_err()
            {
                reader.SetCurrentMediaType(VIDEO, None, &pixels(None)?)?;
            }
            let kind = reader.GetCurrentMediaType(VIDEO)?;
            let (width, height) = size_of_frames(&kind)?;
            let stride = kind
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map_or(width as i32 * 4, |stride| stride as i32);
            Ok(Self {
                reader,
                width,
                height,
                stride,
            })
        }
    }

    pub fn read(&self) -> Result<(Duration, RgbImage), Box<dyn Error>> {
        for _ in 0..PATIENCE {
            let (mut flags, mut at) = (0, 0);
            let mut sample: Option<IMFSample> = None;
            unsafe {
                self.reader.ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut at),
                    Some(&mut sample),
                )?;
                if let Some(sample) = sample {
                    let picture = picture(&sample, self.width, self.height, self.stride)?;
                    return Ok((trim::time(at), picture));
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Err("the clip has no picture".into())
    }

    // seeks to nearest keyframe at or before time
    pub fn at(&self, time: Duration) -> Result<(Duration, RgbImage), Box<dyn Error>> {
        unsafe { trim::seek(&self.reader, trim::ticks(time))? };
        self.read()
    }
}

// bgra media type, optional target dimensions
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

// visible aperture excluding macroblock padding to prevent reader letterboxing
unsafe fn shown_size(kind: &IMFMediaType) -> Option<(u32, u32)> {
    // mf video area layout: offset x/y then width/height
    let mut area = [0u8; 16];
    unsafe {
        kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
            .ok()?;
    }
    let side = |at: usize| i32::from_le_bytes(area[at..at + 4].try_into().unwrap_or_default());
    let (width, height) = (side(8), side(12));
    (width > 0 && height > 0 && width <= 16_384 && height <= 16_384)
        .then_some((width as u32, height as u32))
}

unsafe fn size_of_frames(kind: &IMFMediaType) -> Result<(u32, u32), Box<dyn Error>> {
    let packed = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let (width, height) = ((packed >> 32) as u32, packed as u32);
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err("the clip's picture has no sensible size".into());
    }
    Ok((width, height))
}

// converts bgra sample to top-down rgb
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

        // prefer 2d buffer pitch, fall back to media type stride (negative = bottom-up)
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
        let within = (WIDTH, HEIGHT);
        assert_eq!(fit((2560, 1440), within), (480, 270));
        assert_eq!(fit((3440, 1440), within), (480, 201));
        assert_eq!(fit((1080, 1920), within), (152, 270));
        assert_eq!(fit((2560, 1440), (192, 108)), (192, 108));
    }

    #[test]
    fn a_small_clip_is_not_blown_up() {
        assert_eq!(fit((320, 180), (WIDTH, HEIGHT)), (320, 180));
        assert_eq!(fit((0, 0), (WIDTH, HEIGHT)), (WIDTH, HEIGHT));
    }

    #[test]
    #[ignore = "needs a clip named by ECHO_TEST_CLIP"]
    fn a_real_clip_gives_a_picture() {
        let clip = PathBuf::from(std::env::var_os("ECHO_TEST_CLIP").expect("a clip"));
        let picture = PathBuf::from(std::env::var_os("ECHO_TEST_PICTURE").expect("a place"));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
        }
        let started = std::time::Instant::now();
        make(&clip, &picture).unwrap();
        println!(
            "picture made in {} ms; the clip runs {:?}",
            started.elapsed().as_millis(),
            echo_core::mp4::duration(&clip)
        );
    }
}
