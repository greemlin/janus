//! The custom Janus visual theme.
//!
//! A warm dark theme built from the five-colour Janus palette: soft rounded
//! panels, clay for primary actions, lime for progress and new files, sand for
//! warnings, and generous spacing.

use egui::{Color32, Rounding, Stroke, Visuals};

// ---- Palette: DDD78D · DCBF85 · 8B635C · 60594D · 93A29B ----
pub const LIME: Color32 = Color32::from_rgb(0xDD, 0xD7, 0x8D); // highlights, new files
pub const SAND: Color32 = Color32::from_rgb(0xDC, 0xBF, 0x85); // warnings, overwrites
pub const CLAY: Color32 = Color32::from_rgb(0x8B, 0x63, 0x5C); // primary buttons
pub const STONE: Color32 = Color32::from_rgb(0x60, 0x59, 0x4D); // secondary buttons, lines
pub const SAGE: Color32 = Color32::from_rgb(0x93, 0xA2, 0x9B); // section labels, details

// Shades derived from the palette.
pub const ROSE: Color32 = Color32::from_rgb(0xD6, 0x9C, 0x92); // CLAY, light enough to read as text
pub const BG: Color32 = Color32::from_rgb(0x22, 0x1F, 0x1A);
pub const PANEL: Color32 = Color32::from_rgb(0x2D, 0x29, 0x23);
pub const PANEL_ALT: Color32 = Color32::from_rgb(0x3A, 0x35, 0x2D);
pub const HOVER: Color32 = Color32::from_rgb(0x4C, 0x46, 0x3C);
pub const TEXT: Color32 = Color32::from_rgb(0xF4, 0xF0, 0xE0);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0xB8, 0xB5, 0xA6);
pub const SEPARATOR: Color32 = Color32::from_rgb(0x4C, 0x46, 0x3C);

/// Apply the Janus theme to an egui context.
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    let mut visuals = Visuals::dark();
    visuals.dark_mode = true;
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(0x1C, 0x19, 0x15);
    visuals.faint_bg_color = PANEL_ALT;
    visuals.window_rounding = Rounding::same(12.0);
    visuals.window_stroke = Stroke::new(1.0f32, SEPARATOR);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0f32, TEXT_DIM);
    visuals.widgets.noninteractive.rounding = Rounding::same(8.0);

    visuals.widgets.inactive.bg_fill = PANEL_ALT;
    visuals.widgets.inactive.weak_bg_fill = PANEL_ALT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0f32, STONE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0f32, TEXT);
    visuals.widgets.inactive.rounding = Rounding::same(8.0);

    visuals.widgets.hovered.bg_fill = HOVER;
    visuals.widgets.hovered.weak_bg_fill = HOVER;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5f32, LIME);
    visuals.widgets.hovered.rounding = Rounding::same(8.0);

    visuals.widgets.active.bg_fill = STONE;
    visuals.widgets.active.weak_bg_fill = STONE;
    visuals.widgets.active.fg_stroke = Stroke::new(1.5f32, Color32::WHITE);
    visuals.widgets.active.rounding = Rounding::same(8.0);

    visuals.widgets.open.bg_fill = PANEL_ALT;
    visuals.widgets.open.weak_bg_fill = PANEL_ALT;
    visuals.widgets.open.fg_stroke = Stroke::new(1.0f32, TEXT);

    visuals.selection.bg_fill = STONE.gamma_multiply(0.55);
    visuals.selection.stroke = Stroke::new(1.0f32, LIME);
    visuals.hyperlink_color = LIME;
    visuals.warn_fg_color = SAND;
    visuals.error_fg_color = ROSE;

    ctx.set_visuals(visuals);

    // Spacing & typography.
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.window_margin = egui::Margin::same(14.0);
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    use egui::{FontFamily, FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::new(22.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
    ]
    .into();
    ctx.set_style(style);
}

/// Install the bundled DejaVu Sans font as a fallback so geometric glyphs
/// (arrows, diamonds, circles, bars) used across the UI always render crisply,
/// even where the platform default font lacks them.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "dejavu".to_owned(),
        egui::FontData::from_static(include_bytes!("../../../assets/fonts/DejaVuSans.ttf")),
    );
    // Append as a fallback after the default fonts for each family.
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push("dejavu".to_owned());
    }
    ctx.set_fonts(fonts);
}

/// Color used to represent a sync action kind in the preview.
pub fn action_color(kind: janus_core::model::ActionKind) -> Color32 {
    use janus_core::model::ActionKind::*;
    match kind {
        CopyNew => LIME,
        Overwrite => SAND,
        Delete | DeleteDir => ROSE,
        CreateDir => TEXT_DIM,
        Conflict => ROSE,
        Skip => TEXT_DIM,
    }
}
