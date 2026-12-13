//! The launcher's look, Project ReVIve's own: black, red and white.
//!
//! Flat near-black ground (`#0B0B0C`), black sidebar (`#030303`), solid dark cards (`#141416`),
//! hairline dividers (`#28282B`), and brand red (`#FF1A27`). Bahnschrift (Windows Fonts) sets the
//! word mark, Impact only the PLAY button; everything else uses crisp Segoe UI with clear weight and
//! contrast steps.
//! The emblem's slash angle comes back as small accents only: the chosen choice of a segmented
//! control, badges, the primary buttons and the tab underline. Cards are square, some with
//! their top right corner cut. No blue, no purple, no chrome gradients. State keeps the in-game
//! overlay's colours: green ready, yellow working, orange attention, red error.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, Response, RichText, Sense, Shape, Stroke,
    TextStyle, Theme, Vec2, Visuals, pos2, text::LayoutJob, vec2,
};

const fn c([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

// Grounds.
/// The window, behind everything (#0B0B0C).
pub const BG: Color32 = c([11, 11, 12]);
/// The sidebar and the icon's ground (#030303).
pub const GRAPH_BG: Color32 = c([3, 3, 3]);
/// A panel (card, dialog) (#141416).
pub const PANEL: Color32 = c([20, 20, 22]);
/// A subtle lifted surface inside a card (hover row, recessed well) (#1A1A1D).
pub const SURFACE: Color32 = c([26, 26, 29]);
/// A panel's outline and section hairline dividers (#28282B).
pub const LINE: Color32 = c([40, 40, 43]);
/// Subtle inner hairline between rows inside a card (#1F1F23).
pub const LINE_SUBTLE: Color32 = c([31, 31, 35]);
/// A control at rest (#1E1E22).
pub const CONTROL: Color32 = c([30, 30, 34]);
/// A control under the pointer (#2A2A30).
pub const CONTROL_HOVER: Color32 = c([42, 42, 48]);

// The brand: the emblem's red, #FF1A27.
pub const BRAND: Color32 = c(crate::mark::RED);
pub const BRAND_HOT: Color32 = c([255, 72, 84]);
pub const BRAND_DEEP: Color32 = c([178, 12, 24]);

// Text.
pub const WHITE: Color32 = c([246, 246, 246]);
/// Light grey: secondary labels, identifiers, unchosen choices.
pub const LILAC: Color32 = c([194, 194, 198]);
/// Letters on white.
pub const INK: Color32 = c([11, 11, 12]);
pub const MUTED: Color32 = c([146, 146, 152]);
pub const FAINT: Color32 = c([98, 98, 104]);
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

/// Consistent corner radii across the launcher.
/// Square, as the emblem's edges: only a hint of rounding on small controls.
pub const RADIUS_SM: f32 = 2.0;
pub const RADIUS_MD: f32 = 0.0;

/// Standard interactive control height.
pub const CONTROL_H: f32 = 32.0;

/// How far brand slash accents lean: x moved per unit of height.
pub const LEAN: f32 = 0.24;

/// White laid over the ground, `a` of 255: see-through lines and fills.
pub fn veil(a: u8) -> Color32 {
    Color32::from_white_alpha(a)
}

/// Black laid over the ground: fields and logs.
pub fn shade(a: u8) -> Color32 {
    Color32::from_black_alpha(a)
}

/// The display face (Impact): reserved for the PLAY button.
pub fn condensed() -> FontFamily {
    FontFamily::Name("condensed".into())
}

pub fn cond(size: f32) -> FontId {
    FontId::new(size, condensed())
}

/// Segoe UI Semibold: headings, tab labels, buttons, and emphasis.
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn semi(size: f32) -> FontId {
    FontId::new(size, semibold())
}

/// Regular Segoe UI at a specific point size.
pub fn body(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// One of Windows' own fonts, read at run time (ReVIve ships none of them). None in the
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

/// The bundled fonts, with Windows' faces in front when it has them: Segoe UI for the text,
/// Impact for the "condensed" display family. Without them both families are the bundled
/// text fonts.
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
    let mut cond_chain = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(bytes) = system_font("impact.ttf") {
        // Impact's capitals sit high in its line: a little lower.
        let tweak = egui::FontTweak {
            y_offset_factor: 0.04,
            ..Default::default()
        };
        fonts.font_data.insert(
            "Impact".into(),
            Arc::new(egui::FontData::from_owned(bytes).tweak(tweak)),
        );
        cond_chain.insert(0, "Impact".into());
    }
    fonts.families.insert(condensed(), cond_chain);
    // Bahnschrift (Windows' DIN-like face) for the word mark and its tagline only.
    let mut mark_chain = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(bytes) = system_font("bahnschrift.ttf") {
        fonts
            .font_data
            .insert("Bahnschrift".into(), Arc::new(egui::FontData::from_owned(bytes)));
        mark_chain.insert(0, "Bahnschrift".into());
    }
    fonts.families.insert(mark_family(), mark_chain);
    let mut semi_chain = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    if let Some(bytes) = system_font("seguisb.ttf") {
        fonts
            .font_data
            .insert("Segoe UI Semibold".into(), Arc::new(egui::FontData::from_owned(bytes)));
        semi_chain.insert(0, "Segoe UI Semibold".into());
    }
    fonts.families.insert(semibold(), semi_chain);
    if let Some(bytes) = system_font("segoeui.ttf") {
        fonts
            .font_data
            .insert("Segoe UI".into(), Arc::new(egui::FontData::from_owned(bytes)));
        if let Some(p) = fonts.families.get_mut(&FontFamily::Proportional) {
            p.insert(0, "Segoe UI".into());
        }
    }
    fonts
}

pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_corner_radius = CornerRadius::same(RADIUS_MD as u8);
    v.menu_corner_radius = CornerRadius::same(RADIUS_SM as u8);
    v.extreme_bg_color = c([12, 12, 14]);
    v.text_edit_bg_color = Some(c([12, 12, 14]));
    v.faint_bg_color = veil(4);
    v.code_bg_color = GRAPH_BG;
    v.hyperlink_color = WHITE;
    v.warn_fg_color = YELLOW;
    v.error_fg_color = RED;
    v.selection.bg_fill = BRAND_DEEP;
    v.selection.stroke = Stroke::new(1.0, WHITE);
    v.text_cursor.stroke = Stroke::new(2.0, BRAND);
    let r = CornerRadius::same(RADIUS_SM as u8);
    let w = &mut v.widgets;
    // Labels, separators, frames.
    w.noninteractive.bg_fill = PANEL;
    w.noninteractive.weak_bg_fill = PANEL;
    w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, LILAC);
    w.noninteractive.corner_radius = r;
    // Controls at rest: quiet dark surface with hairline border.
    w.inactive.bg_fill = CONTROL;
    w.inactive.weak_bg_fill = CONTROL;
    w.inactive.bg_stroke = Stroke::new(1.0, LINE);
    w.inactive.fg_stroke = Stroke::new(1.0, WHITE);
    w.inactive.corner_radius = r;
    // Under the pointer: subtle surface lift and crisp border.
    w.hovered.bg_fill = CONTROL_HOVER;
    w.hovered.weak_bg_fill = CONTROL_HOVER;
    w.hovered.bg_stroke = Stroke::new(1.0, c([76, 76, 84]));
    w.hovered.fg_stroke = Stroke::new(1.0, WHITE);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    // Pressed: brand red.
    w.active.bg_fill = BRAND;
    w.active.weak_bg_fill = BRAND;
    w.active.bg_stroke = Stroke::new(1.0, BRAND_HOT);
    w.active.fg_stroke = Stroke::new(1.0, WHITE);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = CONTROL_HOVER;
    w.open.weak_bg_fill = CONTROL_HOVER;
    w.open.bg_stroke = Stroke::new(1.0, c([88, 88, 96]));
    w.open.fg_stroke = Stroke::new(1.0, WHITE);
    w.open.corner_radius = r;
    ctx.set_visuals_of(Theme::Dark, v);
    ctx.set_fonts(font_definitions());
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.text_styles.insert(TextStyle::Heading, semi(18.0));
        s.text_styles
            .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        s.text_styles.insert(TextStyle::Button, semi(13.0));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace));
        s.text_styles
            .insert(TextStyle::Small, FontId::new(12.0, FontFamily::Proportional));
        s.spacing.item_spacing = egui::vec2(10.0, 8.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.spacing.interact_size.y = CONTROL_H;
        s.spacing.window_margin = Margin::same(22);
        s.spacing.combo_height = 320.0;
        // A thin scrollbar in a gutter of its own (never over the content), a light glass handle.
        s.spacing.scroll = egui::style::ScrollStyle {
            bar_width: 6.0,
            bar_inner_margin: 6.0,
            bar_outer_margin: 2.0,
            floating: false,
            dormant_background_opacity: 0.0,
            active_background_opacity: 0.25,
            foreground_color: true,
            dormant_handle_opacity: 0.28,
            active_handle_opacity: 0.5,
            interact_handle_opacity: 0.75,
            ..egui::style::ScrollStyle::solid()
        };
    });
}

