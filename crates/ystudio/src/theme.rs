//! Fluent (Windows 11) design tokens, fonts and small reusable widgets.
//!
//! Colours follow the WinUI theme resources: a Mica base behind the navigation
//! pane, a layer surface for page content, cards on top, and the system
//! signal colours for success, caution, critical and informational states.
//! Geometry follows Windows 11: 4 px for in-page controls, 8 px for overlays.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, Response, RichText, Shadow, Stroke, Theme, Ui, WidgetText, vec2};
use ystudio_core::lint::Severity;
use ystudio_core::results::Verdict;

pub struct Palette {
    /// Mica base: window background behind the navigation pane and status bar.
    pub base: Color32,
    /// Layer: the content area that holds pages.
    pub layer: Color32,
    pub card: Color32,
    pub card_stroke: Color32,
    pub divider: Color32,
    pub control: Color32,
    pub control_hover: Color32,
    pub control_pressed: Color32,
    pub control_stroke: Color32,
    /// Check boxes, radio buttons and slider rails.
    pub control_alt: Color32,
    pub text_input: Color32,
    pub subtle_hover: Color32,
    pub subtle_pressed: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_pressed: Color32,
    pub on_accent: Color32,
    pub accent_text: Color32,
    /// Tint behind accent-coloured text, e.g. numbered badges.
    pub accent_bg: Color32,
    pub overlay: Color32,
    pub overlay_stroke: Color32,
    pub success: Color32,
    pub success_bg: Color32,
    pub caution: Color32,
    pub caution_bg: Color32,
    pub critical: Color32,
    pub critical_bg: Color32,
    pub info: Color32,
    pub info_bg: Color32,
    pub neutral: Color32,
    pub neutral_bg: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub const DARK: Palette = Palette {
    base: hex(0x202020),
    layer: hex(0x272727),
    card: hex(0x2C2C2C),
    card_stroke: hex(0x1C1C1C),
    divider: hex(0x383838),
    control: hex(0x353535),
    control_hover: hex(0x3C3C3C),
    control_pressed: hex(0x2F2F2F),
    control_stroke: hex(0x424242),
    control_alt: hex(0x1F1F1F),
    text_input: hex(0x2F2F2F),
    subtle_hover: hex(0x2D2D2D),
    subtle_pressed: hex(0x292929),
    text: hex(0xFFFFFF),
    text_secondary: hex(0xC5C5C5),
    accent: hex(0xFE700A),
    accent_hover: hex(0xE8670A),
    accent_pressed: hex(0xD05E0C),
    on_accent: hex(0x000000),
    accent_text: hex(0xFE700A),
    accent_bg: hex(0x3A2614),
    overlay: hex(0x2C2C2C),
    overlay_stroke: hex(0x454545),
    success: hex(0x6CCB5F),
    success_bg: hex(0x393D1B),
    caution: hex(0xFCE100),
    caution_bg: hex(0x433519),
    critical: hex(0xFF99A4),
    critical_bg: hex(0x442726),
    info: hex(0x60CDFF),
    info_bg: hex(0x1E3646),
    neutral: hex(0x9D9D9D),
    neutral_bg: hex(0x333333),
};

pub const LIGHT: Palette = Palette {
    base: hex(0xF3F3F3),
    layer: hex(0xF9F9F9),
    card: hex(0xFFFFFF),
    card_stroke: hex(0xE5E5E5),
    divider: hex(0xE5E5E5),
    control: hex(0xFEFEFE),
    control_hover: hex(0xF6F6F6),
    control_pressed: hex(0xF0F0F0),
    control_stroke: hex(0xD9D9D9),
    control_alt: hex(0xF3F3F3),
    text_input: hex(0xFFFFFF),
    subtle_hover: hex(0xEAEAEA),
    subtle_pressed: hex(0xEDEDED),
    text: hex(0x1A1A1A),
    text_secondary: hex(0x5F5F5F),
    accent: hex(0xC15101),
    accent_hover: hex(0xAD4901),
    accent_pressed: hex(0x9E4301),
    on_accent: hex(0xFFFFFF),
    accent_text: hex(0xAD4901),
    accent_bg: hex(0xFFE8D6),
    overlay: hex(0xFFFFFF),
    overlay_stroke: hex(0xDDDDDD),
    success: hex(0x0F7B0F),
    success_bg: hex(0xDFF6DD),
    caution: hex(0x9D5D00),
    caution_bg: hex(0xFFF4CE),
    critical: hex(0xC42B1C),
    critical_bg: hex(0xFDE7E9),
    info: hex(0x005FB8),
    info_bg: hex(0xE5F0FA),
    neutral: hex(0x5F5F5F),
    neutral_bg: hex(0xEBEBEB),
};

static DARK_MODE: AtomicBool = AtomicBool::new(true);

pub fn palette() -> &'static Palette {
    if DARK_MODE.load(Ordering::Relaxed) { &DARK } else { &LIGHT }
}

