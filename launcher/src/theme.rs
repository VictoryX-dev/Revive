//! The launcher's look: the in-game settings menu's (F10; its painting is in
//! runtime/crates/vx-hle/src/settings/look.rs). A near-black ground with a faint red glow at
//! the top right, white text, the mark's red for accents and what is on, condensed capitals
//! (Bahnschrift SemiBold Condensed) for the title, tabs, headings and buttons over Verdana, the
//! row under the pointer a light grey gradient with dark letters. No blue. State keeps the
//! in-game overlay's colours: green ready, yellow working, orange attention, red error.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Mesh, Pos2, Rect, Response, RichText, Sense, Shape,
    Stroke, TextStyle, Theme, Vec2, Visuals, epaint::text::VariationCoords, pos2, text::LayoutJob, vec2,
};

const fn c([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

// The ground: the menu's gradient, by its corners.
pub const GROUND_TL: Color32 = c([24, 24, 31]);
pub const GROUND_TR: Color32 = c([52, 18, 24]);
pub const GROUND_BL: Color32 = c([13, 13, 17]);
pub const GROUND_BR: Color32 = c([13, 13, 17]);

// Solid grounds: the icon's and, under the gradient, the window's.
pub const GRAPH_BG: Color32 = c([8, 8, 11]);
pub const BG: Color32 = c([13, 13, 17]);

// The mark.
pub const BRAND: Color32 = c([226, 18, 36]);
pub const BRAND_DIM: Color32 = c([96, 14, 22]);

// Text.
pub const WHITE: Color32 = c([242, 242, 246]);
/// The far end of the picked row's gradient (it starts at white).
pub const LILAC: Color32 = c([168, 170, 182]);
/// Letters on white or the light gradient.
pub const INK: Color32 = c([13, 13, 17]);
pub const MUTED: Color32 = c([150, 152, 164]);
pub const FAINT: Color32 = c([98, 100, 112]);
/// Variable names and other identifiers: light grey, so they part from the white values.
pub const LABEL: Color32 = LILAC;

// State.
pub const GREEN: Color32 = c([120, 220, 92]);
pub const YELLOW: Color32 = c([245, 208, 66]);
pub const ORANGE: Color32 = c([246, 140, 60]);
pub const RED: Color32 = c([255, 96, 86]);

/// A bar still counting (no size yet): grey; filling: the red.
pub const BAR_FILL_LO: Color32 = LILAC;
pub const BAR_FILL_HI: Color32 = BRAND;

/// White laid over the ground, `a` of 255: the menu's see-through tabs, lines and panels.
pub fn veil(a: u8) -> Color32 {
    Color32::from_white_alpha(a)
}

/// Black laid over the ground: fields and logs.
pub fn shade(a: u8) -> Color32 {
    Color32::from_black_alpha(a)
}

/// The condensed face: the title, tabs, headings, buttons and key hints.
pub fn condensed() -> FontFamily {
    FontFamily::Name("condensed".into())
}

pub fn cond(size: f32) -> FontId {
    FontId::new(size, condensed())
}

/// One of Windows' own fonts, read at run time (VictoryX ships none of them). None in the
/// tests, which check the bundled fonts every PC has (they stay behind as the fallbacks).
fn system_font(file: &str) -> Option<Vec<u8>> {
    if cfg!(test) {
        return None;
    }
    let windows = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    std::fs::read(windows.join("Fonts").join(file))
        .ok()
        .filter(|b| b.len() > 1024)
}

/// The bundled fonts, with the menu's faces in front when Windows has them: Verdana for the
/// text, Bahnschrift SemiBold Condensed (the variable Bahnschrift at weight 600, width 75) for
/// the "condensed" family. Without them both families are the bundled text fonts.
fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    // Hack right after Ubuntu-Light in the text family: Ubuntu-Light has no arrows or geometric
    // shapes (the launch button's play sign, the folding arrows, dots), and Hack's are plainer
    // than the emoji fonts' further down the chain.
    if let Some(p) = fonts.families.get_mut(&FontFamily::Proportional)
        && !p.iter().any(|f| f == "Hack")
    {
        p.insert(1.min(p.len()), "Hack".to_owned());
    }
    let mut cond_chain = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if let Some(bytes) = system_font("bahnschrift.ttf") {
        // Set a little lower: its capitals (all it shows) sit high in its line.
        let tweak = egui::FontTweak {
            coords: VariationCoords::new([(b"wght", 600.0), (b"wdth", 75.0)]),
            y_offset_factor: 0.07,
            ..Default::default()
        };
        fonts
            .font_data
            .insert("Bahnschrift".into(), Arc::new(egui::FontData::from_owned(bytes).tweak(tweak)));
        cond_chain.insert(0, "Bahnschrift".into());
    }
    fonts.families.insert(condensed(), cond_chain);
    if let Some(bytes) = system_font("verdana.ttf") {
        fonts
            .font_data
            .insert("Verdana".into(), Arc::new(egui::FontData::from_owned(bytes)));
        if let Some(p) = fonts.families.get_mut(&FontFamily::Proportional) {
            p.insert(0, "Verdana".into());
        }
    }
    fonts
}

pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = c([19, 19, 24]);
    v.window_stroke = Stroke::new(1.0, veil(34));
    v.window_corner_radius = CornerRadius::ZERO;
    v.menu_corner_radius = CornerRadius::ZERO;
    v.extreme_bg_color = shade(120);
    v.text_edit_bg_color = Some(shade(110));
    v.faint_bg_color = veil(6);
    v.code_bg_color = GRAPH_BG;
    v.hyperlink_color = WHITE;
    v.warn_fg_color = YELLOW;
    v.error_fg_color = RED;
    v.selection.bg_fill = BRAND_DIM;
    v.selection.stroke = Stroke::new(1.0, WHITE);
    v.text_cursor.stroke = Stroke::new(2.0, BRAND);
    let r = CornerRadius::ZERO;
    let w = &mut v.widgets;
    // Labels, separators, frames.
    w.noninteractive.bg_fill = veil(8);
    w.noninteractive.weak_bg_fill = veil(8);
    w.noninteractive.bg_stroke = Stroke::new(1.0, veil(30));
    w.noninteractive.fg_stroke = Stroke::new(1.0, c([206, 207, 216]));
    w.noninteractive.corner_radius = r;
    // Buttons at rest: outlined, see-through.
    w.inactive.bg_fill = veil(16);
    w.inactive.weak_bg_fill = veil(8);
    w.inactive.bg_stroke = Stroke::new(1.0, veil(56));
    w.inactive.fg_stroke = Stroke::new(1.0, WHITE);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = veil(40);
    w.hovered.weak_bg_fill = veil(26);
    w.hovered.bg_stroke = Stroke::new(1.0, WHITE);
    w.hovered.fg_stroke = Stroke::new(1.0, WHITE);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.bg_fill = BRAND_DIM;
    w.active.weak_bg_fill = BRAND_DIM;
    w.active.bg_stroke = Stroke::new(1.0, BRAND);
    w.active.fg_stroke = Stroke::new(1.0, WHITE);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = veil(26);
    w.open.weak_bg_fill = veil(26);
    w.open.bg_stroke = Stroke::new(1.0, WHITE);
    w.open.fg_stroke = Stroke::new(1.0, WHITE);
    w.open.corner_radius = r;
    ctx.set_visuals_of(Theme::Dark, v);
    ctx.set_fonts(font_definitions());
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.text_styles.insert(TextStyle::Heading, cond(22.0));
        s.text_styles
            .insert(TextStyle::Body, FontId::new(12.5, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Button, FontId::new(12.5, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace));
        s.text_styles
            .insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 3.0);
        s.spacing.interact_size.y = 24.0;
        s.spacing.window_margin = Margin::same(18);
    });
}

