//! Embeds assets/icon.ico as the exe icon (Explorer, taskbar, Alt+Tab).
//! Needs a resource compiler: windres (MinGW/WinLibs) on the gnu toolchain, rc.exe on msvc.
//! Without one the build still succeeds, just without the exe icon.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets").join("icon.ico");
    let rc = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app.rc");
    let ico = ico.display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("1 ICON \"{ico}\"\n")).unwrap();
    if let Err(e) = embed_resource::compile(&rc, embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=exe icon not embedded ({e}); install windres or use the MSVC toolchain");
    }
}
