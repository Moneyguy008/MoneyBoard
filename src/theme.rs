use egui::{Color32, FontFamily, FontId, Rounding, Stroke};

pub const BG: Color32 = Color32::from_rgb(10, 12, 14);
pub const PANEL: Color32 = Color32::from_rgb(17, 20, 23);
pub const CARD: Color32 = Color32::from_rgb(24, 28, 32);
pub const CARD_HI: Color32 = Color32::from_rgb(32, 37, 42);
pub const LINE: Color32 = Color32::from_rgb(40, 46, 52);
pub const TEXT: Color32 = Color32::from_rgb(236, 240, 243);
pub const DIM: Color32 = Color32::from_rgb(132, 143, 153);
pub const FAINT: Color32 = Color32::from_rgb(74, 83, 92);
pub const GREEN: Color32 = Color32::from_rgb(52, 222, 128);
pub const GREEN_DARK: Color32 = Color32::from_rgb(22, 92, 56);
pub const GOLD: Color32 = Color32::from_rgb(255, 196, 64);
pub const RED: Color32 = Color32::from_rgb(255, 86, 96);
pub const BLUE: Color32 = Color32::from_rgb(96, 165, 255);
pub const ON_ACCENT: Color32 = Color32::from_rgb(6, 22, 13);

pub const PAD_COLORS: [[u8; 3]; 8] = [
    [52, 222, 128],
    [255, 196, 64],
    [96, 165, 255],
    [255, 112, 166],
    [176, 128, 255],
    [255, 145, 77],
    [64, 224, 208],
    [255, 86, 96],
];

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn load_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let win = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let read = |f: &str| std::fs::read(format!(r"{win}\Fonts\{f}")).ok();
    let mut bold_chain: Vec<String> = Vec::new();
    if let Some(b) = read("segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(b));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
    }
    if let Some(b) = read("seguisb.ttf").or_else(|| read("segoeuib.ttf")) {
        fonts.font_data.insert("segoe-bold".into(), egui::FontData::from_owned(b));
        bold_chain.push("segoe-bold".into());
    }
    if let Some(b) = read("seguisym.ttf") {
        fonts.font_data.insert("segoe-sym".into(), egui::FontData::from_owned(b));
        fonts.families.entry(FontFamily::Proportional).or_default().push("segoe-sym".into());
    }
    // bold family falls back to the regular chain (emoji etc.)
    let regular = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    bold_chain.extend(regular);
    fonts.families.insert(FontFamily::Name("bold".into()), bold_chain);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
    load_fonts(ctx);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.extreme_bg_color = Color32::from_rgb(13, 15, 18);
    v.faint_bg_color = CARD;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = GREEN_DARK;
    v.selection.stroke = Stroke::new(1.0, GREEN);
    v.hyperlink_color = GREEN;
    v.window_rounding = Rounding::same(16.0);
    v.menu_rounding = Rounding::same(10.0);
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_shadow = egui::epaint::Shadow { offset: egui::vec2(0.0, 12.0), blur: 40.0, spread: 0.0, color: Color32::from_black_alpha(160) };
    v.popup_shadow = egui::epaint::Shadow { offset: egui::vec2(0.0, 6.0), blur: 20.0, spread: 0.0, color: Color32::from_black_alpha(140) };
    let r = Rounding::same(9.0);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.rounding = r;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.inactive.bg_fill = CARD_HI;
    v.widgets.inactive.weak_bg_fill = CARD_HI;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.bg_fill = Color32::from_rgb(42, 49, 56);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(42, 49, 56);
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.active.bg_fill = Color32::from_rgb(50, 58, 66);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(50, 58, 66);
    v.widgets.active.bg_stroke = Stroke::NONE;
    v.slider_trailing_fill = true;
    ctx.set_visuals(v);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 7.0);
    style.spacing.slider_width = 180.0;
    style.spacing.interact_size.y = 28.0;
    style.spacing.window_margin = egui::Margin::same(20.0);
    use egui::TextStyle;
    style.text_styles = [
        (TextStyle::Heading, bold(22.0)),
        (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(14.5, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into();
    ctx.set_style(style);
}

pub fn accent_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(egui::RichText::new(text).font(bold(14.5)).color(ON_ACCENT)).fill(GREEN).rounding(Rounding::same(10.0)))
}

pub fn ghost_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(egui::RichText::new(text).color(TEXT)).fill(CARD_HI).rounding(Rounding::same(10.0)))
}

pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(title.to_uppercase()).font(bold(11.0)).color(DIM));
    ui.add_space(2.0);
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::none().fill(CARD).rounding(Rounding::same(14.0)).inner_margin(egui::Margin::same(14.0))
}

/// Dim everything behind a modal.
pub fn backdrop(ctx: &egui::Context) {
    let screen = ctx.screen_rect();
    ctx.layer_painter(egui::LayerId::new(egui::Order::PanelResizeLine, egui::Id::new("backdrop"))).rect_filled(screen, Rounding::ZERO, Color32::from_black_alpha(170));
}

/// Little pill with a colored dot.
pub fn pill(ui: &mut egui::Ui, text: &str, dot: Color32, fill: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::new(13.0, FontFamily::Proportional), TEXT);
    let size = egui::vec2(galley.size().x + 34.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::same(15.0), if resp.hovered() { CARD_HI } else { fill });
    p.circle_filled(egui::pos2(rect.left() + 15.0, rect.center().y), 4.5, dot);
    p.galley(egui::pos2(rect.left() + 26.0, rect.center().y - galley.size().y / 2.0), galley, TEXT);
    resp
}
