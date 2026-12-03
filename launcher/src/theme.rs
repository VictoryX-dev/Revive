//! The launcher's look: the VictoryX mark's near-black, white and red, with the
//! in-game overlay's status colours (runtime/crates/victory-gpu/src/host/panel.rs)
//! for state: green ready, yellow working, orange attention, red error.

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke, TextStyle, Theme,
    Visuals, pos2, vec2,
};

const fn c([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

// Surfaces, darkest first.
pub const GRAPH_BG: Color32 = c([8, 8, 11]);
pub const BG: Color32 = c([13, 13, 17]);
pub const SURFACE: Color32 = c([21, 21, 27]);
pub const SURFACE_HI: Color32 = c([30, 30, 38]);
pub const BORDER: Color32 = c([44, 44, 54]);

// The mark.
pub const BRAND: Color32 = c([226, 18, 36]);
pub const BRAND_DIM: Color32 = c([96, 14, 22]);

// Text.
pub const WHITE: Color32 = c([242, 242, 246]);
pub const MUTED: Color32 = c([150, 152, 164]);
pub const FAINT: Color32 = c([98, 100, 112]);
/// Variable names and other identifiers: cool, so they part from the values.
pub const LABEL: Color32 = c([134, 176, 232]);

// State.
pub const GREEN: Color32 = c([120, 220, 92]);
pub const YELLOW: Color32 = c([245, 208, 66]);
pub const ORANGE: Color32 = c([246, 140, 60]);
pub const RED: Color32 = c([255, 96, 86]);

pub const BAR_FILL_LO: Color32 = c([88, 212, 232]);
pub const BAR_FILL_HI: Color32 = BRAND;

pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.extreme_bg_color = GRAPH_BG;
    v.faint_bg_color = SURFACE_HI;
    v.code_bg_color = GRAPH_BG;
    v.hyperlink_color = LABEL;
    v.warn_fg_color = YELLOW;
    v.error_fg_color = RED;
    v.selection.bg_fill = BRAND_DIM;
    v.selection.stroke = Stroke::new(1.0, WHITE);
    v.text_cursor.stroke = Stroke::new(2.0, BRAND);
    let r = CornerRadius::same(4);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, MUTED);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = SURFACE_HI;
    w.inactive.weak_bg_fill = SURFACE_HI;
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.inactive.fg_stroke = Stroke::new(1.0, WHITE);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = c([40, 40, 50]);
    w.hovered.weak_bg_fill = c([40, 40, 50]);
    w.hovered.bg_stroke = Stroke::new(1.0, BRAND);
    w.hovered.fg_stroke = Stroke::new(1.0, WHITE);
    w.hovered.corner_radius = r;
    w.active.bg_fill = BRAND_DIM;
    w.active.weak_bg_fill = BRAND_DIM;
    w.active.bg_stroke = Stroke::new(1.0, BRAND);
    w.active.fg_stroke = Stroke::new(1.0, WHITE);
    w.active.corner_radius = r;
    w.open.bg_fill = SURFACE_HI;
    w.open.weak_bg_fill = SURFACE_HI;
    w.open.bg_stroke = Stroke::new(1.0, BRAND);
    w.open.corner_radius = r;
    ctx.set_visuals_of(Theme::Dark, v);
    // Hack right after Ubuntu-Light in the text family: Ubuntu-Light has no arrows or geometric
    // shapes (the launch button's play sign, the folding arrows, dots), and Hack's are plainer
    // than the emoji fonts' further down the chain.
    let mut fonts = egui::FontDefinitions::default();
    if let Some(p) = fonts.families.get_mut(&FontFamily::Proportional)
        && !p.iter().any(|f| f == "Hack")
    {
        p.insert(1.min(p.len()), "Hack".to_owned());
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.text_styles
            .insert(TextStyle::Heading, FontId::new(15.0, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Button, FontId::new(13.5, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace));
        s.text_styles
            .insert(TextStyle::Small, FontId::new(11.5, FontFamily::Proportional));
        s.spacing.item_spacing = egui::vec2(8.0, 5.0);
        s.spacing.button_padding = egui::vec2(9.0, 4.0);
        s.spacing.interact_size.y = 22.0;
    });
}

/// A small uppercase heading with the brand's red tick before it.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(3.0, 14.0), Sense::hover());
        ui.painter().rect_filled(rect, 1.0, BRAND);
        ui.label(RichText::new(text.to_uppercase()).size(12.5).strong().color(WHITE));
    });
    ui.add_space(2.0);
}

/// A raised card around a block of related controls.
pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(6)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(8.0);
}

// ---------------------------------------------------------------------------
// The VictoryX mark, as polygons in the logo's own 0..800 x 0..394 space.