/// `rect` leaning as a slash: its top moved right and its bottom left by `lean` of its height
/// each, so that it keeps its width at its middle.
pub fn slanted(rect: Rect, lean: f32) -> Vec<Pos2> {
    let s = rect.height() * lean / 2.0;
    vec![
        pos2(rect.left() + s, rect.top()),
        pos2(rect.right() + s, rect.top()),
        pos2(rect.right() - s, rect.bottom()),
        pos2(rect.left() - s, rect.bottom()),
    ]
}

/// A filled slash-leaning block (used strictly for the brand mark, PLAY CTA, and active nav).
pub fn slab(painter: &egui::Painter, rect: Rect, fill: Color32) {
    painter.add(Shape::convex_polygon(slanted(rect, LEAN), fill, Stroke::NONE));
}

// ---------------------------------------------------------------------------
// The window's picture and the "liquid glass" panels over it.

/// The picture behind the window, shipped inside the launcher: dark glass ribbons with a red glow.
const BACKDROP_JPG: &[u8] = include_bytes!("../../assets/launcher-background.jpg");

fn glass_id() -> egui::Id {
    egui::Id::NULL.with("revive-glass")
}

/// Turns the picture and the glass panels on (the default) or off (Settings > Launcher, "Plain
/// background"): the panels are then solid, as on a plain dark window.
pub fn set_glass(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(glass_id(), on));
}

/// Whether the window shows the picture with glass panels.
pub fn glass(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(glass_id())).unwrap_or(false) && backdrop(ctx).is_some()
}

/// The picture as textures: sharp for the window, and a small blurred copy that the glass panels
/// show through (egui has no backdrop blur: the blur is made once, here).
#[derive(Clone)]
struct Backdrop {
    sharp: egui::TextureHandle,
    soft: egui::TextureHandle,
    aspect: f32,
}

fn backdrop(ctx: &egui::Context) -> Option<Backdrop> {
    let id = egui::Id::NULL.with("revive-backdrop");
    if let Some(b) = ctx.data(|d| d.get_temp::<Option<Backdrop>>(id)) {
        return b;
    }
    let b = image::load_from_memory_with_format(BACKDROP_JPG, image::ImageFormat::Jpeg)
        .ok()
        .map(|img| {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let load = |name: &str, im: &image::RgbaImage| {
                let size = [im.width() as usize, im.height() as usize];
                ctx.load_texture(
                    name,
                    egui::ColorImage::from_rgba_unmultiplied(size, im.as_raw()),
                    egui::TextureOptions::LINEAR,
                )
            };
            let small = image::imageops::resize(
                &rgba,
                (w / 3).max(1),
                (h / 3).max(1),
                image::imageops::FilterType::Triangle,
            );
            let soft = image::imageops::blur(&small, 3.5);
            Backdrop {
                sharp: load("backdrop", &rgba),
                soft: load("backdrop-soft", &soft),
                aspect: w as f32 / h.max(1) as f32,
            }
        });
    ctx.data_mut(|d| d.insert_temp(id, b.clone()));
    b
}

/// Where a point of the window falls on the picture (texture coordinates), the picture covering
/// the whole window (its proportions kept, the overflow cut off): kept to its right edge, so that its
/// lower red glow falls behind the sidebar and the ribbons cross the page; centred vertically.
fn cover_uv(screen: Rect, aspect: f32, p: Pos2) -> Pos2 {
    let sa = screen.width() / screen.height().max(1.0);
    let (uw, uh) = if sa > aspect {
        (1.0, aspect / sa)
    } else {
        (sa / aspect, 1.0)
    };
    pos2(
        (1.0 - uw) + (p.x - screen.left()) / screen.width().max(1.0) * uw,
        (1.0 - uh) / 2.0 + (p.y - screen.top()) / screen.height().max(1.0) * uh,
    )
}

/// The convex shape `pts` filled with the picture (`soft`: its blurred copy) where it lies on
/// the window, shaded by `tint`.
fn picture_in(ctx: &egui::Context, b: &Backdrop, soft: bool, pts: &[Pos2], tint: Color32) -> Shape {
    let screen = ctx.content_rect();
    let tex = if soft { &b.soft } else { &b.sharp };
    let mut m = egui::Mesh::with_texture(tex.id());
    for &p in pts {
        m.vertices.push(egui::epaint::Vertex {
            pos: p,
            uv: cover_uv(screen, b.aspect, p),
            color: tint,
        });
    }
    for i in 1..pts.len().saturating_sub(1) {
        m.add_triangle(0, i as u32, i as u32 + 1);
    }
    Shape::mesh(m)
}

fn corners(r: Rect) -> [Pos2; 4] {
    [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()]
}

/// The window's ground: the picture under a dark veil (darker on the left, where the text is),
/// or flat near-black (#0B0B0C) with the plain background.
pub fn paint_ground(ctx: &egui::Context, _slashes: bool) {
    let rect = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    p.rect_filled(rect, 0.0, BG);
    if !glass(ctx) {
        return;
    }
    let Some(b) = backdrop(ctx) else { return };
    p.add(picture_in(ctx, &b, false, &corners(rect), Color32::WHITE));
    p.rect_filled(rect, 0.0, Color32::from_black_alpha(84));
    let left = Rect::from_min_max(rect.min, pos2(rect.left() + rect.width() * 0.62, rect.bottom()));
    p.add(gradient_shape(
        left,
        Color32::from_black_alpha(40),
        Color32::TRANSPARENT,
    ));
}

/// A rectangle shaded from `left` to `right`.
fn gradient_shape(rect: Rect, left: Color32, right: Color32) -> Shape {
    let mut m = egui::Mesh::default();
    m.colored_vertex(rect.left_top(), left);
    m.colored_vertex(rect.right_top(), right);
    m.colored_vertex(rect.left_bottom(), left);
    m.colored_vertex(rect.right_bottom(), right);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    Shape::mesh(m)
}

/// A frosted area: the blurred picture under a dark tint of `alpha` (the sidebar).
pub fn frosted(ctx: &egui::Context, rect: Rect, alpha: u8) -> Shape {
    match backdrop(ctx).filter(|_| glass(ctx)) {
        Some(b) => Shape::Vec(vec![
            picture_in(ctx, &b, true, &corners(rect), Color32::WHITE),
            Shape::rect_filled(rect, 0.0, Color32::from_black_alpha(alpha)),
        ]),
        None => Shape::rect_filled(rect, 0.0, GRAPH_BG),
    }
}

/// A panel's look for the convex shape `pts` (its first edge the top): liquid glass (the blurred
/// picture under a dark tint, a faint sheen at the top, a thin light edge brighter on top, a soft
/// shadow), or solid with the plain background.
pub fn panel_shape(ctx: &egui::Context, pts: &[Pos2]) -> Shape {
    panel_shape_hot(ctx, pts, false)
}

