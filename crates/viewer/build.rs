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

// copy key file to out dir without printing, cargo logs build script stdout
fn bake_key() {
    println!("cargo:rerun-if-env-changed=APPDATA");
    let key = std::env::var_os("APPDATA")
        .map(|home| PathBuf::from(home).join("Echo").join("steamgriddb.key"))
        .and_then(|file| {
            println!("cargo:rerun-if-changed={}", file.display());
            std::fs::read(file).ok()
        })
        .unwrap_or_default();
    let baked = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"))
        .join("steamgriddb.key");
    std::fs::write(baked, key).expect("the build's own folder can be written to");
}
