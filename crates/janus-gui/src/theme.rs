//! The custom Janus visual theme.
//!
//! A deep "midnight" dark theme built on the official Janus palette, tuned for a
//! calm, high-contrast, professional look: soft rounded panels, restrained
//! accents (coral for primary actions, aqua for success/throughput, amber for
//! warnings), generous spacing and crisp separators.

use egui::{Color32, Rounding, Stroke, Visuals};

// ---- Janus palette (from assets/manifest.json) ----
pub const BG: Color32 = Color32::from_rgb(0x0B, 0x08, 0x1A); // Deep Midnight
pub const CORAL: Color32 = Color32::from_rgb(0xFF, 0x4B, 0x72); // Electric Coral
pub const AMBER: Color32 = Color32::from_rgb(0xFF, 0x99, 0x00); // Solar Amber
pub const VIOLET: Color32 = Color32::from_rgb(0x7B, 0x2C, 0xBF); // Cyber Violet
pub const AQUA: Color32 = Color32::from_rgb(0x00, 0xF5, 0xD4); // Radiant Aqua

// Derived surface colors.
pub const PANEL: Color32 = Color32::from_rgb(0x12, 0x0E, 0x24);
pub const PANEL_ALT: Color32 = Color32::from_rgb(0x18, 0x13, 0x30);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xE6, 0xF2);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x9A, 0x95, 0xB5);
pub const SEPARATOR: Color32 = Color32::from_rgb(0x2A, 0x23, 0x45);

/// Apply the Janus theme to an egui context.
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    let mut visuals = Visuals::dark();
    visuals.dark_mode = true;
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(0x0D, 0x0A, 0x1E);
    visuals.faint_bg_color = PANEL_ALT;
    visuals.window_rounding = Rounding::same(12.0);
    visuals.window_stroke = Stroke::new(1.0f32, SEPARATOR);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0f32, TEXT_DIM);
    visuals.widgets.noninteractive.rounding = Rounding::same(8.0);

    visuals.widgets.inactive.bg_fill = PANEL_ALT;
    visuals.widgets.inactive.weak_bg_fill = PANEL_ALT;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0f32, TEXT);
    visuals.widgets.inactive.rounding = Rounding::same(8.0);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x24, 0x1C, 0x40);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x24, 0x1C, 0x40);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5f32, AQUA);
    visuals.widgets.hovered.rounding = Rounding::same(8.0);

    visuals.widgets.active.bg_fill = VIOLET;
    visuals.widgets.active.weak_bg_fill = VIOLET;
    visuals.widgets.active.fg_stroke = Stroke::new(1.5f32, Color32::WHITE);
    visuals.widgets.active.rounding = Rounding::same(8.0);

    visuals.selection.bg_fill = VIOLET.gamma_multiply(0.55);
    visuals.selection.stroke = Stroke::new(1.0f32, AQUA);
    visuals.hyperlink_color = AQUA;
    visuals.warn_fg_color = AMBER;
    visuals.error_fg_color = CORAL;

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
        CopyNew => AQUA,
        Overwrite => AMBER,
        Delete | DeleteDir => CORAL,
        CreateDir => TEXT_DIM,
        Conflict => CORAL,
        Skip => TEXT_DIM,
    }
}
