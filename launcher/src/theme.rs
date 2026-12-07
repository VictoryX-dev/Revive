//! The launcher's look, VictoryX's own: black, red and white. A flat near-black ground, a
//! black sidebar, solid dark panels; heavy condensed capitals (Impact) for the name, the pages,
//! headings and buttons over Segoe UI; everything that leans leans the same way, as a slash
//! (the mark's own angle): the big button, the picked page, the heading tags, the red bands.
//! White is what is chosen, red is what acts and what is on. No blue, no purple, no gradients.
//! State keeps the in-game overlay's colours: green ready, yellow working, orange attention,
//! red error.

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
/// The window, behind everything.
pub const BG: Color32 = c([11, 11, 12]);
/// The sidebar and the icon's ground.
pub const GRAPH_BG: Color32 = c([3, 3, 3]);
/// A panel (card, dialog).
pub const PANEL: Color32 = c([20, 20, 22]);
/// A panel's outline and the lines between rows.
pub const LINE: Color32 = c([40, 40, 43]);
/// A control at rest (an unchosen choice).
pub const CONTROL: Color32 = c([30, 30, 33]);

// The mark.
pub const BRAND: Color32 = c([226, 18, 36]);
pub const BRAND_HOT: Color32 = c([246, 44, 60]);
pub const BRAND_DEEP: Color32 = c([160, 10, 26]);

// Text.
pub const WHITE: Color32 = c([246, 246, 246]);
/// Light grey: identifiers, unchosen choices.
pub const LILAC: Color32 = c([190, 190, 194]);
pub const MUTED: Color32 = c([150, 150, 155]);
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

/// How far everything leans: x moved per unit of height (the slash).
pub const LEAN: f32 = 0.27;

/// White laid over the ground, `a` of 255: see-through lines and fills.
pub fn veil(a: u8) -> Color32 {
    Color32::from_white_alpha(a)
}

/// Black laid over the ground: fields and logs.
pub fn shade(a: u8) -> Color32 {
    Color32::from_black_alpha(a)
}

/// The display face: the name, pages, headings, buttons and key hints.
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
    v.window_corner_radius = CornerRadius::same(14);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = c([6, 6, 7]);
    v.text_edit_bg_color = Some(c([6, 6, 7]));
    v.faint_bg_color = veil(5);
    v.code_bg_color = GRAPH_BG;
    v.hyperlink_color = WHITE;
    v.warn_fg_color = YELLOW;
    v.error_fg_color = RED;
    v.selection.bg_fill = BRAND_DEEP;
    v.selection.stroke = Stroke::new(1.0, WHITE);
    v.text_cursor.stroke = Stroke::new(2.0, BRAND);
    let r = CornerRadius::same(8);
    let w = &mut v.widgets;
    // Labels, separators, frames.
    w.noninteractive.bg_fill = PANEL;
    w.noninteractive.weak_bg_fill = PANEL;
    w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, c([214, 214, 218]));
    w.noninteractive.corner_radius = r;
    // Buttons at rest: dark, outlined in grey.
    w.inactive.bg_fill = CARD_INSET;
    w.inactive.weak_bg_fill = CARD_INSET;
    w.inactive.bg_stroke = Stroke::new(1.0, CARD_LINE);
    w.inactive.fg_stroke = Stroke::new(1.0, WHITE);
    w.inactive.corner_radius = r;
    // Under the pointer: outlined in white.
    w.hovered.bg_fill = c([40, 40, 44]);
    w.hovered.weak_bg_fill = c([40, 40, 44]);
    w.hovered.bg_stroke = Stroke::new(1.0, WHITE);
    w.hovered.fg_stroke = Stroke::new(1.0, WHITE);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    // Pressed: the red.
    w.active.bg_fill = BRAND;
    w.active.weak_bg_fill = BRAND;
    w.active.bg_stroke = Stroke::new(1.0, BRAND_HOT);
    w.active.fg_stroke = Stroke::new(1.0, WHITE);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.bg_fill = c([40, 40, 44]);
    w.open.weak_bg_fill = c([40, 40, 44]);
    w.open.bg_stroke = Stroke::new(1.0, WHITE);
    w.open.fg_stroke = Stroke::new(1.0, WHITE);
    w.open.corner_radius = r;
    ctx.set_visuals_of(Theme::Dark, v);
    ctx.set_fonts(font_definitions());
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.text_styles.insert(TextStyle::Heading, cond(22.0));
        s.text_styles
            .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Button, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles
            .insert(TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace));
        s.text_styles
            .insert(TextStyle::Small, FontId::new(11.5, FontFamily::Proportional));
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 3.0);
        s.spacing.interact_size.y = 24.0;
        s.spacing.window_margin = Margin::same(18);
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