/// [`panel_shape`], a little brighter under the pointer (`hot`).
pub fn panel_shape_hot(ctx: &egui::Context, pts: &[Pos2], hot: bool) -> Shape {
    let solid = || {
        Shape::Vec(vec![
            Shape::convex_polygon(pts.to_vec(), if hot { SURFACE } else { PANEL }, Stroke::NONE),
            Shape::closed_line(pts.to_vec(), Stroke::new(1.0, LINE)),
        ])
    };
    let Some(b) = backdrop(ctx).filter(|_| glass(ctx)) else {
        return solid();
    };
    if pts.len() < 3 {
        return solid();
    }
    let bb = Rect::from_points(pts);
    let shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(110),
    };
    let sheen_h = bb.height().min(72.0);
    let sheen = Rect::from_min_size(bb.min, vec2(bb.width(), sheen_h));
    // See-through: the frosted picture under a tint of about 45% (a little less under the pointer).
    let tint = if hot { 96 } else { 116 };
    let mut shapes = vec![
        Shape::Rect(shadow.as_shape(bb, 0)),
        picture_in(ctx, &b, true, pts, Color32::WHITE),
        Shape::convex_polygon(pts.to_vec(), Color32::from_black_alpha(tint), Stroke::NONE),
    ];
    // The sheen: light at the top edge, gone a little lower (vertices' colours blend).
    let top = if hot { 30 } else { 22 };
    let mut m = egui::Mesh::default();
    m.colored_vertex(sheen.left_top(), Color32::from_white_alpha(top));
    m.colored_vertex(sheen.right_top(), Color32::from_white_alpha(top));
    m.colored_vertex(sheen.left_bottom(), Color32::TRANSPARENT);
    m.colored_vertex(sheen.right_bottom(), Color32::TRANSPARENT);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    shapes.push(Shape::mesh(m));
    shapes.push(Shape::closed_line(
        pts.to_vec(),
        Stroke::new(1.0, Color32::from_white_alpha(if hot { 52 } else { 36 })),
    ));
    shapes.push(Shape::line_segment(
        [pts[0], pts[1]],
        Stroke::new(1.0, Color32::from_white_alpha(110)),
    ));
    Shape::Vec(shapes)
}

/// A panel around `add`, with `margin`: [`panel_shape`] under it, brighter under the pointer.
pub fn panel<R>(ui: &mut egui::Ui, margin: Margin, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    let ground = ui.painter().add(Shape::Noop);
    let inner = egui::Frame::new().inner_margin(margin).show(ui, add);
    let r = inner.response.rect;
    let hot = ui.rect_contains_pointer(r);
    let shape = panel_shape_hot(ui.ctx(), &corners(r), hot);
    ui.painter().set(ground, shape);
    inner
}

/// A panel's own fill where the window's panels (sidebar, top bar, page) need one: none over the
/// picture, the flat ground otherwise.
pub fn panel_fill(ctx: &egui::Context, solid: Color32) -> Color32 {
    if glass(ctx) { Color32::TRANSPARENT } else { solid }
}

/// A square card around a block of related controls: a [`panel`] with generous padding.
pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    panel(ui, Margin::symmetric(22, 18), |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), add);
    });
    ui.add_space(14.0);
}

/// A card section heading: crisp Segoe UI Semibold, sentence case.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(semi(16.0)).color(WHITE));
    ui.add_space(2.0);
}

/// A dialog's frame: solid panel, hairline border, consistent radius.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style())
        .fill(PANEL)
        .stroke(Stroke::new(1.0, c([56, 56, 62])))
        .corner_radius(CornerRadius::same(RADIUS_MD as u8))
        .inner_margin(Margin::symmetric(24, 20))
}

/// A dialog's title: emblem and crisp semibold title over a hairline divider.
pub fn dialog_title(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(30.0, 20.0), Sense::hover());
        paint_mark(ui.painter(), rect);
        ui.add_space(6.0);
        ui.label(RichText::new(text).font(semi(19.0)).color(WHITE));
    });
    ui.add_space(10.0);
    row_line(ui);
    ui.add_space(10.0);
}

/// A dialog's or card's main action (Import, Next): the slanted white [`slant`] button.
pub fn primary(text: &str, size: f32) -> Slant {
    let mut s = slant(text);
    s.size = (size * 0.8).clamp(13.0, 15.0);
    s
}

/// Standard secondary button: calm dark surface, hairline border, crisp semibold sentence case.
pub fn button(text: &str) -> egui::Button<'static> {
    button_in(text, WHITE)
}

/// [`button`] with its text in `color` (red for destructive actions).
pub fn button_in(text: &str, color: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).font(semi(13.0)).color(color))
        .corner_radius(CornerRadius::same(RADIUS_SM as u8))
        .min_size(vec2(0.0, CONTROL_H))
}

/// Quiet ghost button for tucked secondary actions: transparent at rest, subtle surface on hover.
pub fn ghost(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).font(semi(13.0)).color(LILAC))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(RADIUS_SM as u8))
        .min_size(vec2(0.0, CONTROL_H))
}

/// A compact button for inline utility actions.
pub fn small(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).font(semi(12.0)).color(LILAC))
        .corner_radius(CornerRadius::same(RADIUS_SM as u8))
        .min_size(vec2(0.0, 26.0))
}