/// Each piece: its corners and whether it is the red half.
const MARK: [(&[[f32; 2]], bool); 6] = [
    // V, left arm.
    (&[[0.0, 0.0], [120.0, 0.0], [283.0, 394.0], [213.0, 394.0]], false),
    // V, right arm.
    (&[[378.0, 0.0], [476.0, 0.0], [283.0, 394.0], [213.0, 394.0]], false),
    // X, top-left to bottom-right: white above the crossing, red below.
    (&[[358.0, 0.0], [476.0, 0.0], [634.0, 197.0], [516.0, 197.0]], false),
    (&[[516.0, 197.0], [634.0, 197.0], [793.0, 394.0], [675.0, 394.0]], true),
    // X, top-right to bottom-left: red above the crossing, white below.
    (&[[678.0, 0.0], [798.0, 0.0], [637.0, 197.0], [517.0, 197.0]], true),
    (&[[517.0, 197.0], [637.0, 197.0], [473.0, 394.0], [353.0, 394.0]], false),
];
const MARK_W: f32 = 800.0;
const MARK_H: f32 = 394.0;

/// The mark's pieces fitted into `rect` (keeping its proportions, centred).
fn mark_polygons(rect: Rect) -> impl Iterator<Item = (Vec<Pos2>, bool)> {
    let s = (rect.width() / MARK_W).min(rect.height() / MARK_H);
    let origin = rect.center() - vec2(MARK_W * s, MARK_H * s) * 0.5;
    MARK.iter()
        .map(move |(pts, red)| (pts.iter().map(|[x, y]| origin + vec2(x * s, y * s)).collect(), *red))
}

/// Paints the mark into `rect`.
pub fn paint_mark(painter: &egui::Painter, rect: Rect) {
    for (pts, red) in mark_polygons(rect) {
        painter.add(Shape::convex_polygon(
            pts,
            if red { BRAND } else { WHITE },
            Stroke::NONE,
        ));
    }
}

/// The mark on the near-black ground as a window icon (4x4 supersampled).
pub fn window_icon(size: u32) -> egui::IconData {
    let n = size as usize;
    let inset = size as f32 * 0.08;
    let rect = Rect::from_min_max(pos2(inset, inset), pos2(size as f32 - inset, size as f32 - inset));
    let polys: Vec<(Vec<Pos2>, bool)> = mark_polygons(rect).collect();
    let inside = |p: Pos2, poly: &[Pos2]| {
        // Convex, clockwise or not: the point is on the same side of every edge.
        let mut sign = 0.0f32;
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
            if cross != 0.0 {
                if sign == 0.0 {
                    sign = cross.signum();
                } else if cross.signum() != sign {
                    return false;
                }
            }
        }
        true
    };
    let mut rgba = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        for x in 0..n {
            let mut acc = [0.0f32; 3];
            for sy in 0..4 {
                for sx in 0..4 {
                    let p = pos2(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0);
                    let col = polys
                        .iter()
                        .rev()
                        .find(|(poly, _)| inside(p, poly))
                        .map_or(GRAPH_BG, |(_, red)| if *red { BRAND } else { WHITE });
                    acc[0] += f32::from(col.r());
                    acc[1] += f32::from(col.g());
                    acc[2] += f32::from(col.b());
                }
            }
            rgba.extend(acc.map(|v| (v / 16.0).round() as u8));
            rgba.push(255);
        }
    }
    egui::IconData {
        rgba,
        width: size,
        height: size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character the launcher's sources can put on screen has a glyph in the fonts the
    /// window loads, in both families: no empty boxes. Non-ASCII in any source file counts,
    /// comments included, since profile notes, warnings and reasons are shown as written.
    #[test]
    fn every_character_shown_has_a_glyph() {
        const SOURCES: [(&str, &str); 11] = [
            ("addon.rs", include_str!("addon.rs")),
            ("app.rs", include_str!("app.rs")),
            ("extra.rs", include_str!("extra.rs")),
            ("hw.rs", include_str!("hw.rs")),
            ("main.rs", include_str!("main.rs")),
            ("prebuild.rs", include_str!("prebuild.rs")),
            ("process.rs", include_str!("process.rs")),
            ("profile.rs", include_str!("profile.rs")),
            ("session.rs", include_str!("session.rs")),
            ("settings.rs", include_str!("settings.rs")),
            ("theme.rs", include_str!("theme.rs")),
        ];
        let ctx = egui::Context::default();
        apply(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let mut missing = std::collections::BTreeSet::new();
        ctx.fonts_mut(|f| {
            for (file, src) in SOURCES {
                for c in src.chars().filter(|c| !c.is_ascii()) {
                    for family in [FontFamily::Proportional, FontFamily::Monospace] {
                        if !f.has_glyph(&FontId::new(13.0, family.clone()), c) {
                            missing.insert(format!("{c} U+{:04X} ({family:?}, {file})", c as u32));
                        }
                    }
                }
            }
        });
        assert!(
            missing.is_empty(),
            "no glyph for:
{}",
            missing.into_iter().collect::<Vec<_>>().join(
                "
"
            )
        );
    }

    #[test]
    fn icon_has_ground_white_and_red() {
        let icon = window_icon(64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        let px = |x: usize, y: usize| {
            let i = (y * 64 + x) * 4;
            [icon.rgba[i], icon.rgba[i + 1], icon.rgba[i + 2]]
        };
        // Corner: ground. Inside the V's left arm: white. Bottom of the X's right leg: red.
        assert_eq!(px(0, 0), [8, 8, 11]);
        let white = (0..64)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .any(|(x, y)| px(x, y) == [242, 242, 246]);
        let red = (0..64)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .any(|(x, y)| px(x, y) == [226, 18, 36]);
        assert!(white && red);
    }
}