/// Mixes two colours, `t` of the way from `a` to `b`.
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_premultiplied(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()), m(a.a(), b.a()))
}

/// The menu's ground over the whole window: its corners' colours blended across, the red glow
/// at the top right.
pub fn paint_ground(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    let (nx, ny) = (32u32, 24u32);
    let mut mesh = Mesh::default();
    for j in 0..=ny {
        let t = j as f32 / ny as f32;
        let (l, r) = (mix(GROUND_TL, GROUND_BL, t), mix(GROUND_TR, GROUND_BR, t));
        for i in 0..=nx {
            let u = i as f32 / nx as f32;
            mesh.colored_vertex(rect.lerp_inside(vec2(u, t)), mix(l, r, u));
        }
    }
    for j in 0..ny {
        for i in 0..nx {
            let a = j * (nx + 1) + i;
            let b = a + nx + 1;
            mesh.add_triangle(a, a + 1, b);
            mesh.add_triangle(a + 1, b + 1, b);
        }
    }
    ctx.layer_painter(egui::LayerId::background()).add(Shape::mesh(mesh));
}

/// A rectangle shaded from `left` to `right` (the picked row's white to light grey).
pub fn gradient(painter: &egui::Painter, rect: Rect, left: Color32, right: Color32) {
    painter.add(gradient_shape(rect, left, right));
}

