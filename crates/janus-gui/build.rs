//! For Windows targets, embed the application icon and version details.

fn main() {
    println!("cargo:rerun-if-changed=../../dist/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winres::WindowsResource::new();
    if !cfg!(windows) {
        res.set_toolkit_path("/usr/bin").set_ar_path("x86_64-w64-mingw32-ar").set_windres_path("x86_64-w64-mingw32-windres");
    }
    res.set_icon("../../dist/icon.ico").set("ProductName", "Janus").set("FileDescription", "Janus file sync");
    res.compile().expect("embed Windows resources");
}
