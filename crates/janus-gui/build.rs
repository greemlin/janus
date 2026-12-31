//! Build script: on Windows, embed the Janus application icon into the binary.

fn main() {
    #[cfg(target_os = "windows")]
    {
        // The icon is produced by assets/scripts/build-icons.sh into dist/icon.ico.
        let ico = std::path::Path::new("../../dist/icon.ico");
        if ico.exists() {
            let mut res = winres::WindowsResource::new();
            res.set_icon("../../dist/icon.ico");
            let _ = res.compile();
        }
    }
}