/// A clean horizontal tab strip: crisp Segoe UI Semibold, subtle count badge, flat 2px red underline.
pub fn tab_strip(
    ui: &mut egui::Ui,
    tabs: &[(&str, Option<String>, Option<Color32>)],
    active: usize,
    size: f32,
    height: f32,
) -> Option<usize> {
    let mut clicked = None;
    let font_size = size.clamp(13.5, 15.0);
    let h = height.max(32.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 22.0;
        for (i, (name, count, dot)) in tabs.iter().enumerate() {
            let on = i == active;
            let hot_id = ui.make_persistent_id(("tab", *name));
            let was_hot = ui.ctx().data(|d| d.get_temp::<bool>(hot_id)).unwrap_or(false);
            let ink = if on {
                WHITE
            } else if was_hot {
                LILAC
            } else {
                MUTED
            };
            let mut job = LayoutJob::default();
            job.append(name, 0.0, egui::TextFormat::simple(semi(font_size), ink));
            if let Some(n) = count {
                job.append(n, 6.0, egui::TextFormat::simple(body(font_size - 2.0), FAINT));
            }
            let galley = ui.painter().layout_job(job);
            let w = galley.size().x + 4.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
            ui.ctx().data_mut(|d| d.insert_temp(hot_id, resp.hovered()));
            let p = ui.painter();
            p.galley(
                pos2(rect.left() + 2.0, rect.center().y - galley.size().y / 2.0 - 2.0),
                galley,
                ink,
            );
            if on {
                let bar = Rect::from_min_max(
                    pos2(rect.left(), rect.bottom() - 4.0),
                    pos2(rect.right(), rect.bottom()),
                );
                slab(p, bar, BRAND);
            }
            if let Some(d) = dot {
                p.circle_filled(pos2(rect.right() + 4.0, rect.top() + 8.0), 3.5, *d);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// A choice in a drop-down list: calm hover surface, subtle red bar when selected.
pub fn option(ui: &mut egui::Ui, selected: bool, text: impl Into<String>) -> Response {
    ui.spacing_mut().item_spacing.y = 2.0;
    let font = TextStyle::Body.resolve(ui.style());
    let galley = ui.painter().layout_no_wrap(text.into(), font, WHITE);
    let h = (galley.size().y + 12.0).max(30.0);
    let w = ui.available_width().max(galley.size().x + 32.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let hot = resp.hovered();
    let p = ui.painter();
    if hot {
        p.rect_filled(rect, RADIUS_SM, CONTROL_HOVER);
    } else if selected {
        p.rect_filled(rect, RADIUS_SM, SURFACE);
    }
    if selected {
        let bar = Rect::from_min_max(
            pos2(rect.left() + 4.0, rect.top() + 6.0),
            pos2(rect.left() + 7.0, rect.bottom() - 6.0),
        );
        p.rect_filled(bar, 1.5, BRAND);
    }
    p.galley_with_override_text_color(
        pos2(rect.left() + 16.0, rect.center().y - galley.size().y / 2.0),
        galley,
        if selected || hot { WHITE } else { LILAC },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A subtle hairline divider across a card or section.
pub fn row_line(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, LINE_SUBTLE);
}

/// The word mark's face: Bahnschrift from Windows Fonts (else the text face).
pub fn mark_family() -> FontFamily {
    FontFamily::Name("wordmark".into())
}

/// The word mark's tagline ("COMPATIBILITY RUNTIME"): small, light grey, widely spaced, one line.
pub fn tagline(ui: &mut egui::Ui, text: &str, size: f32) -> Response {
    let mut f = egui::TextFormat::simple(FontId::new(size, mark_family()), FAINT);
    f.extra_letter_spacing = size * 0.22;
    let mut job = LayoutJob::default();
    job.append(text, 0.0, f);
    job.wrap.max_width = f32::INFINITY;
    ui.add(egui::Label::new(job).extend())
}

/// The name as a word mark: REVIVE in white with its middle V and I in the red, in Bahnschrift
/// (Windows' own; the text face where it is missing), widely spaced.
pub fn wordmark(ui: &mut egui::Ui, size: f32) -> Response {
    let mut job = LayoutJob::default();
    for (part, color) in [("RE", WHITE), ("VI", BRAND), ("VE", WHITE)] {
        let mut f = egui::TextFormat::simple(FontId::new(size, mark_family()), color);
        f.extra_letter_spacing = size * 0.12;
        job.append(part, 0.0, f);
    }
    let galley = ui.painter().layout_job(job);
    let (rect, resp) = ui.allocate_exact_size(galley.size(), Sense::hover());
    let p = ui.painter();
    // Bahnschrift's default instance is light: drawn three times a hair apart for a heavy weight.
    let d = (size * 0.022).max(0.45);
    for i in 0..3 {
        p.galley(rect.min + vec2(d * i as f32, 0.0), galley.clone(), WHITE);
    }
    resp
}

/// A small slanted badge for a short status (Unsaved, Recommended, a count) in `color`.
pub fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    let g = ui.painter().layout_no_wrap(text.to_owned(), semi(11.0), color);
    let size = vec2(g.size().x + 16.0, 19.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    paint_badge(ui.painter(), rect, g, color);
    let _ = resp;
}

/// The slanted badge's look in `rect`, its words `g`.
fn paint_badge(p: &egui::Painter, rect: Rect, g: Arc<egui::Galley>, color: Color32) {
    let shape = slanted(rect.shrink2(vec2(3.0, 0.0)), LEAN);
    p.add(Shape::convex_polygon(
        shape.clone(),
        color.gamma_multiply(0.14),
        Stroke::NONE,
    ));
    p.add(Shape::closed_line(shape, Stroke::new(1.0, color.gamma_multiply(0.75))));
    p.galley_with_override_text_color(rect.center() - g.size() / 2.0, g, color);
}

/// A segmented control over `labels`: a dark well with a hairline edge, the chosen choice a white
/// slash with dark letters (the emblem's angle). Returns the index clicked, when it is not the
/// chosen one already. Hovering a choice shows `hints[i]` when there is one.
pub fn seg_labels(ui: &mut egui::Ui, active: Option<usize>, labels: &[String]) -> Option<usize> {
    seg_hinted(ui, active, labels, &[])
}

/// [`seg_labels`] with a hover text per choice (empty: none).
pub fn seg_hinted(ui: &mut egui::Ui, active: Option<usize>, labels: &[String], hints: &[&str]) -> Option<usize> {
    let font = semi(12.5);
    let galleys: Vec<_> = labels
        .iter()
        .map(|l| ui.painter().layout_no_wrap(l.clone(), font.clone(), WHITE))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| (g.size().x + 24.0).max(42.0)).collect();
    let size = vec2(widths.iter().sum::<f32>() + 2.0, CONTROL_H - 2.0);
    let (outer, _) = ui.allocate_exact_size(size, Sense::hover());
    let enabled = ui.is_enabled();
    ui.painter().rect_filled(outer, 0.0, c([14, 14, 16]));
    ui.painter()
        .rect_stroke(outer, 0.0, Stroke::new(1.0, c([58, 58, 62])), egui::StrokeKind::Inside);
    let mut x = outer.left() + 1.0;
    let mut picked = None;
    for (i, (g, w)) in galleys.into_iter().zip(widths).enumerate() {
        let r = Rect::from_min_size(pos2(x, outer.top() + 1.0), vec2(w, outer.height() - 2.0));
        let mut resp = ui.interact(
            r,
            ui.make_persistent_id(("seg", i, outer.left() as i32, outer.top() as i32)),
            if enabled { Sense::click() } else { Sense::hover() },
        );
        if let Some(h) = hints.get(i).filter(|h| !h.is_empty()) {
            resp = resp.on_hover_text(*h);
        }
        let on = active == Some(i);
        let p = ui.painter();
        if i > 0 {
            p.vline(r.left(), r.y_range().shrink(5.0), Stroke::new(1.0, c([34, 34, 38])));
        }
        if on {
            p.add(Shape::convex_polygon(
                slanted(r.shrink2(vec2(5.0, 3.0)), LEAN),
                WHITE,
                Stroke::NONE,
            ));
        } else if resp.hovered() && enabled {
            p.rect_filled(r, 0.0, c([27, 27, 30]));
        }
        let ink = if on {
            INK
        } else if !enabled {
            FAINT
        } else if resp.hovered() {
            WHITE
        } else {
            LILAC
        };
        p.galley_with_override_text_color(r.center() - g.size() / 2.0, g, ink);
        if enabled && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
            picked = Some(i);
        }
        x += w;
    }
    picked
}

/// A modern stepped slider for discrete choices (e.g. sharpening, exposure, HUD scale).
/// `index` is `0..count` (or `None` for Auto/Default); returns `Some(new_index)` when dragged/clicked.
pub fn stepped_slider(ui: &mut egui::Ui, id: egui::Id, index: usize, count: usize, value_label: &str) -> Option<usize> {
    if count <= 1 {
        return None;
    }
    let mut changed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        let track_w = 156.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(track_w, CONTROL_H), Sense::click_and_drag());
        let max_i = (count - 1) as f32;
        if (resp.clicked() || resp.dragged())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let pad = 8.0;
            let t = ((pos.x - (rect.left() + pad)) / (rect.width() - pad * 2.0)).clamp(0.0, 1.0);
            let next = (t * max_i).round() as usize;
            if next != index {
                changed = Some(next);
            }
        }
        let cur = changed.unwrap_or(index);
        let frac = (cur as f32 / max_i).clamp(0.0, 1.0);
        let pad = 8.0;
        let track = Rect::from_min_max(
            pos2(rect.left() + pad, rect.center().y - 2.5),
            pos2(rect.right() - pad, rect.center().y + 2.5),
        );
        let knob_x = egui::lerp(track.left()..=track.right(), frac);
        let p = ui.painter();
        p.rect_filled(track, 2.5, c([40, 40, 46]));
        if frac > 0.0 {
            let fill = Rect::from_min_max(track.min, pos2(knob_x, track.bottom()));
            p.rect_filled(fill, 2.5, BRAND);
        }
        let hot = resp.hovered() || resp.dragged();
        let r = if hot { 8.0 } else { 7.0 };
        p.circle_filled(pos2(knob_x, rect.center().y), r, WHITE);
        if hot {
            p.circle_stroke(
                pos2(knob_x, rect.center().y),
                r + 2.0,
                Stroke::new(1.5, BRAND.gamma_multiply(0.5)),
            );
        }
        let _ = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let _ = id;
        // Crisp fixed-width readout pill.
        let vg = ui.painter().layout_no_wrap(value_label.to_owned(), semi(12.0), WHITE);
        let pill_w = (vg.size().x + 16.0).max(58.0);
        let (pr, _) = ui.allocate_exact_size(vec2(pill_w, 26.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(pr, RADIUS_SM, CONTROL);
        p.rect_stroke(pr, RADIUS_SM, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
        p.galley(pr.center() - vg.size() / 2.0, vg, WHITE);
    });
    changed
}

/// A segmented control over typed choices: [`seg_labels`] for a value. Whether it changed.
pub fn seg<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let labels: Vec<String> = options.iter().map(|(_, l)| (*l).to_owned()).collect();
    let active = options.iter().position(|(v, _)| v == value);
    match seg_labels(ui, active, &labels) {
        Some(i) => {
            *value = options[i].0;
            true
        }
        None => false,
    }
}

/// A rectangle shaded from `top` to `bottom`.
pub fn gradient_v(painter: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    let mut m = egui::Mesh::default();
    m.colored_vertex(rect.left_top(), top);
    m.colored_vertex(rect.right_top(), top);
    m.colored_vertex(rect.left_bottom(), bottom);
    m.colored_vertex(rect.right_bottom(), bottom);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    painter.add(Shape::mesh(m));
}

// ---------------------------------------------------------------------------
// The pieces of the pages: icons, the slanted buttons, tiles, cut cards and setting rows.

/// The line icons the launcher draws itself (no icon font, so no missing glyphs): each drawn on
/// a 24-unit grid fitted into the rect it is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Play,
    Flame,
    Cube,
    Sliders,
    Toolbox,
    Help,
    Info,
    Search,
    Monitor,
    Spark,
    Layers,
    Gauge,
    Chart,
    Pad,
    Menu,
    Window,
    Check,
    Cross,
    Warn,
    Clock,
    History,
    Restart,
    Bolt,
    Scan,
}

/// Points on an arc around (cx, cy) of radius r, from angle a0 to a1 (radians; 0 points right,
/// angles grow clockwise on screen).
fn arc(cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Vec<(f32, f32)> {
    let n = 16;
    (0..=n)
        .map(|i| {
            let a = a0 + (a1 - a0) * i as f32 / n as f32;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

/// Paints `icon` in `color` into `rect` (square or not: fitted and centred).
pub fn icon(p: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    use std::f32::consts::PI;
    let s = rect.width().min(rect.height()) / 24.0;
    let o = rect.center() - vec2(12.0, 12.0) * s;
    let at = |x: f32, y: f32| o + vec2(x, y) * s;
    let st = Stroke::new((1.6 * s).clamp(1.1, 2.4), color);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), st));
    };
    let shut = |pts: &[(f32, f32)]| {
        p.add(Shape::closed_line(pts.iter().map(|&(x, y)| at(x, y)).collect(), st));
    };
    let ring = |x: f32, y: f32, r: f32| {
        p.circle_stroke(at(x, y), r * s, st);
    };
    let dot = |x: f32, y: f32| {
        p.circle_filled(at(x, y), 1.3 * s, color);
    };
    let frame = |x0: f32, y0: f32, x1: f32, y1: f32| shut(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
    match icon {
        Icon::Play => {
            p.add(Shape::convex_polygon(
                vec![at(7.0, 4.5), at(19.0, 12.0), at(7.0, 19.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Flame => line(&[
            (12.0, 3.0),
            (15.0, 7.0),
            (17.0, 10.5),
            (17.0, 14.5),
            (15.0, 18.5),
            (12.0, 20.0),
            (9.0, 18.5),
            (7.0, 14.5),
            (8.0, 11.0),
            (9.5, 9.0),
            (10.5, 12.0),
            (11.5, 8.5),
            (12.0, 3.0),
        ]),
        Icon::Cube => {
            shut(&[
                (12.0, 3.0),
                (20.0, 7.5),
                (20.0, 16.5),
                (12.0, 21.0),
                (4.0, 16.5),
                (4.0, 7.5),
            ]);
            line(&[(4.0, 7.5), (12.0, 12.0), (20.0, 7.5)]);
            line(&[(12.0, 12.0), (12.0, 21.0)]);
        }
        Icon::Sliders => {
            line(&[(4.0, 7.0), (14.0, 7.0)]);
            line(&[(18.0, 7.0), (20.0, 7.0)]);
            ring(16.0, 7.0, 2.0);
            line(&[(4.0, 17.0), (8.0, 17.0)]);
            line(&[(12.0, 17.0), (20.0, 17.0)]);
            ring(10.0, 17.0, 2.0);
        }
        Icon::Toolbox => {
            frame(3.0, 8.0, 21.0, 19.0);
            line(&[(9.0, 8.0), (9.0, 5.0), (15.0, 5.0), (15.0, 8.0)]);
            line(&[(3.0, 13.0), (21.0, 13.0)]);
        }
        Icon::Help => {
            ring(12.0, 12.0, 9.0);
            line(&arc(12.0, 9.8, 2.6, PI, 2.25 * PI));
            line(&[(13.8, 11.6), (12.0, 13.2), (12.0, 14.2)]);
            dot(12.0, 17.0);
        }
        Icon::Info => {
            ring(12.0, 12.0, 9.0);
            line(&[(12.0, 11.0), (12.0, 16.5)]);
            dot(12.0, 7.8);
        }
        Icon::Search => {
            ring(11.0, 11.0, 6.0);
            line(&[(15.5, 15.5), (20.0, 20.0)]);
        }
        Icon::Monitor => {
            frame(3.0, 4.0, 21.0, 16.0);
            line(&[(8.0, 20.0), (16.0, 20.0)]);
            line(&[(12.0, 16.0), (12.0, 20.0)]);
        }
        Icon::Spark => {
            for (a, b) in [
                ((12.0, 3.0), (12.0, 8.0)),
                ((12.0, 16.0), (12.0, 21.0)),
                ((3.0, 12.0), (8.0, 12.0)),
                ((16.0, 12.0), (21.0, 12.0)),
                ((6.0, 6.0), (9.0, 9.0)),
                ((15.0, 15.0), (18.0, 18.0)),
                ((18.0, 6.0), (15.0, 9.0)),
                ((9.0, 15.0), (6.0, 18.0)),
            ] {
                line(&[a, b]);
            }
        }
        Icon::Layers => {
            shut(&[(12.0, 3.0), (21.0, 8.0), (12.0, 13.0), (3.0, 8.0)]);
            line(&[(3.0, 13.0), (12.0, 18.0), (21.0, 13.0)]);
        }
        Icon::Gauge => {
            line(&arc(12.0, 17.0, 8.0, PI, 2.0 * PI));
            line(&[(12.0, 17.0), (16.0, 12.0)]);
        }
        Icon::Chart => {
            line(&[(4.0, 4.0), (4.0, 20.0), (20.0, 20.0)]);
            line(&[(8.0, 16.0), (8.0, 12.0)]);
            line(&[(12.0, 16.0), (12.0, 8.0)]);
            line(&[(16.0, 16.0), (16.0, 10.0)]);
        }
        Icon::Pad => {
            shut(&[
                (7.0, 8.0),
                (17.0, 8.0),
                (20.0, 10.0),
                (21.0, 15.0),
                (19.0, 17.5),
                (16.0, 16.0),
                (15.0, 15.0),
                (9.0, 15.0),
                (8.0, 16.0),
                (5.0, 17.5),
                (3.0, 15.0),
                (4.0, 10.0),
            ]);
            line(&[(7.5, 10.0), (7.5, 13.5)]);
            line(&[(5.8, 11.8), (9.2, 11.8)]);
            dot(16.0, 11.0);
            dot(17.8, 13.0);
        }
        Icon::Menu => {
            frame(3.0, 4.0, 21.0, 20.0);
            line(&[(3.0, 9.0), (21.0, 9.0)]);
            line(&[(7.0, 13.0), (17.0, 13.0)]);
            line(&[(7.0, 16.0), (14.0, 16.0)]);
        }
        Icon::Window => {
            frame(3.0, 4.0, 21.0, 20.0);
            line(&[(3.0, 9.0), (21.0, 9.0)]);
        }
        Icon::Check => line(&[(5.0, 12.5), (9.5, 17.0), (19.0, 7.0)]),
        Icon::Cross => {
            line(&[(6.0, 6.0), (18.0, 18.0)]);
            line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::Warn => {
            shut(&[(12.0, 3.5), (21.5, 20.0), (2.5, 20.0)]);
            line(&[(12.0, 10.0), (12.0, 14.5)]);
            dot(12.0, 17.2);
        }
        Icon::Clock => {
            ring(12.0, 12.0, 9.0);
            line(&[(12.0, 7.0), (12.0, 12.0), (15.0, 14.0)]);
        }
        Icon::History | Icon::Restart => {
            line(&arc(12.0, 12.0, 8.0, 1.15 * PI, 2.95 * PI));
            line(&[(3.6, 6.2), (4.7, 9.6), (8.0, 8.6)]);
            if icon == Icon::History {
                line(&[(12.0, 8.0), (12.0, 12.0), (15.0, 14.0)]);
            }
        }
        Icon::Bolt => shut(&[
            (13.0, 3.0),
            (5.0, 13.0),
            (11.0, 13.0),
            (10.0, 21.0),
            (18.0, 11.0),
            (12.0, 11.0),
        ]),
        Icon::Scan => {
            line(&[(4.0, 8.0), (4.0, 4.0), (8.0, 4.0)]);
            line(&[(16.0, 4.0), (20.0, 4.0), (20.0, 8.0)]);
            line(&[(20.0, 16.0), (20.0, 20.0), (16.0, 20.0)]);
            line(&[(8.0, 20.0), (4.0, 20.0), (4.0, 16.0)]);
            line(&[(8.0, 12.0), (16.0, 12.0)]);
        }
    }
}

/// An icon laid out as a widget of `size`.
pub fn icon_ui(ui: &mut egui::Ui, which: Icon, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    icon(ui.painter(), rect, which, color);
    resp
}

/// The page's one main action, or a dialog's: a white slash with dark letters, red under the
/// pointer. [`Slant::outlined`]: a red outline instead (the top bar's update button).
pub fn slant(text: &str) -> Slant {
    Slant {
        text: text.to_owned(),
        min: Vec2::ZERO,
        size: 13.5,
        outlined: false,
    }
}

pub struct Slant {
    text: String,
    min: Vec2,
    size: f32,
    outlined: bool,
}

impl Slant {
    pub fn min_size(mut self, min: Vec2) -> Self {
        self.min = min;
        self
    }

    pub fn outlined(mut self) -> Self {
        self.outlined = true;
        self
    }
}

impl egui::Widget for Slant {
    fn ui(self, ui: &mut egui::Ui) -> Response {
        let enabled = ui.is_enabled();
        let g = ui.painter().layout_no_wrap(self.text.clone(), semi(self.size), INK);
        let size = (g.size() + vec2(40.0, 14.0)).max(vec2(0.0, CONTROL_H)).max(self.min);
        let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let lean = rect.height() * LEAN / 2.0;
            let shape = slanted(rect.shrink2(vec2(lean, 0.0)), LEAN);
            let down = resp.is_pointer_button_down_on();
            if self.outlined {
                let fill = if down {
                    BRAND_DEEP
                } else if resp.hovered() {
                    BRAND
                } else {
                    BRAND.gamma_multiply(0.08)
                };
                p.add(Shape::convex_polygon(shape.clone(), fill, Stroke::NONE));
                p.add(Shape::closed_line(shape, Stroke::new(1.5, BRAND)));
                p.galley_with_override_text_color(rect.center() - g.size() / 2.0, g, WHITE);
            } else {
                let (fill, ink) = if !enabled {
                    (c([44, 44, 48]), FAINT)
                } else if down {
                    (BRAND_DEEP, WHITE)
                } else if resp.hovered() {
                    (BRAND, WHITE)
                } else {
                    (WHITE, INK)
                };
                p.add(Shape::convex_polygon(shape, fill, Stroke::NONE));
                p.galley_with_override_text_color(rect.center() - g.size() / 2.0, g, ink);
            }
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &self.text));
        if enabled {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        }
    }
}

/// A text button without a frame (Open folder, Use it): `color`, brighter under the pointer.
pub fn link(ui: &mut egui::Ui, text: &str, color: Color32) -> Response {
    let enabled = ui.is_enabled();
    let resp = ui.add(
        egui::Label::new(
            RichText::new(text)
                .font(semi(12.5))
                .color(if enabled { color } else { FAINT }),
        )
        .sense(if enabled { Sense::click() } else { Sense::hover() }),
    );
    if enabled && resp.hovered() {
        let r = resp.rect;
        ui.painter()
            .hline(r.x_range(), r.bottom(), Stroke::new(1.0, color.gamma_multiply(0.7)));
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// A page's one heading: Segoe UI Semibold, large.
pub fn page_title(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(semi(26.0)).color(WHITE));
}

/// A line under a page's heading: an icon and short muted text (`color` for the icon: LILAC for
/// information, ORANGE for something to look at).
pub fn info_line(ui: &mut egui::Ui, which: Icon, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        icon_ui(ui, which, 15.0, color);
        ui.add(egui::Label::new(RichText::new(text).font(body(13.0)).color(MUTED)).wrap());
    });
}

/// The red mark on a panel's top left edge (cards with a cut corner, the status panel, the dock).
pub fn accent(painter: &egui::Painter, rect: Rect) {
    let bar = Rect::from_min_size(rect.left_top(), vec2(56.0_f32.min(rect.width()), 3.0));
    painter.add(Shape::convex_polygon(
        vec![
            bar.left_top(),
            bar.right_top(),
            pos2(bar.right() - 3.0, bar.bottom()),
            bar.left_bottom(),
        ],
        BRAND,
        Stroke::NONE,
    ));
}

/// A card with its top right corner cut and the red mark at its top left: the Play page's cards.
pub fn cut_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    let ground = ui.painter().add(Shape::Noop);
    let inner = egui::Frame::new()
        .inner_margin(Margin::symmetric(22, 18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), add).inner
        });
    let r = inner.response.rect;
    let cut = 16.0;
    let pts = vec![
        r.left_top(),
        pos2(r.right() - cut, r.top()),
        pos2(r.right(), r.top() + cut),
        r.right_bottom(),
        r.left_bottom(),
    ];
    let mut shapes = vec![panel_shape_hot(ui.ctx(), &pts, ui.rect_contains_pointer(r))];
    let bar = Rect::from_min_size(r.left_top(), vec2(56.0, 3.0));
    shapes.push(Shape::rect_filled(bar, 0.0, BRAND));
    ui.painter().set(ground, Shape::Vec(shapes));
    inner
}

/// A tile with one figure: an icon and a label over the value (with an optional status square
/// and a muted note after it).
pub fn stat_tile(
    ui: &mut egui::Ui,
    which: Icon,
    label: &str,
    value: &str,
    note: &str,
    dot: Option<Color32>,
) -> Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 78.0), Sense::hover());
    let p = ui.painter();
    p.add(panel_shape_hot(ui.ctx(), &corners(rect), resp.hovered()));
    let clip = p.with_clip_rect(rect.shrink(1.0));
    icon(
        &clip,
        Rect::from_min_size(pos2(rect.left() + 16.0, rect.top() + 13.0), vec2(15.0, 15.0)),
        which,
        LILAC,
    );
    clip.text(
        pos2(rect.left() + 39.0, rect.top() + 20.5),
        egui::Align2::LEFT_CENTER,
        label,
        body(12.5),
        MUTED,
    );
    let mut x = rect.left() + 16.0;
    let y = rect.top() + 52.0;
    if let Some(d) = dot {
        clip.rect_filled(Rect::from_center_size(pos2(x + 5.0, y), vec2(10.0, 10.0)), 0.0, d);
        x += 18.0;
    }
    let v = clip.text(pos2(x, y), egui::Align2::LEFT_CENTER, value, semi(20.0), WHITE);
    if !note.is_empty() {
        clip.text(
            pos2(v.right() + 9.0, y + 2.0),
            egui::Align2::LEFT_CENTER,
            note,
            body(12.5),
            MUTED,
        );
    }
    resp
}

