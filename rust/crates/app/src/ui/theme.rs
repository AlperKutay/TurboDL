//! The window's colours and sizes: the CSS variables of `apps/desktop/src/renderer/src/styles.css`
//! (`:root` for light, the `prefers-color-scheme: dark` block over it for dark), as an egui
//! [`Visuals`] per theme and a [`Palette`] for what `Visuals` has no slot for. The window follows
//! the system theme.

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Shadow, Stroke, TextStyle, Theme,
    ThemePreference, Visuals,
};

/// The CSS variables, by name (`--panel-2` is `panel_2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub panel_2: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_2: Color32,
    pub accent_soft: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub danger: Color32,
    pub row_hover: Color32,
    pub row_selected: Color32,
    /// The colour of `--shadow`.
    pub shadow: Color32,
}

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// `:root`.
const LIGHT: Palette = Palette {
    bg: hex(0xf6f7fb),
    panel: hex(0xffffff),
    panel_2: hex(0xf0f2f7),
    border: hex(0xe2e5ee),
    text: hex(0x1c2030),
    muted: hex(0x6b7286),
    accent: hex(0x3b6cf6),
    accent_2: hex(0x7c3aed),
    accent_soft: hex(0xe7edff),
    ok: hex(0x16a34a),
    warn: hex(0xd97706),
    danger: hex(0xdc2626),
    row_hover: hex(0xf3f5fb),
    row_selected: hex(0xe3eaff),
    // rgba(20, 24, 40, 0.18)
    shadow: Color32::from_rgba_unmultiplied_const(20, 24, 40, 46),
};

/// `@media (prefers-color-scheme: dark)`: what it doesn't set keeps the light value.
const DARK: Palette = Palette {
    bg: hex(0x14161d),
    panel: hex(0x1b1e27),
    panel_2: hex(0x222633),
    border: hex(0x2c3140),
    text: hex(0xe6e8ef),
    muted: hex(0x9aa1b5),
    accent: hex(0x6b8cff),
    accent_soft: hex(0x263257),
    row_hover: hex(0x222634),
    row_selected: hex(0x283456),
    // rgba(0, 0, 0, 0.5)
    shadow: Color32::from_rgba_unmultiplied_const(0, 0, 0, 128),
    ..LIGHT
};

/// The CSS variables of a theme.
pub fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

/// The palette of the theme `ui` draws with.
pub fn palette_of(ui: &egui::Ui) -> &'static Palette {
    palette(ui.visuals().dark_mode)
}

/// `color` at `alpha` (CSS `rgba(…, alpha)`) painted over `base`, as one opaque colour.
pub fn over(base: Color32, color: Color32, alpha: f32) -> Color32 {
    let mix = |b: u8, c: u8| (b as f32 + (c as f32 - b as f32) * alpha).round() as u8;
    Color32::from_rgb(
        mix(base.r(), color.r()),
        mix(base.g(), color.g()),
        mix(base.b(), color.b()),
    )
}

/// `--shadow`: `0 10px 30px`.
fn shadow(color: Color32) -> Shadow {
    Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color,
    }
}

/// egui's visuals from the palette: the body (`--bg`) is the panels' fill, modals and inputs are
/// `--panel`, `.btn` its rest and hover colours.
pub fn visuals(dark: bool) -> Visuals {
    let p = palette(dark);
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.panel;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_shadow = shadow(p.shadow);
    v.popup_shadow = shadow(p.shadow);
    // .modal and .context-menu
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(9);
    v.extreme_bg_color = p.panel;
    v.text_edit_bg_color = Some(p.panel);
    v.faint_bg_color = p.row_hover;
    v.selection.bg_fill = p.row_selected;
    v.selection.stroke = Stroke::new(1.0, p.text);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.danger;
    v.weak_text_color = Some(p.muted);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    for state in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
        state.corner_radius = CornerRadius::same(8);
        state.bg_stroke = Stroke::new(1.0, p.border);
        state.fg_stroke = Stroke::new(1.0, p.text);
        state.bg_fill = p.panel_2;
        state.weak_bg_fill = p.panel_2;
        state.expansion = 0.0;
    }
    w.inactive.weak_bg_fill = p.panel;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    v
}

/// The body's font size (`font: 13px/1.4 …` on `body`): text that sets no size of its own.
pub const BODY_SIZE: f32 = 13.0;

/// Font sizes of `styles.css` (body 13px).
fn text_styles(style: &mut egui::Style) {
    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(11.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Body,
            FontId::new(BODY_SIZE, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(BODY_SIZE, FontFamily::Proportional),
        ),
        (
            TextStyle::Heading,
            FontId::new(15.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        ),
    ]
    .into();
}

/// Gives the context both themes and lets the system choose between them; light when the system
/// doesn't say, as the CSS (`:root` is light, dark only under the media query).
pub fn install(ctx: &egui::Context) {
    for (theme, dark) in [(Theme::Light, false), (Theme::Dark, true)] {
        ctx.style_mut_of(theme, |style| {
            style.visuals = visuals(dark);
            text_styles(style);
        });
    }
    ctx.options_mut(|options| options.fallback_theme = Theme::Light);
    ctx.set_theme(ThemePreference::System);
}

/// Texels of the accent gradient's texture.
const GRADIENT_TEXELS: usize = 64;

/// `linear-gradient(90deg, --accent, --accent-2)` across `rect`, at `opacity` (the progress fill
/// and the segment bar): a texture per theme, mixed in sRGB as CSS does, made on first use.
pub fn paint_gradient(ui: &egui::Ui, rect: egui::Rect, radius: CornerRadius, opacity: f32) {
    let dark = ui.visuals().dark_mode;
    let id = egui::Id::unique(("turbodl-accent-gradient", dark));
    let ctx = ui.ctx();
    let texture = match ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        Some(texture) => texture,
        None => {
            let p = palette(dark);
            let last = (GRADIENT_TEXELS - 1) as f32;
            let pixels = (0..GRADIENT_TEXELS)
                .map(|x| p.accent.lerp_to_gamma(p.accent_2, x as f32 / last))
                .collect();
            let texture = ctx.load_texture(
                "accent-gradient",
                egui::ColorImage::new([GRADIENT_TEXELS, 1], pixels),
                egui::TextureOptions::LINEAR,
            );
            ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
            texture
        }
    };
    // from the first texel's centre to the last one's: the edges get exactly the two colours
    let half = 0.5 / GRADIENT_TEXELS as f32;
    let uv = egui::Rect::from_min_max(egui::pos2(half, 0.0), egui::pos2(1.0 - half, 1.0));
    ui.painter().add(
        egui::epaint::RectShape::filled(rect, radius, Color32::WHITE.gamma_multiply(opacity))
            .with_texture(texture.id(), uv),
    );
}