/// A filled slash-leaning block.
pub fn slab(painter: &egui::Painter, rect: Rect, fill: Color32) {
    painter.add(Shape::convex_polygon(slanted(rect, LEAN), fill, Stroke::NONE));
}

/// The window's ground: flat near-black, and at the top right two red slashes, a wide one
/// and a thin one beside it, cut off by the window's edge (not behind the Play page's large mark).
pub fn paint_ground(ctx: &egui::Context, slashes: bool) {
    let rect = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    p.rect_filled(rect, 0.0, BG);
    if !slashes {
        return;
    }
    let h = 72.0;
    let wide = Rect::from_min_size(pos2(rect.right() - 70.0, rect.top() - 2.0), vec2(110.0, h));
    p.add(Shape::convex_polygon(slanted(wide, 0.9), BRAND, Stroke::NONE));
    let thin = Rect::from_min_size(pos2(rect.right() - 112.0, rect.top() - 2.0), vec2(12.0, h));
    p.add(Shape::convex_polygon(slanted(thin, 0.9), BRAND_DEEP, Stroke::NONE));
}

/// The picked row (under the pointer): a little lighter, a red bar at its left.
pub fn picked_shape(rect: Rect) -> Shape {
    Shape::Vec(vec![
        Shape::rect_filled(rect, 0.0, c([34, 34, 37])),
        Shape::rect_filled(
            Rect::from_min_max(rect.min, pos2(rect.left() + 3.0, rect.bottom())),
            0.0,
            BRAND,
        ),
    ])
}

/// A heading: a small red slash, then the words in the display face.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(1.0);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(4.0, 22.0), Sense::hover());
        ui.painter().rect_filled(rect, 1.0, BRAND);
        ui.add_space(6.0);
        ui.label(RichText::new(text.to_uppercase()).font(cond(22.0)).color(WHITE));
    });
    ui.add_space(2.0);
}

/// A panel around a block of related controls: solid dark, a thin outline, a short red bar
/// along its top at the left.
pub fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let shown = card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
    red_edge(ui, shown.response.rect);
    ui.add_space(12.0);
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_LINE))
        .corner_radius(14)
        .inner_margin(Margin {
            left: 18,
            right: 14,
            top: 11,
            bottom: 12,
        })
}

/// The panel's mark: a short red bar along the top of `rect` at its left, its end cut as a slash.
pub fn red_edge(_ui: &egui::Ui, _rect: Rect) {}

fn top_bar(painter: &egui::Painter, rect: Rect) {
    let (x, y, w, h) = (rect.left(), rect.top(), 64.0_f32.min(rect.width()), 3.0);
    painter.add(Shape::convex_polygon(
        vec![pos2(x, y), pos2(x + w + h, y), pos2(x + w, y + h), pos2(x, y + h)],
        BRAND,
        Stroke::NONE,
    ));
}

/// A dialog's frame: the solid panel, a thin outline, the shadow.
pub fn dialog_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::window(&ctx.global_style())
        .fill(PANEL)
        .stroke(Stroke::new(1.0, c([58, 58, 62])))
        .corner_radius(0)
        .inner_margin(Margin {
            left: 22,
            right: 20,
            top: 16,
            bottom: 16,
        })
}