/// An on/off switch as a small slant: red with "On", dark with "Off". `None`: not offered on
/// this PC (a dashed "N/A"). Whether it was clicked (and changed `on`).
pub fn onoff(ui: &mut egui::Ui, on: Option<&mut bool>) -> Response {
    let size = vec2(58.0, 24.0);
    let offered = on.is_some();
    let enabled = ui.is_enabled() && offered;
    let (rect, mut resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let value = match on {
        Some(v) => {
            if enabled && resp.clicked() {
                *v = !*v;
                resp.mark_changed();
            }
            Some(*v)
        }
        None => None,
    };
    let p = ui.painter();
    let shape = slanted(rect.shrink2(vec2(4.0, 0.0)), LEAN);
    let (fill, edge, ink, text) = match value {
        Some(true) => (BRAND, BRAND_HOT, WHITE, "On"),
        Some(false) if resp.hovered() && enabled => (CONTROL_HOVER, c([90, 90, 96]), WHITE, "Off"),
        Some(false) => (CONTROL, c([70, 70, 76]), MUTED, "Off"),
        None => (Color32::TRANSPARENT, c([58, 58, 64]), FAINT, "N/A"),
    };
    let (fill, ink) = if ui.is_enabled() || !offered {
        (fill, ink)
    } else {
        (fill.gamma_multiply(0.5), FAINT)
    };
    p.add(Shape::convex_polygon(shape.clone(), fill, Stroke::NONE));
    p.add(Shape::closed_line(shape, Stroke::new(1.0, edge)));
    p.text(rect.center(), egui::Align2::CENTER_CENTER, text, semi(11.5), ink);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// A key cap (F5, Ctrl K), painted at `left_center`; its rect.
pub fn paint_kbd(p: &egui::Painter, left_center: Pos2, text: &str, ink: Color32, edge: Color32) -> Rect {
    let g = p.layout_no_wrap(text.to_owned(), FontId::new(10.5, FontFamily::Monospace), ink);
    let r = Rect::from_min_size(pos2(left_center.x, left_center.y - 9.0), vec2(g.size().x + 12.0, 18.0));
    p.rect_stroke(r, 0.0, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    p.galley(r.center() - g.size() / 2.0, g, ink);
    r
}

/// A key cap as a widget.
pub fn kbd(ui: &mut egui::Ui, text: &str) {
    let g = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::new(10.5, FontFamily::Monospace), MUTED);
    let (rect, _) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 20.0), Sense::hover());
    paint_kbd(ui.painter(), rect.left_center(), text, MUTED, c([62, 62, 68]));
}

