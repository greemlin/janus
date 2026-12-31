//! Text in every language. The two bundled fonts cover Latin, Greek, Cyrillic,
//! Vietnamese, Arabic and Hebrew. Anything else (Chinese, Japanese, Korean,
//! Thai, Hindi...) is taken from the system's fonts the first time a name needs
//! it, so startup stays fast and memory small for everyone else.

use egui::{FontData, FontDefinitions, FontFamily};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;

struct State {
    defs: FontDefinitions,
    seen: HashSet<char>,
}

static STATE: parking_lot::Mutex<Option<State>> = parking_lot::Mutex::new(None);

pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    add(&mut defs, "dejavu", FontData::from_static(include_bytes!("../../../assets/fonts/DejaVuSans.ttf")));
    ctx.set_fonts(defs.clone());
    *STATE.lock() = Some(State { defs, seen: HashSet::new() });
}

fn add(defs: &mut FontDefinitions, name: &str, data: FontData) {
    defs.font_data.insert(name.to_owned(), data);
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        defs.families.entry(family).or_default().push(name.to_owned());
    }
}

fn has(data: &[u8], index: u32, c: char) -> bool {
    ttf_parser::Face::parse(data, index).is_ok_and(|f| f.glyph_index(c).is_some())
}

/// Load whatever fonts `texts` still need. Runs on a background thread.
pub fn ensure<'a>(ctx: &egui::Context, texts: impl Iterator<Item = &'a str>) {
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return };
    // Everything below U+0500 is Latin, Greek or Cyrillic, which is bundled.
    let new: Vec<char> = texts.flat_map(str::chars).filter(|c| *c as u32 >= 0x500 && st.seen.insert(*c)).collect();
    let mut changed = false;
    // Characters no installed font has: do not search the disk for each one.
    let mut hopeless = HashSet::new();
    for c in new {
        if st.defs.font_data.values().any(|f| has(&f.font, f.index, c)) || hopeless.contains(&(c as u32 >> 7)) { continue; }
        match find(c) {
            Some((path, index, data)) => {
                // Kept for the life of the program; at most one copy per font.
                let data: &'static [u8] = Box::leak(data.into_boxed_slice());
                let mut fd = FontData::from_static(data);
                fd.index = index;
                add(&mut st.defs, &format!("{}#{index}", path.display()), fd);
                changed = true;
            }
            None => { hopeless.insert(c as u32 >> 7); }
        }
    }
    if changed {
        ctx.set_fonts(st.defs.clone());
        ctx.request_repaint();
    }
}

fn find(c: char) -> Option<(PathBuf, u32, Vec<u8>)> {
    candidates(c).into_iter().find_map(|(p, i)| {
        let data = std::fs::read(&p).ok()?;
        has(&data, i, c).then_some((p, i, data))
    })
}

#[cfg(windows)]
fn candidates(_: char) -> Vec<(PathBuf, u32)> {
    let dir = PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
    ["segoeui.ttf", "msyh.ttc", "YuGothM.ttc", "malgun.ttf", "LeelawUI.ttf", "Nirmala.ttc", "Nirmala.ttf", "msjh.ttc", "simsun.ttc", "ebrima.ttf",
     "gadugi.ttf", "mmrtext.ttf", "himalaya.ttf", "seguisym.ttf", "seguiemj.ttf", "msgothic.ttc", "simsunb.ttf"].iter().map(|f| (dir.join(f), 0)).collect()
}

#[cfg(target_os = "macos")]
fn candidates(_: char) -> Vec<(PathBuf, u32)> {
    ["/System/Library/Fonts/Hiragino Sans GB.ttc", "/System/Library/Fonts/AppleSDGothicNeo.ttc", "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
     "/Library/Fonts/Arial Unicode.ttf", "/System/Library/Fonts/PingFang.ttc", "/System/Library/Fonts/STHeiti Light.ttc", "/System/Library/Fonts/Apple Symbols.ttf"]
        .iter().map(|f| (PathBuf::from(f), 0)).collect()
}

/// Ask fontconfig which font has this character.
#[cfg(not(any(windows, target_os = "macos")))]
fn candidates(c: char) -> Vec<(PathBuf, u32)> {
    std::process::Command::new("fc-match").args(["-f", "%{index}\t%{file}", &format!(":charset={:x}:scalable=true", c as u32)]).output().ok()
        .and_then(|o| {
            let s = String::from_utf8(o.stdout).ok()?;
            let (i, f) = s.split_once('\t')?;
            Some((PathBuf::from(f), i.parse::<u32>().ok()? & 0xFFFF))
        }).into_iter().collect()
}

/// The toolkit draws strictly left to right, so Arabic letters are joined and
/// right-to-left runs reversed before drawing. For display only.
pub fn display(s: &str) -> Cow<'_, str> {
    let rtl = |c: char| matches!(c as u32, 0x590..=0x8FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF);
    if !s.chars().any(rtl) { return Cow::Borrowed(s); }
    let joined = ar_reshaper::ArabicReshaper::default().reshape(s);
    let info = unicode_bidi::BidiInfo::new(&joined, Some(unicode_bidi::Level::ltr()));
    Cow::Owned(info.paragraphs.iter().map(|p| info.reorder_line(p, p.range.clone())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_to_left_names() {
        assert_eq!(display("Größe/Αρχείο.txt"), "Größe/Αρχείο.txt");
        assert_eq!(display("docs/שלום.pdf"), "docs/םולש.pdf");
        assert_ne!(display("docs/ملف.pdf"), "docs/ملف.pdf");
        assert!(display("docs/ملف.pdf").starts_with("docs/") && display("docs/ملف.pdf").ends_with(".pdf"));
    }

    #[test]
    fn bundled_fonts_cover_european_names() {
        let mut defs = FontDefinitions::default();
        add(&mut defs, "dejavu", FontData::from_static(include_bytes!("../../../assets/fonts/DejaVuSans.ttf")));
        let missing: Vec<char> = "ΑΒΓΔάέήίόύώϊΐςἀᾳῷ ÄÖÜäöüßẞ éèêçñåøæœ łŻęśžčřůőű ğİışţ Жщїґў ấềộữ ا ب ש → ▸ ▫ — ›".chars()
            .filter(|c| !defs.font_data.values().any(|f| has(&f.font, f.index, *c))).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