pub fn green() -> Color32 {
    palette().success
}
pub fn red() -> Color32 {
    palette().critical
}
pub fn amber() -> Color32 {
    palette().caution
}
pub fn blue() -> Color32 {
    palette().info
}
pub fn grey() -> Color32 {
    palette().neutral
}
pub fn accent() -> Color32 {
    palette().accent_text
}

/// The background that pairs with a signal colour, for badges and info bars.
pub fn signal_bg(color: Color32) -> Color32 {
    let p = palette();
    [(p.success, p.success_bg), (p.caution, p.caution_bg), (p.critical, p.critical_bg), (p.info, p.info_bg), (p.neutral, p.neutral_bg), (p.accent_text, p.accent_bg)]
        .into_iter()
        .find(|(fg, _)| *fg == color)
        .map(|(_, bg)| bg)
        .unwrap_or_else(|| color.gamma_multiply(0.18))
}

/// Segoe Fluent Icons code points (shared with Segoe MDL2 Assets on Windows 10).
pub mod icon {
    pub const HOME: &str = "\u{E80F}";
    pub const LIBRARY: &str = "\u{E8F1}";
    pub const EDIT: &str = "\u{E70F}";
    pub const CODE: &str = "\u{E943}";
    pub const CHECKLIST: &str = "\u{E9D5}";
    pub const ROBOT: &str = "\u{E99A}";
    pub const INBOX: &str = "\u{E8C3}";
    pub const PHOTO: &str = "\u{E91B}";
    pub const BOOK: &str = "\u{E736}";
    pub const UPLOAD: &str = "\u{E898}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const CONSOLE: &str = "\u{E756}";
    pub const CLOCK: &str = "\u{E823}";
    /// Segoe Fluent Icons has no hammer; [`super::nav_item`] draws this one.
    pub const HAMMER: &str = "hammer";
    pub const CHAT: &str = "\u{E8BD}";
    pub const CLOSE: &str = "\u{E711}";
    pub const ADD: &str = "\u{E710}";
    pub const MORE: &str = "\u{E712}";
    pub const DELETE: &str = "\u{E74D}";
    pub const ERROR: &str = "\u{EA39}";
    pub const CHECK: &str = "\u{E73E}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const REMOVE: &str = "\u{E738}";
    pub const REPAIR: &str = "\u{E90F}";
    pub const SEARCH: &str = "\u{E721}";
    pub const REFRESH: &str = "\u{E895}";
    pub const STOP: &str = "\u{E71A}";
    pub const SEND: &str = "\u{E724}";
    pub const ATTACH: &str = "\u{E723}";
}

/// Yardstick brand artwork (assets/branding), embedded in the binary.
pub mod brand {
    use std::sync::OnceLock;

    use eframe::egui::{self, Response, Ui, vec2};

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum Art {
        /// The drone carrying a checked box.
        Mark,
        /// The two-tone "yardstick" logotype.
        Wordmark,
    }

    /// Brand orange is `#FE700A`; the palette's `accent` uses it in dark mode and
    /// a darker shade of the same hue in light mode, for text contrast.
    const ICON_PNG: &[u8] = include_bytes!("../../../assets/branding/icon-256.png");

