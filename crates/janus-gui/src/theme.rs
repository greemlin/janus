//! The custom Janus visual theme.
//!
//! A navy theme built from the four-colour Janus palette: orange for primary
//! actions, blue for secondary ones, light grey for warnings.

use egui::{Color32, Rounding, Stroke, Visuals};

// ---- Palette: FE7743 · 273F4F · 447D9B · D7D7D7 ----
pub const ORANGE: Color32 = Color32::from_rgb(0xFE, 0x77, 0x43); // primary buttons, progress
pub const PANEL_ALT: Color32 = Color32::from_rgb(0x27, 0x3F, 0x4F); // controls, table stripes
pub const BLUE: Color32 = Color32::from_rgb(0x44, 0x7D, 0x9B); // secondary buttons, lines
pub const LIGHT: Color32 = Color32::from_rgb(0xD7, 0xD7, 0xD7); // warnings, overwrites

// Shades derived from the palette.
pub const SKY: Color32 = Color32::from_rgb(0x8C, 0xC4, 0xE0); // BLUE, light enough to read as text
pub const MIST: Color32 = Color32::from_rgb(0x9D, 0xB6, 0xC4); // section labels
pub const CORAL: Color32 = Color32::from_rgb(0xFF, 0xA0, 0x7C); // ORANGE for text: deletions
pub const BG: Color32 = Color32::from_rgb(0x14, 0x21, 0x2A); // window background
pub const PANEL: Color32 = Color32::from_rgb(0x1C, 0x2E, 0x3A); // panels
pub const HOVER: Color32 = Color32::from_rgb(0x34, 0x54, 0x6A); // hovered controls
pub const TEXT: Color32 = Color32::from_rgb(0xF2, 0xF4, 0xF5); // text
pub const TEXT_DIM: Color32 = Color32::from_rgb(0xB4, 0xC2, 0xCB); // secondary text
pub const SEPARATOR: Color32 = Color32::from_rgb(0x34, 0x54, 0x6A); // lines

/// Apply the Janus theme to an egui context.
pub fn apply(ctx: &egui::Context) {
    crate::fonts::install(ctx);
    // Without this, a computer set to light mode would mix in the light theme.
    ctx.set_theme(egui::Theme::Dark);
    let mut visuals = Visuals::dark();
    visuals.dark_mode = true;
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(0x10, 0x1B, 0x23);
    visuals.faint_bg_color = PANEL_ALT;
    visuals.window_rounding = Rounding::same(12.0);
    visuals.window_stroke = Stroke::new(1.0f32, SEPARATOR);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0f32, TEXT_DIM);
    visuals.widgets.noninteractive.rounding = Rounding::same(8.0);

    visuals.widgets.inactive.bg_fill = PANEL_ALT;
    visuals.widgets.inactive.weak_bg_fill = PANEL_ALT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0f32, BLUE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0f32, TEXT);
    visuals.widgets.inactive.rounding = Rounding::same(8.0);

    visuals.widgets.hovered.bg_fill = HOVER;
    visuals.widgets.hovered.weak_bg_fill = HOVER;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5f32, SKY);
    visuals.widgets.hovered.rounding = Rounding::same(8.0);

    visuals.widgets.active.bg_fill = BLUE;
    visuals.widgets.active.weak_bg_fill = BLUE;
    visuals.widgets.active.fg_stroke = Stroke::new(1.5f32, Color32::WHITE);
    visuals.widgets.active.rounding = Rounding::same(8.0);

    visuals.widgets.open.bg_fill = PANEL_ALT;
    visuals.widgets.open.weak_bg_fill = PANEL_ALT;
    visuals.widgets.open.fg_stroke = Stroke::new(1.0f32, TEXT);

    visuals.selection.bg_fill = BLUE.gamma_multiply(0.55);
    visuals.selection.stroke = Stroke::new(1.0f32, SKY);
    visuals.hyperlink_color = SKY;
    visuals.warn_fg_color = LIGHT;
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


/// Color used to represent a sync action kind in the preview.
pub fn action_color(kind: janus_core::model::ActionKind) -> Color32 {
    use janus_core::model::ActionKind::*;
    match kind {
        CopyNew => SKY,
        Overwrite => LIGHT,
        Delete | DeleteDir => CORAL,
        CreateDir => TEXT_DIM,
        Conflict => CORAL,
        Skip => TEXT_DIM,
    }
}
