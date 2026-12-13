//! Puts the app's icon and its name ("Echo") into the recorder's program file, so Task
//! Manager shows it as it shows the viewer. It is the viewer's own compiled resource
//! (`crates/viewer/assets/icon.res`, see `docs/viewer.md`), so the two never differ and
//! nothing but the linker runs.

fn main() {
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("viewer")
        .join("assets")
        .join("icon.res");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins={}", icon.display());
}