pub fn gradient_shape(rect: Rect, left: Color32, right: Color32) -> Shape {
    let mut m = Mesh::default();
    m.colored_vertex(rect.left_top(), left);
    m.colored_vertex(rect.right_top(), right);
    m.colored_vertex(rect.left_bottom(), left);
    m.colored_vertex(rect.right_bottom(), right);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    Shape::mesh(m)
}

/// The row under the pointer, as the menu's picked row: the light grey gradient.
pub fn paint_picked(painter: &egui::Painter, rect: Rect) {
    gradient(painter, rect, WHITE, LILAC);
}

pub fn picked_shape(rect: Rect) -> Shape {
    gradient_shape(rect, WHITE, LILAC)
}

/// A heading as the menu's: condensed capitals in white.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(1.0);
    ui.label(RichText::new(text.to_uppercase()).font(cond(21.0)).color(WHITE));
    ui.add_space(1.0);
}

/// A panel around a block of related controls: a little lighter than the ground, with the
/// performance panel's red edge at its left.
pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let shown = card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    red_edge(ui, shown.response.rect);
    ui.add_space(10.0);
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(veil(8))
        .stroke(Stroke::new(1.0, veil(18)))
        .inner_margin(Margin {
            left: 17,
            right: 13,
            top: 9,
            bottom: 11,
        })
}

/// The performance panel's red edge along the left of `rect`.
pub fn red_edge(ui: &egui::Ui, rect: Rect) {
    ui.painter()
        .rect_filled(Rect::from_min_max(rect.min, pos2(rect.left() + 3.0, rect.bottom())), 0.0, BRAND);
}

/// A dialog's frame: the solid dark panel, a thin light outline, the shadow.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style())
        .fill(c([19, 19, 24]))
        .stroke(Stroke::new(1.0, veil(34)))
        .corner_radius(0)
        .inner_margin(Margin {
            left: 22,
            right: 20,
            top: 16,
            bottom: 16,
        })
}

/// A dialog's title, as the performance panel's: the mark and the words in condensed capitals
/// over a red line.
pub fn dialog_title(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(36.0, 18.0), Sense::hover());
        paint_mark(ui.painter(), rect);
        ui.add_space(2.0);
        ui.label(RichText::new(text.to_uppercase()).font(cond(24.0)).color(WHITE));
    });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, BRAND.gamma_multiply(0.9));
    ui.add_space(8.0);
}

/// The performance panel's red edge along a dialog's left side, once it is shown.
pub fn dialog_edge(ctx: &egui::Context, shown: Option<&Response>) {
    if let Some(r) = shown {
        let rect = r.rect;
        ctx.layer_painter(r.layer_id)
            .rect_filled(Rect::from_min_max(rect.min, pos2(rect.left() + 3.0, rect.bottom())), 0.0, BRAND);
    }
}

