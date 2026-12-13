//! The launcher's look, Project ReVIve's own: black, red and white.
//!
//! Flat near-black ground (`#0B0B0C`), black sidebar (`#030303`), solid dark cards (`#141416`),
//! hairline dividers (`#28282B`), and brand red (`#FF1A27`). Impact and slanted slash geometry
//! are reserved strictly for the brand mark, the primary PLAY CTA, and the active navigation
//! indicator. Everything else uses crisp Segoe UI with clear weight and contrast steps.
//! No blue, no purple, no chrome gradients. State keeps the in-game overlay's colours:
//! green ready, yellow working, orange attention, red error.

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
pub const RADIUS_SM: f32 = 7.0;
pub const RADIUS_MD: f32 = 12.0;
pub const RADIUS_LG: f32 = 16.0;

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

/// The display face (Impact): reserved for the brand wordmark and primary PLAY CTA.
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
    v.menu_corner_radius = CornerRadius::same(8);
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

/// The window's ground: calm, flat near-black (#0B0B0C).
pub fn paint_ground(ctx: &egui::Context, _slashes: bool) {
    let rect = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    p.rect_filled(rect, 0.0, BG);
}

/// The hovered row inside a settings card: subtle lifted surface, rounded corners.
pub fn picked_shape(rect: Rect) -> Shape {
    Shape::rect_filled(rect, CornerRadius::same(RADIUS_SM as u8), SURFACE)
}

/// A card section heading: crisp Segoe UI Semibold, sentence case.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(semi(16.0)).color(WHITE));
    ui.add_space(2.0);
}

/// A small uppercase category eyebrow for grouping rows inside a card.
pub fn section_eyebrow(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text.to_uppercase()).font(semi(11.0)).color(FAINT));
    ui.add_space(2.0);
}

/// A clean card around a block of related controls: `#141416` fill, hairline `LINE` border,
/// generous padding, and consistent `10px` radius.
pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    ui.add_space(14.0);
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(CornerRadius::same(RADIUS_MD as u8))
        .inner_margin(Margin::symmetric(22, 18))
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

/// Primary action button (Save, Import, Zip logs): brand red, rounded, crisp semibold text.
pub fn primary(text: &str, size: f32) -> Primary {
    Primary {
        text: text.to_owned(),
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
        let font_size = (self.size * 0.8).clamp(13.0, 16.0);
        let galley = ui.painter().layout_no_wrap(self.text.clone(), semi(font_size), WHITE);
        let size = (galley.size() + vec2(28.0, 12.0))
            .max(vec2(0.0, CONTROL_H + 2.0))
            .max(self.min);
        let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            let (fill, ink) = if !enabled {
                (c([36, 36, 40]), FAINT)
            } else if resp.is_pointer_button_down_on() {
                (BRAND_DEEP, WHITE)
            } else if resp.hovered() {
                (BRAND_HOT, WHITE)
            } else {
                (BRAND, WHITE)
            };
            p.rect_filled(rect, RADIUS_SM, fill);
            p.galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, ink);
        }
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &self.text));
        if enabled {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        }
    }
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
                    pos2(rect.left(), rect.bottom() - 2.5),
                    pos2(rect.right(), rect.bottom()),
                );
                p.rect_filled(bar, 1.0, BRAND);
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

/// The name as a word mark: REVIVE in white with its middle V and I in the red, in Impact.
pub fn wordmark(ui: &mut egui::Ui, size: f32) -> Response {
    let mut job = LayoutJob::default();
    for (part, color) in [("RE", WHITE), ("VI", BRAND), ("VE", WHITE)] {
        let mut f = egui::TextFormat::simple(cond(size), color);
        f.extra_letter_spacing = size * 0.05;
        job.append(part, 0.0, f);
    }
    ui.label(job)
}

/// A rounded card filling the width it is given (unified with `card`).
pub fn round_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    })
}

/// A card's title: crisp Segoe UI Semibold, sentence case.
pub fn card_title(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(semi(15.5)).color(WHITE));
    ui.add_space(8.0);
}

