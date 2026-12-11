//! The background process that runs while a game is open. It reads the settings and reports
//! them; capture is not built yet.

use std::process::ExitCode;

use replay_core::config::Config;
use replay_core::library::Library;

fn main() -> ExitCode {
    let path = Config::path();
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let library = Library::new(&config.library_dir);
    let capture = config.capture;

    println!("replay-recorder {}", env!("CARGO_PKG_VERSION"));
    println!(
        "settings  {} ({})",
        path.display(),
        if path.exists() {
            "found"
        } else {
            "not found, using defaults"
        }
    );
    println!("library   {}", library.root().display());
    println!(
        "capture   {} fps, {} Mbps {}, {} s clips",
        capture.fps, capture.bitrate_mbps, capture.codec, capture.clip_seconds
    );
    println!("capture is not built yet: nothing is recorded");
    ExitCode::SUCCESS
}