/// A dialog's title: the mark and the words in the display face over a red line.
pub fn dialog_title(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(36.0, 18.0), Sense::hover());
        paint_mark(ui.painter(), rect);
        ui.add_space(2.0);
        ui.label(RichText::new(text.to_uppercase()).font(cond(24.0)).color(WHITE));
    });
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, BRAND);
    ui.add_space(8.0);
}

/// The panel's red bar on a dialog, once it is shown.
pub fn dialog_edge(ctx: &egui::Context, shown: Option<&Response>) {
    if let Some(r) = shown {
        top_bar(&ctx.layer_painter(r.layer_id), r.rect);
    }
}

/// The big button (PLAY, Import, Save): a white slash with black capitals; red with white
/// ones under the pointer; grey while it cannot be pressed.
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
        let galley = ui.painter().layout_no_wrap(self.text.clone(), cond(self.size), WHITE);
        let size = (galley.size() + vec2(self.size * 1.6, self.size * 0.55)).max(self.min);
        // Room for the lean on both sides.
        let lean = size.y * LEAN / 2.0;
        let (outer, resp) = ui.allocate_exact_size(size + vec2(lean * 2.0, 0.0), Sense::click());
        let rect = outer.shrink2(vec2(lean, 0.0));
        if ui.is_rect_visible(outer) {
            let p = ui.painter();
            let (fill, ink) = if !enabled {
                (c([60, 46, 50]), MUTED)
            } else if resp.is_pointer_button_down_on() {
                (BRAND_DEEP, WHITE)
            } else if resp.hovered() {
                (BRAND_HOT, WHITE)
            } else {
                (BRAND, WHITE)
            };
            p.rect_filled(outer, 10.0, fill);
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

/// Any other button: dark, outlined, its word in the display face.
pub fn button(text: &str) -> egui::Button<'static> {
    button_in(text, WHITE)
}

/// [`button`] with its word in `color` (red for Stop and Cancel).
pub fn button_in(text: &str, color: Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).size(14.5).color(color)).min_size(vec2(0.0, 32.0))
}

/// A small [`button`], as high as the text beside it.
pub fn small(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text).size(13.0).color(WHITE)).small()
}