    fn png(art: Art, dark: bool) -> &'static [u8] {
        match (art, dark) {
            (Art::Mark, true) => include_bytes!("../../../assets/branding/mark-dark.png"),
            (Art::Mark, false) => include_bytes!("../../../assets/branding/mark-light.png"),
            (Art::Wordmark, true) => include_bytes!("../../../assets/branding/wordmark-dark.png"),
            (Art::Wordmark, false) => include_bytes!("../../../assets/branding/wordmark-light.png"),
        }
    }

    /// Decoded once, with premultiplied alpha so resampling doesn't pull in the
    /// colour of transparent pixels (dark fringes around light artwork).
    fn source(art: Art, dark: bool) -> &'static image::RgbaImage {
        static CELLS: [OnceLock<image::RgbaImage>; 4] = [const { OnceLock::new() }; 4];
        let slot = (art as usize) * 2 + dark as usize;
        CELLS[slot].get_or_init(|| {
            let mut img = image::load_from_memory(png(art, dark)).map(|i| i.to_rgba8()).unwrap_or_else(|_| image::RgbaImage::new(1, 1));
            for p in img.pixels_mut() {
                let a = p[3] as u16;
                for c in 0..3 {
                    p[c] = ((p[c] as u16 * a + 127) / 255) as u8;
                }
            }
            img
        })
    }

    /// Paints `art` at `height` points for the current theme. The artwork is
    /// resampled on the CPU to the exact device pixel size (and cached), so it
    /// stays sharp on both renderers, which don't generate mipmaps.
    pub fn image(ui: &mut Ui, art: Art, height: f32, label: &str) -> Response {
        let dark = ui.visuals().dark_mode;
        let src = source(art, dark);
        let size = vec2((height * src.width() as f32 / src.height() as f32).round(), height);
        let ppp = ui.ctx().pixels_per_point();
        let (w, h) = (((size.x * ppp).round() as u32).max(1), ((size.y * ppp).round() as u32).max(1));
        let id = egui::Id::unique(("brand-art", art, dark, w, h));
        let tex = ui.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
            let scaled = image::imageops::resize(src, w, h, image::imageops::FilterType::Lanczos3);
            let ci = egui::ColorImage::from_rgba_premultiplied([w as usize, h as usize], scaled.as_raw());
            let tex = ui.ctx().load_texture(format!("brand-{w}x{h}"), ci, egui::TextureOptions::LINEAR);
            ui.ctx().data_mut(|d| d.insert_temp(id, tex.clone()));
            tex
        });
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, label));
        egui::Image::new((tex.id(), size)).paint_at(ui, rect);
        resp
    }

    /// The app icon for the window title bar and taskbar.
    pub fn window_icon() -> Option<egui::IconData> {
        let img = image::load_from_memory(ICON_PNG).ok()?.to_rgba8();
        Some(egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() })
    }
}

/// Family names registered by [`install_fonts`].
pub const SEMIBOLD: &str = "semibold";
pub const ICONS: &str = "icons";
/// Text and monospace for prose with code in it (see [`inline_code_scope`]):
/// the same fonts, moved up and down so their baselines meet.
pub const INLINE_TEXT: &str = "inline-text";
pub const INLINE_MONO: &str = "inline-mono";

/// How far [`INLINE_MONO`] is moved down. It also draws code blocks in
/// Markdown, so it moves only a little; [`INLINE_TEXT`] moves up the rest.
const INLINE_MONO_DOWN: f32 = 1.0;
/// How far [`INLINE_TEXT`] is moved up, in hundredths of a point.
static INLINE_TEXT_UP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// [`align_inline_code`] has measured the fonts.
static INLINE_MEASURED: AtomicBool = AtomicBool::new(false);

pub fn semibold_family() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}

/// Segoe Fluent Icons alone, for a glyph that must not fall back to a text face.
pub fn icon_family() -> FontFamily {
    FontFamily::Name(ICONS.into())
}

/// Fluent uses weight, not colour, for emphasis.
pub trait FluentText {
    fn semibold(self) -> Self;
}

impl FluentText for RichText {
    fn semibold(self) -> Self {
        self.family(semibold_family())
    }
}

