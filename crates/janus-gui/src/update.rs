//! Self-update from GitHub Releases: check, download over HTTPS, verify the
//! published SHA-256, swap the program in place and restart.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

const API: &str = "https://api.github.com/repos/greemlin/janus/releases/latest";
const DOWNLOAD: &str = "https://github.com/greemlin/janus/releases/download";

fn asset() -> &'static str {
    if cfg!(windows) { "janus-windows-x64.exe" } else if cfg!(target_os = "macos") { "Janus-macos-arm64.zip" } else { "janus-linux-x64" }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(60)).user_agent("janus-updater").build()
}

/// Newer version available for this platform, if any.
pub fn check() -> Result<Option<String>, String> {
    let body = agent().get(API).call().map_err(|e| format!("update check failed: {e}"))?.into_string().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
    let ready = v["assets"].as_array().is_some_and(|a| {
        let has = |n: &str| a.iter().any(|x| x["name"] == n);
        has(asset()) && has(&format!("{}.sha256", asset()))
    });
    let new = semver::Version::parse(&tag).map_err(|e| e.to_string())?;
    let cur = semver::Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
    Ok((ready && new > cur).then_some(tag))
}

/// Download, verify and install `version`. The app must restart afterwards.
pub fn install(version: &str) -> Result<(), String> {
    let url = format!("{DOWNLOAD}/v{version}/{}", asset());
    let get = |u: &str, max: u64| -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        agent().get(u).call().map_err(|e| format!("download failed: {e}"))?.into_reader().take(max).read_to_end(&mut out).map_err(|e| e.to_string())?;
        Ok(out)
    };
    let sum = String::from_utf8_lossy(&get(&format!("{url}.sha256"), 1024)?).split_whitespace().next().unwrap_or("").to_lowercase();
    let data = get(&url, 500 << 20)?;
    let got: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if sum != got {
        return Err("the download is damaged (checksum mismatch); nothing was changed".into());
    }
    let hint = |e: std::io::Error| format!("cannot replace the program ({e}). Download the new version from the releases page instead.");
    let tmp: PathBuf = std::env::temp_dir().join(format!("janus-update-{}", std::process::id()));
    std::fs::write(&tmp, &data).map_err(hint)?;
    let r = swap(&tmp).map_err(hint);
    let _ = std::fs::remove_file(&tmp);
    r
}

#[cfg(not(target_os = "macos"))]
fn swap(new: &std::path::Path) -> std::io::Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let dir = exe.parent().ok_or_else(|| std::io::Error::other("no parent folder"))?;
    // Copy next to the program first, so the swap itself is only a rename.
    let staged = dir.join(".janus-new");
    let r = (|| {
        std::fs::copy(new, &staged)?;
        std::fs::File::options().write(true).open(&staged)?.sync_all()?;
        std::fs::set_permissions(&staged, std::fs::metadata(&exe)?.permissions())?;
        // Windows lets a running program be renamed, but not overwritten.
        #[cfg(windows)]
        {
            let old = dir.join(OLD);
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&exe, &old)?;
            if let Err(e) = std::fs::rename(&staged, &exe) {
                std::fs::rename(&old, &exe)?;
                return Err(e);
            }
            Ok(())
        }
        #[cfg(not(windows))]
        std::fs::rename(&staged, &exe)
    })();
    if r.is_err() { let _ = std::fs::remove_file(&staged); }
    r
}

#[cfg(windows)]
const OLD: &str = "janus.old.exe";

/// Windows: remove the previous version left behind by an update.
#[cfg(windows)]
pub fn cleanup() {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(5)); // it may still be closing
        if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
            let _ = std::fs::remove_file(d.join(OLD));
        }
    });
}

/// macOS: replace the whole .app so its signature stays consistent.
#[cfg(target_os = "macos")]
fn swap(zip: &std::path::Path) -> std::io::Result<()> {
    use std::io::Error;
    let exe = std::env::current_exe()?;
    let app = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).ok_or_else(|| Error::other("not running from Janus.app"))?.to_path_buf();
    let parent = app.parent().ok_or_else(|| Error::other("no parent folder"))?;
    let (stage, old) = (parent.join(".janus-update"), parent.join(".janus-old.app"));
    let _ = std::fs::remove_dir_all(&stage);
    let _ = std::fs::remove_dir_all(&old);
    std::fs::create_dir(&stage)?;
    let ok = std::process::Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(zip).arg(&stage).status()?.success();
    let new = stage.join("Janus.app");
    if !ok || !new.exists() {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(Error::other("cannot unpack the update"));
    }
    std::fs::rename(&app, &old)?;
    if let Err(e) = std::fs::rename(&new, &app) {
        std::fs::rename(&old, &app)?;
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&old);
    let _ = std::fs::remove_dir_all(&stage);
    Ok(())
}

pub fn restart(exe: &std::path::Path) -> ! {
    let _ = std::process::Command::new(exe).spawn();
    std::process::exit(0)
}