/// A compact status pill: a dot and clean text in `color`, rounded.
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32) -> Response {
    let font = semi(12.0);
    let g = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let size = vec2(g.size().x + 28.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let bg_alpha = if resp.hovered() { 0.20 } else { 0.12 };
    p.rect_filled(rect, RADIUS_SM, color.gamma_multiply(bg_alpha));
    p.rect_stroke(
        rect,
        RADIUS_SM,
        Stroke::new(1.0, color.gamma_multiply(0.45)),
        egui::StrokeKind::Inside,
    );
    p.circle_filled(pos2(rect.left() + 11.0, rect.center().y), 3.0, color);
    p.galley(pos2(rect.left() + 20.0, rect.center().y - g.size().y / 2.0), g, color);
    resp
}

/// A small rounded badge for inline row status (Modified, Overridden, Active).
pub fn badge(ui: &mut egui::Ui, text: &str, color: Color32) {
    let g = ui.painter().layout_no_wrap(text.to_owned(), semi(11.0), color);
    let size = vec2(g.size().x + 14.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 10.0, color.gamma_multiply(0.14));
    p.rect_stroke(
        rect,
        10.0,
        Stroke::new(1.0, color.gamma_multiply(0.4)),
        egui::StrokeKind::Inside,
    );
    p.galley(rect.center() - g.size() / 2.0, g, color);
}

/// A modern segmented control backed by `&[&str]` labels and an active index (`usize`).
/// Returns `Some(new_index)` when the user clicks a different option.
pub fn seg_labels(ui: &mut egui::Ui, active: Option<usize>, labels: &[String]) -> Option<usize> {
    let font = semi(12.0);
    let galleys: Vec<_> = labels
        .iter()
        .map(|l| ui.painter().layout_no_wrap(l.clone(), font.clone(), WHITE))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| (g.size().x + 18.0).max(38.0)).collect();
    let size = vec2(widths.iter().sum::<f32>() + 6.0, CONTROL_H);
    let (outer, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(outer, RADIUS_SM, c([13, 13, 15]));
    ui.painter()
        .rect_stroke(outer, RADIUS_SM, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
    let mut x = outer.left() + 3.0;
    let mut picked = None;
    for (i, (g, w)) in galleys.into_iter().zip(widths).enumerate() {
        let r = Rect::from_min_size(pos2(x, outer.top() + 3.0), vec2(w, outer.height() - 6.0));
        let resp = ui.interact(
            r,
            ui.make_persistent_id(("seg-l", i, outer.left() as i32, outer.top() as i32)),
            Sense::click(),
        );
        let on = active == Some(i);
        let p = ui.painter();
        if on {
            p.rect_filled(r, 5.0, WHITE);
        } else if resp.hovered() {
            p.rect_filled(r, 5.0, CONTROL_HOVER);
        }
        let ink = if on {
            INK
        } else if resp.hovered() {
            WHITE
        } else {
            MUTED
        };
        p.galley_with_override_text_color(r.center() - g.size() / 2.0, g, ink);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
            picked = Some(i);
        }
        x += w;
    }
    picked
}

/// A modern stepped slider for discrete choices (e.g. sharpening, exposure, HUD scale).
/// `index` is `0..count` (or `None` for Auto/Default); returns `Some(new_index)` when dragged/clicked.
pub fn stepped_slider(
    ui: &mut egui::Ui,
    id: egui::Id,
    index: usize,
    count: usize,
    value_label: &str,
) -> Option<usize> {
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
            p.circle_stroke(pos2(knob_x, rect.center().y), r + 2.0, Stroke::new(1.5, BRAND.gamma_multiply(0.5)));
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

/// A compact segmented control: dark well with hairline border; the selected choice is crisp
/// white with dark ink so brand red stays reserved for primary actions and active states.
pub fn seg<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let font = semi(12.0);
    let galleys: Vec<_> = options
        .iter()
        .map(|(_, l)| ui.painter().layout_no_wrap((*l).to_owned(), font.clone(), WHITE))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| (g.size().x + 18.0).max(36.0)).collect();
    let size = vec2(widths.iter().sum::<f32>() + 6.0, CONTROL_H);
    let (outer, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(outer, RADIUS_SM, c([14, 14, 16]));
    ui.painter()
        .rect_stroke(outer, RADIUS_SM, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
    let mut x = outer.left() + 3.0;
    let mut changed = false;
    for ((v, _), (g, w)) in options.iter().zip(galleys.into_iter().zip(widths)) {
        let r = Rect::from_min_size(pos2(x, outer.top() + 3.0), vec2(w, outer.height() - 6.0));
        let resp = ui.interact(
            r,
            ui.make_persistent_id(("seg", x as i32, outer.top() as i32)),
            Sense::click(),
        );
        let on = *value == *v;
        let p = ui.painter();
        if on {
            p.rect_filled(r, 4.0, WHITE);
        } else if resp.hovered() {
            p.rect_filled(r, 4.0, CONTROL_HOVER);
        }
        let ink = if on {
            INK
        } else if resp.hovered() {
            WHITE
        } else {
            MUTED
        };
        p.galley_with_override_text_color(r.center() - g.size() / 2.0, g, ink);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !on {
            *value = *v;
            changed = true;
        }
        x += w;
    }
    changed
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

/// A rectangle shaded from `left` to `right`.
pub fn gradient_h(painter: &egui::Painter, rect: Rect, left: Color32, right: Color32) {
    painter.add(gradient_shape(rect, left, right));
}

pub fn gradient_shape(rect: Rect, left: Color32, right: Color32) -> Shape {
    let mut m = egui::Mesh::default();
    m.colored_vertex(rect.left_top(), left);
    m.colored_vertex(rect.right_top(), right);
    m.colored_vertex(rect.left_bottom(), left);
    m.colored_vertex(rect.right_bottom(), right);
    m.add_triangle(0, 1, 2);
    m.add_triangle(1, 3, 2);
    Shape::mesh(m)
}

// ---------------------------------------------------------------------------
// The ReVIve emblem (its bitmap is read by mark.rs, shared with build.rs's icon).

/// `rect` moved up or down so that its middle is on the middle of the capitals of `words`, a label
/// in the display face at `size` beside it: that face's capitals sit low in their line.
pub fn beside_caps(rect: Rect, words: &Response, size: f32) -> Rect {
    rect.translate(vec2(0.0, words.rect.center().y + size * 0.22 - rect.center().y))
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
        const SOURCES: [(&str, &str); 19] = [
            ("app.rs", include_str!("app.rs")),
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
