//! Embed the Windows .exe icon (same scheme as crates/tui/build.rs — see its comments).
//! Gated on the TARGET via env `CARGO_CFG_TARGET_OS`: build scripts compile for the HOST.

const ICO_RELATIVE: &str = "../../docs/assets/icon/gpuviewer.ico";

fn main() {
    let ico = format!(
        "{}/{ICO_RELATIVE}",
        std::env::var("CARGO_MANIFEST_DIR").expect("cargo always sets CARGO_MANIFEST_DIR")
    );
    println!("cargo:rerun-if-changed={ico}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // A crates.io source tree has no docs/: build without the icon rather than fail.
        if std::path::Path::new(&ico).is_file() {
            embed_icon(&ico);
        } else {
            println!("cargo:warning=gpuviewer.ico not found; building without the .exe icon");
        }
    }
}

// `winresource` exists in the build graph only for Windows targets, and only a Windows
// host has rc.exe: a Linux→Windows cross-build skips the embed (crates/tui/build.rs).
#[cfg(windows)]
fn embed_icon(ico: &str) {
    winresource::WindowsResource::new()
        .set_icon(ico)
        .compile()
        .expect("winresource: failed to embed gpuviewer.ico");
}

#[cfg(not(windows))]
fn embed_icon(_ico: &str) {}