/// The red button (LAUNCH, Import, Save): white condensed capitals centred on the brand red;
/// grey and see-through while it cannot be pressed.
pub fn primary(text: &str, size: f32) -> Primary {
    Primary {
        text: text.to_uppercase(),
        size,
        min: Vec2::ZERO,
    }
}

pub struct Primary {
    text: String,
    size: f32,
    min: Vec2,
}

impl Primary {
    pub fn min_size(mut self, min: Vec2) -> Self {
        self.min = min;
        self
    }
}

impl egui::Widget for Primary {
    fn ui(self, ui: &mut egui::Ui) -> Response {
        let enabled = ui.is_enabled();
        let galley = ui
            .painter()
            .layout_no_wrap(self.text.clone(), cond(self.size), if enabled { WHITE } else { MUTED });
        let size = (galley.size() + vec2(self.size * 1.4, self.size * 0.5)).max(self.min);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            if enabled {
                let fill = if resp.is_pointer_button_down_on() {
                    c([186, 14, 30])
                } else if resp.hovered() {
                    c([240, 36, 52])
                } else {
                    BRAND
                };
                p.rect_filled(rect, 0.0, fill);
                if resp.hovered() {
                    p.rect_stroke(rect, 0.0, Stroke::new(1.0, WHITE), egui::StrokeKind::Inside);
                }
            } else {
                p.rect_filled(rect, 0.0, veil(12));
                p.rect_stroke(rect, 0.0, Stroke::new(1.0, veil(30)), egui::StrokeKind::Inside);
            }
            p.galley(rect.center() - galley.size() / 2.0, galley, WHITE);
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &self.text));
        if enabled {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        }
    }
}

/// Any other button: outlined, see-through, its word in condensed capitals.
pub fn button(text: &str) -> egui::Button<'static> {
    button_in(text, WHITE)
}

/// [`button`] with its word in `color` (red for Stop and Cancel).
pub fn button_in(text: &str, color: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_uppercase()).font(cond(16.0)).color(color))
}

/// A small [`button`], as high as the text beside it.
pub fn small(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_uppercase()).font(cond(14.5)).color(WHITE)).small()
}

