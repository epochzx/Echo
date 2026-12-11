//! The background process that runs while a game is open.

mod buffer;
mod capture;
mod clip;
mod com;
mod convert;
mod encoder;
mod gpu;
mod recorder;

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Duration;

use replay_core::config::Config;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};

use crate::recorder::{Recorder, SECOND};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (seconds, output) = match args.as_slice() {
        [flag, seconds, output] if flag == "--probe" => {
            (seconds.parse::<u64>()?, PathBuf::from(output))
        }
        _ => return Err("usage: replay-recorder --probe <seconds> <output.mp4>".into()),
    };

    let config = Config::load(&Config::path())?;
    com::enter_apartment();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };

    let recorder = Recorder::start(&config.capture)?;
    println!("recording {}", recorder.describe());
    std::thread::sleep(Duration::from_secs(seconds));

    let written = recorder.save(&output)?;
    let stats = recorder.stats();
    println!(
        "saved {} ({:.1} s, {} frames)",
        output.display(),
        written.duration as f64 / SECOND as f64,
        written.frames
    );
    println!(
        "submitted {} skipped {} failed {} encoded {} ({} MB)",
        stats.submitted.load(Ordering::Relaxed),
        stats.skipped.load(Ordering::Relaxed),
        stats.failed.load(Ordering::Relaxed),
        stats.encoded.load(Ordering::Relaxed),
        stats.bytes.load(Ordering::Relaxed) / 1_000_000,
    );
    recorder.stop();
    unsafe { MFShutdown()? };
    Ok(())
}