/// Segoe UI Variable (Regular and Semibold), Segoe Fluent Icons and Cascadia Mono,
/// falling back to the Windows 10 equivalents, then to egui's bundled fonts.
pub fn install_fonts(ctx: &egui::Context) {
    use egui::epaint::text::{FontTweak, VariationCoords};
    let dir = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into()).join("Fonts");
    let read = |names: &[&str]| names.iter().find_map(|n| std::fs::read(dir.join(n)).ok().map(|b| (n.to_string(), b)));
    let mut defs = egui::FontDefinitions::default();
    let default_prop = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let default_mono = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let add = |defs: &mut egui::FontDefinitions, key: &str, bytes: Vec<u8>, tweak: FontTweak| {
        defs.font_data.insert(key.to_owned(), std::sync::Arc::new(egui::FontData::from_owned(bytes).tweak(tweak)));
        Some(key.to_owned())
    };
    let weight = |w: f32| FontTweak { coords: VariationCoords::new([("wght", w)]), ..Default::default() };

    let up = FontTweak { y_offset: -(INLINE_TEXT_UP.load(Ordering::Relaxed) as f32) / 100.0, ..Default::default() };
    let (regular, semibold, inline_text) = match read(&["SegUIVar.ttf"]) {
        Some((_, bytes)) => (
            add(&mut defs, "segoe-ui", bytes.clone(), weight(400.0)),
            add(&mut defs, "segoe-ui-semibold", bytes.clone(), weight(600.0)),
            add(&mut defs, "segoe-ui-inline", bytes, FontTweak { y_offset: up.y_offset, ..weight(400.0) }),
        ),
        None => {
            let regular = read(&["segoeui.ttf"]).map(|(_, b)| b);
            (
                regular.clone().and_then(|b| add(&mut defs, "segoe-ui", b, FontTweak::default())),
                read(&["seguisb.ttf"]).and_then(|(_, b)| add(&mut defs, "segoe-ui-semibold", b, FontTweak::default())),
                regular.and_then(|b| add(&mut defs, "segoe-ui-inline", b, up)),
            )
        }
    };
    let icons = read(&["SegoeIcons.ttf", "segmdl2.ttf"])
        .and_then(|(_, b)| add(&mut defs, "fluent-icons", b, FontTweak { y_offset_factor: 0.08, ..Default::default() }));
    let mono_bytes = read(&["CascadiaMono.ttf", "consola.ttf"]).map(|(_, b)| b);
    let inline_mono = mono_bytes.clone().and_then(|b| add(&mut defs, "inline-mono", b, FontTweak { y_offset: INLINE_MONO_DOWN, ..Default::default() }));
    let mono = mono_bytes.and_then(|b| add(&mut defs, "mono", b, FontTweak::default()));
    let symbols: Vec<String> = [("segoe-ui-symbol", "seguisym.ttf"), ("segoe-ui-emoji", "seguiemj.ttf")]
        .into_iter()
        .filter_map(|(key, file)| read(&[file]).and_then(|(_, b)| add(&mut defs, key, b, FontTweak::default())))
        .collect();

    let chain = |first: Option<String>, rest: &[String]| -> Vec<String> {
        first.into_iter().chain(icons.clone()).chain(rest.iter().cloned()).chain(symbols.iter().cloned()).collect()
    };
    let prop = chain(regular.clone(), &default_prop);
    defs.families.insert(FontFamily::Name(SEMIBOLD.into()), chain(semibold.or(regular.clone()), &default_prop));
    defs.families.insert(FontFamily::Name(ICONS.into()), icons.clone().into_iter().chain(prop.iter().cloned()).collect());
    defs.families.insert(FontFamily::Monospace, chain(mono.clone(), &default_mono));
    defs.families.insert(FontFamily::Name(INLINE_MONO.into()), chain(inline_mono.or(mono), &default_mono));
    defs.families.insert(FontFamily::Name(INLINE_TEXT.into()), chain(inline_text.or(regular.clone()), &default_prop));
    defs.families.insert(FontFamily::Proportional, prop);
    ctx.set_fonts(defs);
}

/// Measures the text and monospace fonts once they are loaded, and sets how
/// far [`INLINE_TEXT`] moves up for its baseline to meet [`INLINE_MONO`]'s.
/// egui lines up the pieces of a sentence by their boxes, not their
/// baselines, so without this code in a sentence sits a few points high. The
/// fonts on the machine decide by how much (Consolas sits higher than Cascadia
/// Mono), so it is measured rather than fixed.
pub fn align_inline_code(ctx: &egui::Context) {
    if INLINE_MEASURED.swap(true, Ordering::Relaxed) {
        return;
    }
    let ascent = |font: egui::FontId| {
        ctx.fonts_mut(|f| f.layout_no_wrap("Ag".into(), font, Color32::WHITE).rows[0].row.glyphs.first().map_or(0.0, |g| g.font_ascent))
    };
    let body = ascent(egui::FontId::proportional(14.0));
    let mono = ascent(egui::FontId::monospace(13.0));
    // Top-aligned, a baseline sits its ascent below the top of the line.
    let up = (body - mono - INLINE_MONO_DOWN).max(0.0);
    let hundredths = (up * 100.0).round() as i32;
    if hundredths != INLINE_TEXT_UP.load(Ordering::Relaxed) {
        INLINE_TEXT_UP.store(hundredths, Ordering::Relaxed);
        install_fonts(ctx);
    }
}

/// Lays out prose with code in it so the code sits on the sentence's
/// baseline: every piece of a line top-aligned, in [`INLINE_TEXT`] and
/// [`INLINE_MONO`]. For Markdown, where each piece of a sentence is its own label.
pub fn inline_code_scope<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        let style = ui.style_mut();
        style.override_text_valign = Some(egui::Align::TOP);
        for (text_style, family) in [(egui::TextStyle::Body, INLINE_TEXT), (egui::TextStyle::Monospace, INLINE_MONO)] {
            if let Some(font) = style.text_styles.get_mut(&text_style) {
                font.family = FontFamily::Name(family.into());
            }
        }
        add(ui)
    })
    .inner
}