/// A strip of tabs: each its name in the display face, grey; the one shown white over a red
/// slash under it; under the pointer white. A tab is its name, maybe a count after it, and maybe
/// a coloured dot at its corner. The tab clicked.
pub fn tab_strip(
    ui: &mut egui::Ui,
    tabs: &[(&str, Option<String>, Option<Color32>)],
    active: usize,
    size: f32,
    height: f32,
) -> Option<usize> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        for (i, (name, count, dot)) in tabs.iter().enumerate() {
            let on = i == active;
            let hot_id = ui.make_persistent_id(("tab", *name));
            let was_hot = ui.ctx().data(|d| d.get_temp::<bool>(hot_id)).unwrap_or(false);
            let ink = if on || was_hot { WHITE } else { MUTED };
            let mut job = LayoutJob::default();
            job.append(&name.to_uppercase(), 0.0, egui::TextFormat::simple(cond(size), ink));
            if let Some(n) = count {
                job.append(n, size * 0.35, egui::TextFormat::simple(cond(size * 0.75), FAINT));
            }
            let galley = ui.painter().layout_job(job);
            let w = galley.size().x + 6.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
            ui.ctx().data_mut(|d| d.insert_temp(hot_id, resp.hovered()));
            let p = ui.painter();
            p.galley(pos2(rect.left() + 3.0, rect.top()), galley, ink);
            if on {
                let bar = Rect::from_min_max(
                    pos2(rect.left() + 2.0, rect.bottom() - 4.0),
                    pos2(rect.right() - 2.0, rect.bottom()),
                );
                slab(p, bar, BRAND);
            }
            if let Some(d) = dot {
                p.circle_filled(pos2(rect.right() + 2.0, rect.top() + 5.0), 3.5, *d);
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// The foot's state: a WORD and its state in a small block (here `key` in the block, the block
/// outlined in `color`, filled in it when it is not white).
pub fn key_hint(ui: &mut egui::Ui, word: &str, key: &str, color: Color32) -> Response {
    let wg = ui.painter().layout_no_wrap(word.to_uppercase(), cond(17.0), MUTED);
    let kg = ui.painter().layout_no_wrap(key.to_uppercase(), cond(13.0), WHITE);
    let (gap, box_h): (f32, f32) = (8.0, 20.0);
    let box_w = kg.size().x + 16.0;
    let size = vec2(wg.size().x + gap + box_w, box_h.max(wg.size().y));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.galley(pos2(rect.left(), rect.center().y - wg.size().y / 2.0), wg, MUTED);
    let b = Rect::from_min_size(
        pos2(rect.right() - box_w, rect.center().y - box_h / 2.0),
        vec2(box_w, box_h),
    );
    let fill = if color == WHITE {
        CONTROL
    } else {
        color.gamma_multiply(0.22)
    };
    p.rect_filled(b, 6.0, fill);
    p.rect_stroke(b, 6.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    p.galley(b.center() - kg.size() / 2.0, kg, WHITE);
    resp
}

/// A choice in a list (a drop-down's): under the pointer red with white letters, the chosen
/// one marked with a white slash.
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
        p.rect_filled(rect, 0.0, BRAND);
    } else if selected {
        p.rect_filled(rect, 0.0, c([36, 36, 40]));
    }
    if selected {
        let mark = Rect::from_center_size(pos2(rect.left() + 9.0, rect.center().y), vec2(4.0, 12.0));
        slab(p, mark, WHITE);
    }
    p.galley_with_override_text_color(
        pos2(rect.left() + 20.0, rect.center().y - galley.size().y / 2.0),
        galley,
        WHITE,
    );
    resp
}

/// A thin line across, as under the rows.
pub fn row_line(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, LINE);
}

/// The name as a word mark: VICTORY in white, the X in red, in the display face.
pub fn wordmark(ui: &mut egui::Ui, size: f32) -> Response {
    let mut job = LayoutJob::default();
    job.append("VICTORY", 0.0, egui::TextFormat::simple(cond(size), WHITE));
    job.append("X", 0.0, egui::TextFormat::simple(cond(size), BRAND));
    ui.label(job)
}

// ---------------------------------------------------------------------------
// The Play page's rounded parts: warm dark cards, pills, compact choices.

/// The Play page's cards: a warm near-black.
pub const CARD: Color32 = Color32::from_rgba_premultiplied(22, 22, 25, 205);
/// A card's outline and the lines inside it: white, faint.
pub const CARD_LINE: Color32 = Color32::from_rgba_premultiplied(26, 26, 26, 26);
/// A part inside a card (a row's box, a button): white, fainter.
pub const CARD_INSET: Color32 = Color32::from_rgba_premultiplied(9, 9, 9, 9);

/// A rounded card filling the width it is given.
pub fn round_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    // A faint red light behind its top left, where its title's red bar is.
    let under = ui.painter().add(Shape::Noop);
    let shown = egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, CARD_LINE))
        .corner_radius(14)
        .inner_margin(Margin::symmetric(22, 18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        });
    let r = shown.response.rect;
    let spot = Rect::from_min_size(r.min + vec2(10.0, 10.0), vec2((r.width() * 0.45).min(220.0), 40.0));
    ui.painter().set(
        under,
        egui::epaint::Shadow { offset: [0, 0], blur: 110, spread: 0, color: Color32::from_rgba_unmultiplied(226, 18, 36, 34) }
            .as_shape(spot, CornerRadius::same(20)),
    );
    shown
}

