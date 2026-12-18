//! Windows: gives `turbodl-app.exe` its icon and version info (Explorer, the taskbar before the
//! window sets its own, Task Manager, the "Details" tab). Nowhere else this does anything. Only
//! that binary: the package's `turbodl.exe` (the command line) is not the app.
//!
//! `assets/turbodl.ico` is committed, not generated at build time: it was made once from
//! `apps/desktop/resources/icons/icon.png` (the Electron app's icon) as one multi-size file
//! (16, 24, 32, 48, 64, 128, 256), so the build needs no image crates. To change the icon,
//! regenerate that file from the PNG.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/turbodl.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/turbodl.ico")
        .set("ProductName", "TurboDL (Rust preview)")
        .set("FileDescription", "TurboDL (Rust preview)")
        // FileVersion and ProductVersion come from CARGO_PKG_VERSION; no CompanyName
        .set("InternalName", "turbodl-app")
        .set("OriginalFilename", "turbodl-app.exe");
    if let Err(err) = resource.compile_for("turbodl-app") {
        panic!("cannot embed the exe's icon and version info: {err}");
    }
}