/// Installs the Fluent style for both themes and activates one.
pub fn apply(ctx: &egui::Context, dark: bool) {
    DARK_MODE.store(dark, Ordering::Relaxed);
    ctx.set_style_of(Theme::Dark, style(&DARK, Theme::Dark));
    ctx.set_style_of(Theme::Light, style(&LIGHT, Theme::Light));
    ctx.set_theme(if dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
}

fn style(p: &Palette, theme: Theme) -> egui::Style {
    use egui::TextStyle;
    let mut s = egui::Style {
        visuals: theme.default_visuals(),
        text_styles: [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
            (TextStyle::Heading, FontId::new(20.0, semibold_family())),
        ]
        .into(),
        ..Default::default()
    };

    let sp = &mut s.spacing;
    sp.item_spacing = vec2(8.0, 6.0);
    sp.button_padding = vec2(12.0, 5.0);
    sp.interact_size = vec2(40.0, 24.0);
    sp.window_margin = Margin::same(24);
    sp.menu_margin = Margin::same(4);
    sp.indent = 20.0;

    let v = &mut s.visuals;
    let ctl = CornerRadius::same(4);
    let widget = |bg: Color32, weak: Color32, stroke: Color32, fg: Color32| egui::style::WidgetVisuals {
        bg_fill: bg,
        weak_bg_fill: weak,
        bg_stroke: Stroke::new(1.0, stroke),
        corner_radius: ctl,
        fg_stroke: Stroke::new(1.0, fg),
        expansion: 0.0,
    };
    v.widgets.noninteractive = widget(p.layer, p.layer, p.divider, p.text);
    v.widgets.inactive = widget(p.control_alt, p.control, p.control_stroke, p.text);
    v.widgets.hovered = widget(p.control_hover, p.control_hover, p.control_stroke, p.text);
    v.widgets.active = widget(p.control_pressed, p.control_pressed, p.control_stroke, p.text);
    v.widgets.open = widget(p.control_pressed, p.control_pressed, p.control_stroke, p.text);
    v.weak_text_color = Some(p.text_secondary);
    v.override_text_color = None;
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, p.text);
    v.hyperlink_color = p.accent_text;
    v.faint_bg_color = if theme == Theme::Dark { hex(0x2A2A2A) } else { hex(0xF3F3F3) };
    v.extreme_bg_color = p.text_input;
    v.text_edit_bg_color = Some(p.text_input);
    v.code_bg_color = p.control_alt;
    v.warn_fg_color = p.caution;
    v.error_fg_color = p.critical;
    v.panel_fill = p.layer;
    v.window_fill = p.overlay;
    v.window_stroke = Stroke::new(1.0, p.overlay_stroke);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(8);
    let alpha = if theme == Theme::Dark { 110 } else { 45 };
    v.window_shadow = Shadow { offset: [0, 8], blur: 32, spread: 0, color: Color32::from_black_alpha(alpha) };
    v.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(alpha) };
    v.text_cursor.stroke = Stroke::new(1.0, p.text);
    v.slider_trailing_fill = true;
    v.collapsing_header_frame = false;
    v.interact_cursor = None;
    s
}

pub fn severity_color(s: Severity) -> Color32 {
    match s {
        Severity::Error => red(),
        Severity::Warning => amber(),
        Severity::Hint => blue(),
    }
}

pub fn severity_icon(s: Severity) -> &'static str {
    match s {
        Severity::Error => "\u{EA39}",
        Severity::Warning => "\u{E7BA}",
        Severity::Hint => "\u{E82F}",
    }
}

pub fn verdict_color(v: Verdict) -> Color32 {
    match v {
        Verdict::Validated => green(),
        Verdict::ValidatedWithWarnings => amber(),
        Verdict::DryRunPassed => blue(),
        Verdict::Failed => red(),
        Verdict::Incomplete => grey(),
    }
}

pub fn status_color(status: &str) -> Color32 {
    match status.to_ascii_lowercase().as_str() {
        "pass" | "passed" => green(),
        "fail" | "failed" | "error" => red(),
        "warn" | "warning" => amber(),
        _ => grey(),
    }
}

/// A small status pill on its signal background.
pub fn badge(ui: &mut Ui, text: impl Into<String>, color: Color32) -> egui::Response {
    let text = text.into();
    let galley = WidgetText::from(RichText::new(&text).small().semibold()).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Small);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(16.0, 4.0), egui::Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 10, signal_bg(color));
        ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    resp
}

/// A full-width InfoBar-style message on the signal background.
pub fn banner(ui: &mut Ui, color: Color32, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(signal_bg(color))
        .stroke(Stroke::new(1.0, palette().card_stroke))
        .corner_radius(4)
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        });
}

pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = palette();
    egui::Frame::new().fill(p.card).stroke(Stroke::new(1.0, p.card_stroke)).corner_radius(4).inner_margin(Margin::same(16)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // Columns lay out justified; Fluent text is left-aligned and buttons fit their label.
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), add)
    });
}

/// Gap between cards, both between rows and between cards in a row.
pub const CARD_GAP: f32 = 16.0;

/// Horizontal breathing room inside a resizable split pane. Egui's default
/// side-panel frame has padding, while the remaining center pane does not;
/// using this frame on every sibling keeps both sides of a divider aligned.
pub const PANE_INSET: i8 = 12;