/// A thin progress bar the width it is given; `None`: still working, no amount known (a band
/// moving across).
pub fn bar(ui: &mut egui::Ui, fraction: Option<f32>, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, c([42, 42, 46]));
    match fraction {
        Some(f) => {
            let w = rect.width() * f.clamp(0.0, 1.0);
            p.rect_filled(Rect::from_min_size(rect.min, vec2(w, height)), 0.0, BRAND);
        }
        None => {
            let t = ui.input(|i| i.time) as f32;
            let band = rect.width() * 0.3;
            let x = rect.left() - band + (t * 0.6).fract() * (rect.width() + band);
            let r = Rect::from_min_max(
                pos2(x.max(rect.left()), rect.top()),
                pos2((x + band).min(rect.right()), rect.bottom()),
            );
            if r.width() > 0.0 {
                p.rect_filled(r, 0.0, BRAND);
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}

/// A page in the sidebar: its icon and name, a badge and its number key at the right. The page
/// shown has a lifted surface, an outline and the red bar at its left edge.
pub fn nav_item(
    ui: &mut egui::Ui,
    which: Icon,
    name: &str,
    on: bool,
    badge: Option<(&str, Color32)>,
    key: &str,
) -> Response {
    let w = ui.available_width();
    let short = ui.ctx().content_rect().height() < 720.0;
    let h = if short { 36.0 } else { 42.0 };
    let (outer, resp) = ui.allocate_exact_size(vec2(w, h + 4.0), Sense::click());
    let rect = Rect::from_min_max(
        pos2(outer.left() + 14.0, outer.top() + 2.0),
        pos2(outer.right() - 14.0, outer.bottom() - 2.0),
    );
    let hot = resp.hovered();
    let p = ui.painter();
    if on {
        if glass(ui.ctx()) {
            // A glass pill: a light veil, a sheen at the top, a light edge.
            p.rect_filled(rect, 0.0, Color32::from_white_alpha(16));
            let top = Rect::from_min_size(rect.min, vec2(rect.width(), rect.height() * 0.5));
            gradient_v(p, top, Color32::from_white_alpha(18), Color32::TRANSPARENT);
            p.rect_stroke(
                rect,
                0.0,
                Stroke::new(1.0, Color32::from_white_alpha(58)),
                egui::StrokeKind::Inside,
            );
        } else {
            p.rect_filled(rect, 0.0, c([24, 24, 27]));
            p.rect_stroke(rect, 0.0, Stroke::new(1.0, c([80, 80, 86])), egui::StrokeKind::Inside);
        }
        p.rect_filled(
            Rect::from_min_max(rect.left_top(), pos2(rect.left() + 3.0, rect.bottom())),
            0.0,
            BRAND,
        );
    } else if hot {
        p.rect_filled(rect, 0.0, Color32::from_white_alpha(9));
    }
    let ink = if on || hot { WHITE } else { MUTED };
    let icon_col = if on {
        BRAND
    } else if hot {
        LILAC
    } else {
        FAINT
    };
    icon(
        p,
        Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(18.0, 18.0)),
        which,
        icon_col,
    );
    p.text(
        pos2(rect.left() + 42.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        semi(14.0),
        ink,
    );
    let kg = p.layout_no_wrap(
        key.to_owned(),
        FontId::new(11.0, FontFamily::Monospace),
        c([70, 70, 76]),
    );
    let kx = rect.right() - 10.0 - kg.size().x;
    let right = kx - 8.0;
    p.galley(pos2(kx, rect.center().y - kg.size().y / 2.0), kg, c([70, 70, 76]));
    if let Some((text, color)) = badge {
        let g = p.layout_no_wrap(text.to_owned(), semi(10.5), color);
        let br = Rect::from_min_size(
            pos2(right - g.size().x - 16.0, rect.center().y - 9.5),
            vec2(g.size().x + 16.0, 19.0),
        );
        paint_badge(p, br, g, color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// What a setting row says about its value besides the control.
#[derive(Default)]
pub struct RowMarks<'a> {
    /// Not the default (a small red square before the name).
    pub changed: bool,
    /// Changed here and not saved yet.
    pub unsaved: bool,
    /// Takes effect at the next start (a restart icon after the name).
    pub restart: bool,
    /// The value recommended for this PC, when the row's is another: said under the control
    /// with a "Use it" link.
    pub rec: Option<&'a str>,
}

/// A setting: its name and a one-line plain description on the left, the control on the right,
/// a hairline under it and a calm surface under the pointer. Whether "Use it" (the recommended
/// value) was clicked.
pub fn pref_row(
    ui: &mut egui::Ui,
    id: egui::Id,
    title: &str,
    help: &str,
    marks: RowMarks,
    add: impl FnOnce(&mut egui::Ui),
) -> (Response, bool) {
    let last: Option<Rect> = ui.ctx().data(|d| d.get_temp(id));
    let hot = last.is_some_and(|r| ui.rect_contains_pointer(r));
    let ground = ui.painter().add(Shape::Noop);
    let total = ui.available_width();
    let left_w = (total * 0.5).clamp(220.0, 470.0);
    let mut use_rec = false;
    let row = ui.horizontal_top(|ui| {
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(vec2(left_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                if marks.changed {
                    let (r, _) = ui.allocate_exact_size(vec2(7.0, 14.0), Sense::hover());
                    ui.painter()
                        .rect_filled(Rect::from_center_size(r.center(), vec2(7.0, 7.0)), 0.0, BRAND);
                }
                ui.label(RichText::new(title).font(semi(14.0)).color(WHITE));
                if marks.restart {
                    icon_ui(ui, Icon::Restart, 14.0, FAINT).on_hover_text("Takes effect at the next start.");
                }
                if marks.unsaved {
                    badge(ui, "Unsaved", YELLOW);
                }
            });
            if !help.is_empty() {
                ui.add_space(-4.0);
                ui.add(egui::Label::new(RichText::new(help).font(body(12.5)).color(MUTED)).wrap());
            }
            ui.add_space(12.0);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), add);
                if let Some(rec) = marks.rec {
                    ui.add_space(2.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        use_rec = link(ui, "Use it", BRAND_HOT)
                            .on_hover_text("Set this to the value recommended for this PC.")
                            .clicked();
                        ui.label(RichText::new(rec).font(semi(12.0)).color(WHITE));
                        ui.label(RichText::new("Recommended:").font(body(12.0)).color(MUTED));
                    });
                }
                ui.add_space(10.0);
            });
        });
    });
    let r = row.response.rect;
    let full = Rect::from_min_max(r.min, pos2(ui.max_rect().right(), r.bottom()));
    ui.ctx().data_mut(|d| d.insert_temp(id, full));
    if hot {
        ui.painter()
            .set(ground, Shape::rect_filled(full, 0.0, Color32::from_white_alpha(9)));
    }
    ui.painter()
        .hline(full.x_range(), full.bottom(), Stroke::new(1.0, LINE_SUBTLE));
    (row.response, use_rec)
}