/// The menu's tab strip: each tab a block as wide as its name, both sides leaning as "/"; the
/// tab shown white with dark letters, the others light and see-through with white ones. A tab
/// is its name, maybe a count after it, and maybe a coloured dot at its corner. The tab clicked.
pub fn tab_strip(
    ui: &mut egui::Ui,
    tabs: &[(&str, Option<String>, Option<Color32>)],
    active: usize,
    size: f32,
    height: f32,
) -> Option<usize> {
    let mut clicked = None;
    let slant = (height * 0.22).round();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(slant / 2.0);
        for (i, (name, count, dot)) in tabs.iter().enumerate() {
            let on = i == active;
            let ink = if on { INK } else { WHITE };
            let mut job = LayoutJob::default();
            job.append(
                &name.to_uppercase(),
                0.0,
                egui::TextFormat::simple(cond(size), ink),
            );
            if let Some(n) = count {
                job.append(
                    n,
                    size * 0.4,
                    egui::TextFormat::simple(cond(size * 0.8), if on { c([96, 98, 110]) } else { MUTED }),
                );
            }
            let galley = ui.painter().layout_job(job);
            let w = galley.size().x + height * 1.1;
            let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
            let fill = if on {
                WHITE
            } else if resp.hovered() {
                veil(72)
            } else {
                veil(40)
            };
            let s = slant / 2.0;
            ui.painter().add(Shape::convex_polygon(
                vec![
                    pos2(rect.left() + s, rect.top()),
                    pos2(rect.right() + s, rect.top()),
                    pos2(rect.right() - s, rect.bottom()),
                    pos2(rect.left() - s, rect.bottom()),
                ],
                fill,
                Stroke::NONE,
            ));
            let at = rect.center() - galley.size() / 2.0;
            ui.painter().galley(at, galley, ink);
            if let Some(d) = dot {
                ui.painter()
                    .circle_filled(pos2(rect.right() - 3.0, rect.top() + 6.0), 3.5, *d);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// The menu's foot: a WORD and its key in an outlined box (here a state: `key` in the box,
/// outlined in `color`).
pub fn key_hint(ui: &mut egui::Ui, word: &str, key: &str, color: Color32) -> Response {
    let wg = ui
        .painter()
        .layout_no_wrap(word.to_uppercase(), cond(19.0), WHITE);
    let kg = ui
        .painter()
        .layout_no_wrap(key.to_uppercase(), cond(13.0), WHITE);
    let (gap, box_h): (f32, f32) = (8.0, 21.0);
    let box_w = kg.size().x + 14.0;
    let size = vec2(wg.size().x + gap + box_w, box_h.max(wg.size().y));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.galley(pos2(rect.left(), rect.center().y - wg.size().y / 2.0), wg, WHITE);
    let b = Rect::from_min_size(pos2(rect.right() - box_w, rect.center().y - box_h / 2.0), vec2(box_w, box_h));
    p.rect_stroke(b, 0.0, Stroke::new(1.5, color), egui::StrokeKind::Inside);
    p.galley(b.center() - kg.size() / 2.0, kg, WHITE);
    resp
}

/// A choice in a list (a drop-down's): under the pointer the light grey gradient with dark
/// letters, the chosen one marked with a red dot.
pub fn option(ui: &mut egui::Ui, selected: bool, text: impl Into<String>) -> Response {
    ui.spacing_mut().item_spacing.y = 0.0;
    let font = TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(text.into(), font, WHITE);
    let h = (galley.size().y + 9.0).max(24.0);
    let w = ui.available_width().max(galley.size().x + 30.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let hot = resp.hovered();
    let p = ui.painter();
    if hot {
        paint_picked(p, rect);
    } else if selected {
        p.rect_filled(rect, 0.0, veil(22));
    }
    if selected {
        p.circle_filled(pos2(rect.left() + 9.0, rect.center().y), 3.0, BRAND);
    }
    p.galley_with_override_text_color(
        pos2(rect.left() + 20.0, rect.center().y - galley.size().y / 2.0),
        galley,
        if hot { INK } else { WHITE },
    );
    resp
}

/// A thin line across, as under the menu's rows.
pub fn row_line(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, veil(36));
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
        const SOURCES: [(&str, &str); 15] = [
            ("app.rs", include_str!("app.rs")),
            ("extra.rs", include_str!("extra.rs")),
            ("gamepage.rs", include_str!("gamepage.rs")),
            ("gamesettings.rs", include_str!("gamesettings.rs")),
            ("hw.rs", include_str!("hw.rs")),
            ("gamedata.rs", include_str!("gamedata.rs")),
            // The runtime's settings table: its labels and help are shown on the Game settings tab.
            ("vx-game settings.rs", include_str!("../../runtime/crates/vx-game/src/settings.rs")),
            ("main.rs", include_str!("main.rs")),
            ("process.rs", include_str!("process.rs")),
            ("profile.rs", include_str!("profile.rs")),
            ("session.rs", include_str!("session.rs")),
            ("settings.rs", include_str!("settings.rs")),
            ("shot.rs", include_str!("shot.rs")),
            ("state.rs", include_str!("state.rs")),
            ("theme.rs", include_str!("theme.rs")),
        ];
        let ctx = egui::Context::default();
        apply(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let mut missing = std::collections::BTreeSet::new();
        ctx.fonts_mut(|f| {
            for (file, src) in SOURCES {
                for c in src.chars().filter(|c| !c.is_ascii()) {
                    for family in [FontFamily::Proportional, FontFamily::Monospace, condensed()] {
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