pub fn pane_frame() -> egui::Frame {
    egui::Frame::new().inner_margin(Margin::symmetric(PANE_INSET, 0))
}

pub fn pane<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    pane_frame().show(ui, add).inner
}

/// A row of equal-width, equal-height cards. Each card has a body and a footer;
/// bodies are padded to the tallest body so footers (usually the card's action)
/// line up across the row. Heights are measured each frame and applied on the next.
pub fn card_row<T>(
    ui: &mut Ui,
    state: &mut T,
    id_salt: &str,
    count: usize,
    body: impl Fn(&mut T, usize, &mut Ui),
    footer: impl Fn(&mut T, usize, &mut Ui),
) {
    let id = ui.make_persistent_id(("card-row", id_salt));
    let target: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(0.0);
    let width = ((ui.available_width() - CARD_GAP * (count as f32 - 1.0)) / count as f32).floor();
    let mut tallest = 0.0f32;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = CARD_GAP;
        for i in 0..count {
            ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(width);
                card(ui, |ui| {
                    let natural = ui.scope(|ui| body(state, i, ui)).response.rect.height();
                    tallest = tallest.max(natural);
                    if target > natural {
                        ui.add_space(target - natural);
                    }
                    ui.add_space(4.0);
                    footer(state, i, ui);
                });
            });
        }
    });
    if (tallest - target).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, tallest));
        ui.ctx().request_repaint();
    }
}

/// Fluent "Title": the one large heading at the top of a page.
pub fn page_title(ui: &mut Ui, text: &str) -> Response {
    ui.label(RichText::new(text).size(28.0).family(semibold_family()))
}

/// Fluent "Subtitle": a section heading inside a page or card.
pub fn section_heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).heading());
    ui.add_space(4.0);
}

/// A section heading whose explanation waits behind an info mark, for
/// sections people see every day rather than once.
pub fn section_heading_about(ui: &mut Ui, text: &str, about: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(text).heading());
        ui.label(RichText::new("\u{E946}").color(palette().info)).on_hover_text(about);
    });
    ui.add_space(4.0);
}

/// An accent (primary) button. Disabled accent buttons fall back to the
/// neutral disabled look, as in WinUI.
pub fn primary(ui: &mut Ui, enabled: bool, text: impl Into<WidgetText>) -> Response {
    ui.scope(|ui| {
        if enabled {
            let p = palette();
            let w = &mut ui.visuals_mut().widgets;
            for (v, fill) in [(&mut w.inactive, p.accent), (&mut w.hovered, p.accent_hover), (&mut w.active, p.accent_pressed)] {
                v.weak_bg_fill = fill;
                v.bg_fill = fill;
                v.bg_stroke = Stroke::new(1.0, fill);
                v.fg_stroke.color = p.on_accent;
            }
        }
        ui.add_enabled(enabled, egui::Button::new(text))
    })
    .inner
}

/// A WinUI split button: one control whose main part runs `label`'s action and
/// whose chevron opens `menu`. Returns the main part's response.
pub fn split_button(ui: &mut Ui, enabled: bool, label: impl Into<WidgetText>, chevron_hover: &str, menu: impl FnOnce(&mut Ui)) -> Response {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let r = ui.visuals().widgets.inactive.corner_radius;
        let main = ui.add_enabled(enabled, egui::Button::new(label).corner_radius(egui::CornerRadius { nw: r.nw, sw: r.sw, ne: 0, se: 0 }));
        // The halves share one border line.
        ui.add_space(-1.0);
        let chevron = egui::Button::new(RichText::new("\u{E70D}").family(icon_family()).size(10.0))
            .corner_radius(egui::CornerRadius { ne: r.ne, se: r.se, nw: 0, sw: 0 })
            .min_size(vec2(26.0, main.rect.height()));
        ui.add_enabled_ui(enabled, |ui| {
            egui::containers::menu::MenuButton::from_button(chevron).ui(ui, menu).0.on_hover_text(chevron_hover);
        });
        main
    })
    .inner
}