// ---------------------------------------------------------------------------
// The ReVIve emblem (its bitmap is read by mark.rs, shared with build.rs's icon).

/// `rect` moved up or down so that its middle is on the middle of the capitals of `words`, a label
/// in the display face at `size` beside it: that face's capitals sit low in their line.
pub fn beside_caps(rect: Rect, words: &Response, size: f32) -> Rect {
    rect.translate(vec2(0.0, words.rect.center().y + size * 0.22 - rect.center().y))
}

/// The brand banner (the emblem, a thin divider, REVIVE with a red VI), shipped inside the
/// launcher: a transparent 1001x200 PNG.
const BANNER_PNG: &[u8] = include_bytes!("../../assets/revive-banner.png");

/// Where the banner's lettering starts, as a share of its width (the tagline lines up there).
pub const BANNER_TEXT_AT: f32 = 0.305;

/// The banner's width to height.
pub const BANNER_ASPECT: f32 = 1001.0 / 200.0;

/// The banner decoded once (none: it did not decode).
fn banner_master(ctx: &egui::Context) -> Option<Arc<image::RgbaImage>> {
    let id = egui::Id::NULL.with("revive-banner-master");
    if let Some(m) = ctx.data(|d| d.get_temp::<Option<Arc<image::RgbaImage>>>(id)) {
        return m;
    }
    let m = image::load_from_memory_with_format(BANNER_PNG, image::ImageFormat::Png)
        .ok()
        .map(|i| Arc::new(i.to_rgba8()));
    ctx.data_mut(|d| d.insert_temp(id, m.clone()));
    m
}

