//! Puts the app's icon and its name ("Replay", what Task Manager shows) into the viewer's
//! program file, where Windows and the window both look for them. Both are compiled
//! already (`assets/icon.res`, see `docs/viewer.md`), so nothing but the linker runs.
//!
//! Also bakes the SteamGridDB key of whoever builds the viewer into it, so that the
//! program works for someone it is given to who has no key of their own.

use std::path::PathBuf;

fn main() {
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("icon.res");
    println!("cargo:rerun-if-changed=assets/icon.res");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins={}", icon.display());
    bake_key();
}

/// Copies the builder's key file (`%APPDATA%\Replay\steamgriddb.key`, where `art.rs` looks
/// for one when the program runs) into the build's own folder, where `art.rs` takes it in
/// with `include_bytes!`. No key file bakes in nothing, and the build still passes.
///
/// ⚠️ The key goes from file to file. It is never printed: what a build step prints is
/// kept by cargo and shown by `cargo build -vv`.
fn bake_key() {
    println!("cargo:rerun-if-env-changed=APPDATA");
    let key = std::env::var_os("APPDATA")
        .map(|home| PathBuf::from(home).join("Replay").join("steamgriddb.key"))
        .and_then(|file| {
            println!("cargo:rerun-if-changed={}", file.display());
            std::fs::read(file).ok()
        })
        .unwrap_or_default();
    let baked = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"))
        .join("steamgriddb.key");
    std::fs::write(baked, key).expect("the build's own folder can be written to");
}