/// A NavigationView item: subtle backplate, accent selection pill, 16 px icon.
pub fn nav_item(ui: &mut Ui, glyph: &str, label: &str, selected: bool, busy: bool) -> Response {
    let p = palette();
    let (outer, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if !ui.is_rect_visible(outer) {
        return resp;
    }
    let rect = outer.shrink2(vec2(4.0, 2.0));
    let fill = match (selected, resp.is_pointer_button_down_on(), resp.hovered()) {
        (_, true, _) => p.subtle_pressed,
        (true, _, true) => p.control_hover,
        (true, _, false) | (false, _, true) => p.subtle_hover,
        _ => Color32::TRANSPARENT,
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 4, fill);
    if selected {
        let pill = egui::Rect::from_center_size(egui::pos2(rect.left() + 1.5, rect.center().y), vec2(3.0, 16.0));
        painter.rect_filled(pill, 2, p.accent);
    }
    if resp.has_focus() {
        painter.rect_stroke(rect, 4, Stroke::new(2.0, p.text), egui::StrokeKind::Inside);
    }
    let y = rect.center().y;
    if glyph == icon::HAMMER {
        paint_hammer(painter, egui::pos2(rect.left() + 12.0, y - 8.0), p.text);
    } else {
        painter.text(egui::pos2(rect.left() + 12.0, y), egui::Align2::LEFT_CENTER, glyph, FontId::new(16.0, FontFamily::Name(ICONS.into())), p.text);
    }
    painter.text(egui::pos2(rect.left() + 44.0, y), egui::Align2::LEFT_CENTER, label, FontId::proportional(14.0), p.text);
    if busy {
        painter.circle_filled(egui::pos2(rect.right() - 14.0, y), 3.5, p.accent);
    }
    resp
}

/// A 16 px outline hammer in the Fluent icon style, `origin` at its top left.
fn paint_hammer(painter: &egui::Painter, origin: egui::Pos2, color: Color32) {
    let stroke = Stroke::new(1.0, color);
    // `along` runs down the handle to the lower left; `across` along the head.
    let d = std::f32::consts::FRAC_1_SQRT_2;
    let (along, across) = (vec2(-d, d), vec2(d, d));
    let top = origin + vec2(11.0, 5.0);
    let quad = |c: egui::Pos2, half_len: f32, half_w: f32, len_dir: egui::Vec2, w_dir: egui::Vec2| {
        vec![c - len_dir * half_len - w_dir * half_w, c + len_dir * half_len - w_dir * half_w, c + len_dir * half_len + w_dir * half_w, c - len_dir * half_len + w_dir * half_w]
    };
    painter.add(egui::Shape::closed_line(quad(top, 5.25, 1.75, across, along), stroke));
    let handle = top + along * (1.75 + 5.0);
    painter.add(egui::Shape::closed_line(quad(handle, 5.0, 0.9, along, across), stroke));
}

/// Whether Windows asks apps to keep motion down ("Animation effects" off in
/// Accessibility > Visual effects). Read once; a change applies on restart.
pub fn reduced_motion() -> bool {
    static REDUCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *REDUCED.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
            let mut on: i32 = 1;
            // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer it is given.
            let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
            ok != 0 && on == 0
        }
        #[cfg(not(windows))]
        {
            false
        }
    })
}

/// The colour of a conversation's status dot.
pub fn chat_status_color(status: ystudio_core::chat::Status) -> Color32 {
    use ystudio_core::chat::Status;
    let p = palette();
    match status {
        Status::NeedsInput => p.caution,
        Status::Failed => p.critical,
        Status::Working => p.accent,
        Status::Complete => p.success,
        Status::Queued | Status::Idle => p.neutral,
    }
}