/// A card's title: a red bar, then the words in the display face.
pub fn card_title(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(4.0, 24.0), Sense::hover());
        ui.painter().rect_filled(rect, 1.0, BRAND);
        ui.add_space(6.0);
        ui.label(RichText::new(text.to_uppercase()).font(cond(25.0)).color(WHITE));
    });
    ui.add_space(8.0);
}

/// A state pill: a dot and the words in `color`, rounded, outlined in it.
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32) -> Response {
    let font = FontId::new(13.5, FontFamily::Proportional);
    let g = ui.painter().layout_no_wrap(text.to_uppercase(), font, color);
    let size = vec2(g.size().x + 34.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    glow(p, rect, 6, 20, color.gamma_multiply(0.5));
    p.rect_filled(rect, 6.0, color.gamma_multiply(0.13));
    p.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0, color.gamma_multiply(0.55)),
        egui::StrokeKind::Inside,
    );
    p.circle_filled(pos2(rect.left() + 13.0, rect.center().y), 3.5, color);
    p.galley(pos2(rect.left() + 23.0, rect.center().y - g.size().y / 2.0), g, color);
    resp
}

/// A chip on the poster: an icon and words, rounded, on a dark see-through ground.
pub fn chip(painter: &egui::Painter, at: Pos2, icon: &str, text: &str) -> Rect {
    let font = FontId::new(15.0, FontFamily::Proportional);
    let ig = painter.layout_no_wrap(icon.to_owned(), FontId::new(15.0, FontFamily::Proportional), WHITE);
    let tg = painter.layout_no_wrap(text.to_owned(), font, WHITE);
    let rect = Rect::from_min_size(at, vec2(ig.size().x + tg.size().x + 34.0, 36.0));
    painter.rect_filled(rect, 8.0, Color32::from_black_alpha(150));
    painter.rect_stroke(rect, 8.0, Stroke::new(1.0, veil(46)), egui::StrokeKind::Inside);
    let tx = rect.left() + 13.0 + ig.size().x + 8.0;
    painter.galley(pos2(rect.left() + 13.0, rect.center().y - ig.size().y / 2.0), ig, WHITE);
    painter.galley(pos2(tx, rect.center().y - tg.size().y / 2.0), tg, WHITE);
    rect
}

/// A compact row of choices in a rounded box; the chosen one red. Whether it changed.
pub fn seg<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let font = FontId::new(12.5, FontFamily::Proportional);
    let galleys: Vec<_> = options
        .iter()
        .map(|(_, l)| ui.painter().layout_no_wrap(l.to_uppercase(), font.clone(), WHITE))
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 18.0).collect();
    let size = vec2(widths.iter().sum::<f32>() + 6.0, 30.0);
    let (outer, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_stroke(outer, 6.0, Stroke::new(1.0, CARD_LINE), egui::StrokeKind::Inside);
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
            glow(p, r, 4, 16, Color32::from_rgba_unmultiplied(226, 18, 36, 130));
            p.rect_filled(r, 4.0, BRAND);
        } else if resp.hovered() {
            p.rect_filled(r, 4.0, veil(14));
        }
        let ink = if on || resp.hovered() { WHITE } else { MUTED };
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
// The city at dusk: the Play page's picture and the sidebar's foot. Drawn, not an image: a red
// sun cut by dark bands, a skyline of towers with a few lit windows, palms in front, all in the
// black, red and white. The same `seed` gives the same city.

/// A small deterministic random source (an LCG): the same city every frame.
struct Dice(u32);