/// Paints the banner into `rect` (fitted, its proportions kept, on whole pixels) from a texture
/// made for exactly the pixels it covers (Lanczos from the master), so that it is crisp at every
/// size and display scale. False when it could not be decoded (the caller draws the text mark).
pub fn paint_banner(painter: &egui::Painter, rect: Rect) -> bool {
    let ctx = painter.ctx();
    let Some(master) = banner_master(ctx) else {
        return false;
    };
    let ppp = ctx.pixels_per_point();
    let (w, h) = if rect.width() / rect.height() > BANNER_ASPECT {
        (rect.height() * BANNER_ASPECT, rect.height())
    } else {
        (rect.width(), rect.width() / BANNER_ASPECT)
    };
    let (pw, ph) = ((w * ppp).round().max(1.0) as u32, (h * ppp).round().max(1.0) as u32);
    let size = vec2(pw as f32, ph as f32) / ppp;
    let corner = pos2(
        (rect.left() * ppp).round() / ppp,
        ((rect.center().y - size.y / 2.0) * ppp).round() / ppp,
    );
    let id = egui::Id::NULL.with(("revive-banner", pw, ph));
    let texture = ctx
        .data_mut(|d| d.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let scaled = image::imageops::resize(master.as_ref(), pw, ph, image::imageops::FilterType::Lanczos3);
            let image = egui::ColorImage::from_rgba_unmultiplied([pw as usize, ph as usize], scaled.as_raw());
            let t = ctx.load_texture("revive-banner", image, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, t.clone()));
            t
        });
    painter.image(
        texture.id(),
        Rect::from_min_size(corner, size),
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    true
}

/// Paints the emblem into `rect`: fitted (keeping its proportions), centred, on whole pixels,
/// from a texture made for exactly the pixels it covers (box-filtered from the master), so that
/// it is sharp at every size and display scale. The textures are kept, one per size.
pub fn paint_mark(painter: &egui::Painter, rect: Rect) {
    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let aspect = crate::mark::LOGO_ASPECT;
    let (w, h) = if rect.width() / rect.height() > aspect {
        (rect.height() * aspect, rect.height())
    } else {
        (rect.width(), rect.width() / aspect)
    };
    let (pw, ph) = ((w * ppp).round().max(1.0) as usize, (h * ppp).round().max(1.0) as usize);
    let size = vec2(pw as f32, ph as f32) / ppp;
    let corner = rect.center() - size / 2.0;
    let corner = pos2((corner.x * ppp).round() / ppp, (corner.y * ppp).round() / ppp);
    let id = egui::Id::NULL.with(("revive-emblem", pw, ph));
    let texture = ctx
        .data_mut(|d| d.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let image = egui::ColorImage::from_rgba_unmultiplied([pw, ph], &crate::mark::logo().scaled(pw, ph));
            let t = ctx.load_texture("revive-emblem", image, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, t.clone()));
            t
        });
    painter.image(
        texture.id(),
        Rect::from_min_size(corner, size),
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// The window icon: the same tile as the executables' icon (mark.rs, drawn by build.rs too).
pub fn window_icon(size: u32) -> egui::IconData {
    egui::IconData {
        rgba: crate::mark::icon_rgba(size),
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
        const SOURCES: [(&str, &str); 27] = [
            ("app.rs", include_str!("app.rs")),
            ("app/chrome.rs", include_str!("app/chrome.rs")),
            ("app/pages.rs", include_str!("app/pages.rs")),
            ("app/play.rs", include_str!("app/play.rs")),
            ("app/settings_page.rs", include_str!("app/settings_page.rs")),
            ("bundle.rs", include_str!("bundle.rs")),
            ("mods.rs", include_str!("mods.rs")),
            ("runs.rs", include_str!("runs.rs")),
            ("saves.rs", include_str!("saves.rs")),
            ("extra.rs", include_str!("extra.rs")),
            ("gamepage.rs", include_str!("gamepage.rs")),
            ("gamesettings.rs", include_str!("gamesettings.rs")),
            ("hw.rs", include_str!("hw.rs")),
            ("gamedata.rs", include_str!("gamedata.rs")),
            // The runtime's settings table: its labels and help are shown on the Game settings tab.
            (
                "vx-game settings.rs",
                include_str!("../../runtime/crates/vx-game/src/settings.rs"),
            ),
            ("main.rs", include_str!("main.rs")),
            ("process.rs", include_str!("process.rs")),
            ("profile.rs", include_str!("profile.rs")),
            ("problems.rs", include_str!("problems.rs")),
            ("recommend.rs", include_str!("recommend.rs")),
            ("report.rs", include_str!("report.rs")),
            ("session.rs", include_str!("session.rs")),
            ("settings.rs", include_str!("settings.rs")),
            ("shortcut.rs", include_str!("shortcut.rs")),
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
        // Corner: outside the rounded tile (clear). Above the emblem: the tile's dark ground.
        // Somewhere white (the emblem's middle) and the brand red (its arms, and the tile's edge).
        assert_eq!(icon.rgba[3], 0);
        assert_eq!(px(32, 6), crate::mark::GROUND);
        let white = (0..64)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .any(|(x, y)| px(x, y).iter().all(|&c| c > 235));
        let red = (0..64)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .any(|(x, y)| px(x, y) == [0xFF, 0x1A, 0x27]);
        assert!(white && red);
    }
}
