//! Puts the app's icon into the viewer's program file, where Windows and the window both
//! look for it. The icon is compiled already (`assets/icon.res`, see `docs/viewer.md`), so
//! nothing but the linker runs.

fn main() {
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("icon.res");
    println!("cargo:rerun-if-changed=assets/icon.res");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins={}", icon.display());
}