/// Paints a status dot centred on `c`. The shape carries the state as well as
/// the colour: a spinning arc while working, a hollow ring while queued, a
/// solid dot when done, and an outer ring (the halo) on the two states that
/// need the user, so failed and complete differ by more than red and green.
pub fn paint_status_dot(ui: &Ui, c: egui::Pos2, status: ystudio_core::chat::Status) {
    use ystudio_core::chat::Status;
    let color = chat_status_color(status);
    let painter = ui.painter();
    const R: f32 = 4.0;
    match status {
        Status::Working if reduced_motion() => {
            // Still: a ring, half filled.
            painter.circle_stroke(c, R, Stroke::new(1.5, color));
            let half: Vec<egui::Pos2> = (0..=12).map(|i| {
                let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 12.0;
                c + vec2(a.cos(), a.sin()) * R
            }).collect();
            painter.add(egui::Shape::convex_polygon(half, color, Stroke::NONE));
        }
        Status::Working => {
            let t = ui.input(|i| i.time) as f32;
            let start = t * std::f32::consts::TAU;
            let arc: Vec<egui::Pos2> = (0..=20).map(|i| {
                let a = start + std::f32::consts::TAU * 0.75 * i as f32 / 20.0;
                c + vec2(a.cos(), a.sin()) * (R + 0.5)
            }).collect();
            painter.add(egui::Shape::line(arc, Stroke::new(2.0, color)));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        Status::Queued => {
            painter.circle_stroke(c, R - 0.5, Stroke::new(1.5, color));
        }
        Status::Idle => {
            painter.circle_filled(c, R - 1.0, color.gamma_multiply(0.6));
        }
        _ => {
            painter.circle_filled(c, R, color);
        }
    }
    if status.wants_attention() {
        painter.circle_stroke(c, R + 3.0, Stroke::new(1.5, color.gamma_multiply(0.55)));
    }
}

/// What a conversation tab was asked to do.
pub struct TabResponse {
    pub response: Response,
    /// Its close button was clicked, or the tab was middle-clicked.
    pub close: bool,
}

/// A conversation tab: its status dot and name, cut to [`TAB_MAX_TEXT`] with
/// `…`, and a close button that shows while the tab is hovered or selected
/// (its space is always kept, so tabs do not shift). `selected` draws the
/// accent underline of a selected pivot.
pub fn status_tab(ui: &mut Ui, status: ystudio_core::chat::Status, selected: bool, name: &str) -> TabResponse {
    const CLOSE_W: f32 = 20.0;
    let p = palette();
    let font = egui::TextStyle::Small.resolve(ui.style());
    let color = if selected { p.text } else { p.text_secondary };
    let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(TAB_MAX_TEXT);
    let galley = ui.painter().layout_job(job);
    let (rect, resp) = ui.allocate_exact_size(vec2(24.0 + galley.size().x + 4.0 + CLOSE_W, 28.0), egui::Sense::click());
    let spoken = format!("{name}, {}", status.label().to_lowercase());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, &spoken));
    let close_rect = egui::Rect::from_center_size(egui::pos2(rect.right() - CLOSE_W / 2.0 - 2.0, rect.center().y - 1.0), vec2(18.0, 18.0));
    let close = ui.interact(close_rect, resp.id.with("close"), egui::Sense::click());
    close.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Close {name}")));
    let show_close = selected || resp.hovered() || close.hovered() || close.has_focus();
    if ui.is_rect_visible(rect) {
        let back = rect.shrink2(vec2(1.0, 2.0));
        if resp.is_pointer_button_down_on() {
            ui.painter().rect_filled(back, 4, p.subtle_pressed);
        } else if resp.hovered() || selected {
            ui.painter().rect_filled(back, 4, p.subtle_hover);
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(back, 4, Stroke::new(2.0, p.text), egui::StrokeKind::Inside);
        }
        paint_status_dot(ui, egui::pos2(rect.left() + 13.0, rect.center().y - 1.0), status);
        ui.painter().galley(egui::pos2(rect.left() + 24.0, rect.center().y - 1.0 - galley.size().y / 2.0), galley, color);
        if selected {
            let bar = egui::Rect::from_min_max(egui::pos2(rect.left() + 8.0, rect.bottom() - 4.0), egui::pos2(rect.right() - 8.0, rect.bottom() - 1.0));
            ui.painter().rect_filled(bar, 1.5, p.accent);
        }
        if show_close {
            if close.hovered() || close.has_focus() {
                ui.painter().rect_filled(close_rect, 3, p.subtle_pressed);
            }
            ui.painter().text(close_rect.center(), egui::Align2::CENTER_CENTER, icon::CLOSE, FontId::new(9.0, icon_family()), if close.hovered() { p.text } else { p.text_secondary });
        }
    }
    let close_clicked = close.on_hover_text("Close the tab. The conversation is kept, and its tab comes back when something new happens in it.").clicked();
    let close = close_clicked || resp.middle_clicked();
    let response = resp.on_hover_text(format!("{name} · {}\nMiddle-click to close", status.label()));
    TabResponse { response, close }
}

/// The widest a conversation tab's name is drawn before it is cut.
pub const TAB_MAX_TEXT: f32 = 120.0;

/// A clickable status dot with no text: its name and state are the tooltip and
/// what a screen reader announces. `selected` draws a short accent underline,
/// like a selected pivot.
pub fn status_dot(ui: &mut Ui, status: ystudio_core::chat::Status, selected: bool, name: &str) -> Response {
    let p = palette();
    let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 26.0), egui::Sense::click());
    let spoken = format!("{name}, {}", status.label().to_lowercase());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &spoken));
    if ui.is_rect_visible(rect) {
        let back = rect.shrink2(vec2(1.0, 2.0));
        if resp.is_pointer_button_down_on() {
            ui.painter().rect_filled(back, 4, p.subtle_pressed);
        } else if resp.hovered() {
            ui.painter().rect_filled(back, 4, p.subtle_hover);
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(back, 4, Stroke::new(2.0, p.text), egui::StrokeKind::Inside);
        }
        paint_status_dot(ui, rect.center() - vec2(0.0, 1.0), status);
        if selected {
            let bar = egui::Rect::from_center_size(egui::pos2(rect.center().x, rect.bottom() - 2.5), vec2(12.0, 3.0));
            ui.painter().rect_filled(bar, 1.5, p.accent);
        }
    }
    resp.on_hover_text(format!("{name} · {}", status.label()))
}

