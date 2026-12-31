//! For Windows targets, embed the application icon and version details.

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
  </windowsSettings></application>
</assembly>"#;

fn main() {
    println!("cargo:rerun-if-changed=../../dist/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winres::WindowsResource::new();
    if !cfg!(windows) {
        res.set_toolkit_path("/usr/bin").set_ar_path("x86_64-w64-mingw32-ar").set_windres_path("x86_64-w64-mingw32-windres");
    }
    res.set_icon("../../dist/icon.ico").set("ProductName", "Janus").set("FileDescription", "Janus file sync")
        .set("CompanyName", "greemlin").set("LegalCopyright", "greemlin, MIT license")
        .set("OriginalFilename", "janus.exe").set("InternalName", "janus");
    res.set_manifest(MANIFEST);
    res.compile().expect("embed Windows resources");
    // The GNU linker drops a resource library nobody refers to, which leaves the
    // program without icon, version or manifest, so pass the object itself.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        println!("cargo:rustc-link-arg-bins={}/resource.o", std::env::var("OUT_DIR").unwrap());
    }
}