impl Dice {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

/// The city into `rect`; `fade` the share of its width at the left where it fades into the
/// ground (for text over it).
pub fn paint_city(painter: &egui::Painter, rect: Rect, seed: u32, fade: f32) {
    let p = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let (w, h) = (rect.width(), rect.height());
    let base = rect.bottom();
    // The sun: right of the middle, its lower part behind the towers, cut by bands that thicken
    // towards the horizon.
    let r = (h * 0.42).min(w * 0.17);
    let sun = pos2(rect.left() + w * 0.72, base - h * 0.40);
    p.circle_filled(sun, r, BRAND);
    let mut y = sun.y - r * 0.5;
    let mut gap = r * 0.035;
    while y < sun.y + r {
        p.rect_filled(
            Rect::from_min_max(pos2(sun.x - r - 1.0, y), pos2(sun.x + r + 1.0, y + gap)),
            0.0,
            BG,
        );
        y += gap + r * 0.11;
        gap *= 1.35;
    }
    let mut d = Dice(seed.wrapping_mul(2_654_435_761) | 1);
    // Back towers: taller, a little lighter, few windows.
    let back = c([24, 24, 27]);
    let front = c([15, 15, 17]);
    for (layer, color, tall, lit) in [(0, back, (0.22, 0.62), 0.035), (1, front, (0.1, 0.36), 0.06)] {
        let mut x = rect.left() - d.range(0.0, 20.0);
        while x < rect.right() {
            let bw = d.range(16.0, 44.0) * if layer == 0 { 1.0 } else { 1.3 };
            let bh = h * d.range(tall.0, tall.1);
            let top = base - bh;
            let tower = Rect::from_min_max(pos2(x, top), pos2(x + bw, base));
            p.rect_filled(tower, 0.0, color);
            // A spire or a stepped top on some.
            if layer == 0 && d.next() < 0.3 {
                let sw = bw * 0.12;
                p.rect_filled(
                    Rect::from_min_max(
                        pos2(x + bw / 2.0 - sw / 2.0, top - h * 0.1),
                        pos2(x + bw / 2.0 + sw / 2.0, top),
                    ),
                    0.0,
                    color,
                );
                p.circle_filled(pos2(x + bw / 2.0, top - h * 0.1), 1.6, BRAND);
            } else if d.next() < 0.35 {
                p.rect_filled(
                    Rect::from_min_max(pos2(x + bw * 0.2, top - h * 0.05), pos2(x + bw * 0.8, top)),
                    0.0,
                    color,
                );
            }
            // Windows: a grid, a few lit, white or red.
            let (ww, wh, step_x, step_y) = (2.4, 3.2, 6.0, 8.0);
            let mut wy = top + 6.0;
            while wy + wh < base - 4.0 {
                let mut wx = x + 4.0;
                while wx + ww < x + bw - 3.0 {
                    let roll = d.next();
                    if roll < lit {
                        let col = if roll < lit * 0.25 { BRAND_HOT } else { veil(150) };
                        p.rect_filled(Rect::from_min_size(pos2(wx, wy), vec2(ww, wh)), 0.0, col);
                    }
                    wx += step_x;
                }
                wy += step_y;
            }
            x += bw + d.range(1.0, 6.0);
        }
    }
    // Palms in front: a curved trunk and fronds, black.
    let palms = ((w / 260.0).round() as usize).clamp(1, 4);
    for i in 0..palms {
        let px = rect.left() + w * (0.42 + 0.55 * (i as f32 + d.range(0.1, 0.6)) / palms as f32);
        let ph = h * d.range(0.55, 0.8);
        let lean = d.range(-0.18, 0.18) * ph;
        let pts: Vec<Pos2> = (0..=8)
            .map(|k| {
                let t = k as f32 / 8.0;
                pos2(px + lean * t * t, base - ph * t)
            })
            .collect();
        let crown = *pts.last().unwrap_or(&pos2(px, base));
        p.add(Shape::line(pts, Stroke::new(3.2, GRAPH_BG)));
        for k in 0..7 {
            let a = -std::f32::consts::PI * (0.08 + 0.84 * k as f32 / 6.0);
            let len = ph * d.range(0.28, 0.38);
            let dir = vec2(a.cos(), a.sin());
            // Each frond droops: its end below its middle.
            let mid = crown + dir * len * 0.55 + vec2(0.0, -len * 0.06);
            let end = crown + dir * len + vec2(0.0, len * 0.32);
            let side = vec2(-dir.y, dir.x) * (len * 0.07);
            p.add(Shape::convex_polygon(
                vec![crown, mid + side, end],
                GRAPH_BG,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![crown, end, mid - side],
                GRAPH_BG,
                Stroke::NONE,
            ));
        }
    }
    // The ground line.
    p.rect_filled(
        Rect::from_min_max(pos2(rect.left(), base - 2.0), pos2(rect.right(), base)),
        0.0,
        BRAND_DEEP,
    );
    // The fade into the ground at the left, for the text over it.
    if fade > 0.0 {
        let fw = w * fade;
        let solid = Rect::from_min_max(rect.min, pos2(rect.left() + fw * 0.55, rect.bottom()));
        p.rect_filled(solid, 0.0, BG);
        let ramp = Rect::from_min_max(pos2(solid.right(), rect.top()), pos2(rect.left() + fw, rect.bottom()));
        let mut m = egui::Mesh::default();
        let clear = Color32::from_rgba_premultiplied(0, 0, 0, 0);
        m.colored_vertex(ramp.left_top(), BG);
        m.colored_vertex(ramp.right_top(), clear);
        m.colored_vertex(ramp.left_bottom(), BG);
        m.colored_vertex(ramp.right_bottom(), clear);
        m.add_triangle(0, 1, 2);
        m.add_triangle(1, 3, 2);
        p.add(Shape::mesh(m));
    }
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
        const SOURCES: [(&str, &str); 18] = [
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
        assert_eq!(px(0, 0), [3, 3, 3]);
        let white = (0..64)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .any(|(x, y)| px(x, y) == [246, 246, 246]);
        let red = (0..64)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .any(|(x, y)| px(x, y) == [226, 18, 36]);
        assert!(white && red);
    }
}

/// A soft glow of `color` around `rect` (its corners `radius`), `blur` wide: drawn before what
/// glows. Light: a little red of the mark seen through the dark.
pub fn glow(painter: &egui::Painter, rect: Rect, radius: u8, blur: u8, color: Color32) {
    let shadow = egui::epaint::Shadow { offset: [0, 0], blur, spread: 0, color };
    painter.add(shadow.as_shape(rect, CornerRadius::same(radius)));
}

/// The ambient light behind the page: faint red glows at the top left and towards the foot,
/// as of lights off the screen.
pub fn paint_ambient(ctx: &egui::Context) {
    let r = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    let red = |a: u8| Color32::from_rgba_unmultiplied(226, 18, 36, a);
    radial(&p, pos2(r.left() + 140.0, r.top() + 40.0), vec2(320.0, 220.0), red(60));
    radial(&p, pos2(r.left() + r.width() * 0.4, r.bottom() - 120.0), vec2(r.width() * 0.45, 300.0), red(46));
    radial(&p, pos2(r.right() - 60.0, r.top() + r.height() * 0.55), vec2(260.0, r.height() * 0.5), red(30));
}

/// A round glow of `color` at `c`, `r` its radii, fading out to nothing at its edge.
pub fn radial(painter: &egui::Painter, c: Pos2, r: Vec2, color: Color32) {
    let n = 64u32;
    let mut m = egui::Mesh::default();
    m.colored_vertex(c, color);
    let rings = [(0.35, color.gamma_multiply(0.62)), (0.7, color.gamma_multiply(0.22)), (1.0, Color32::TRANSPARENT)];
    for (k, col) in rings {
        for i in 0..n {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            m.colored_vertex(c + vec2(a.cos() * r.x * k, a.sin() * r.y * k), col);
        }
    }
    for i in 0..n {
        let j = (i + 1) % n;
        m.add_triangle(0, 1 + i, 1 + j);
        for ring in 0..2 {
            let (a, b) = (1 + ring * n, 1 + (ring + 1) * n);
            m.add_triangle(a + i, b + i, a + j);
            m.add_triangle(a + j, b + i, b + j);
        }
    }
    painter.add(Shape::mesh(m));
}
