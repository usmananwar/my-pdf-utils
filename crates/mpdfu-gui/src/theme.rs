//! Visual identity: color tokens, spacing, typography, and contrast helpers.
//!
//! The palette is original to this project: a calm neutral workspace with one
//! saturated accent for actions and focus. All colors are declared as plain
//! sRGB triples so WCAG contrast can be unit-tested without a graphics
//! context; [`apply`] converts them into egui visuals.
//!
//! Accessibility contract (WCAG 2.2 AA, tested in [`tests`]):
//! - body text has at least 4.5:1 contrast against its background,
//! - the keyboard focus outline has at least 3:1 against adjacent surfaces,
//! - status colors are never the only signal: [`StatusTone`] always carries an
//!   icon and a text label as well.

use eframe::egui;

/// An sRGB color with 8-bit channels (alpha is assumed opaque).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl Rgb {
    /// Create a color from 8-bit channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Convert to an egui color.
    #[must_use]
    pub fn to_color32(self) -> egui::Color32 {
        egui::Color32::from_rgb(self.r, self.g, self.b)
    }

    /// WCAG relative luminance (0.0 = black, 1.0 = white).
    #[must_use]
    pub fn relative_luminance(self) -> f64 {
        fn channel(value: u8) -> f64 {
            let value = f64::from(value) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }
}

/// WCAG contrast ratio between two opaque colors (1.0 ..= 21.0).
#[must_use]
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let a = a.relative_luminance();
    let b = b.relative_luminance();
    let (lighter, darker) = if a >= b { (a, b) } else { (b, a) };
    (lighter + 0.05) / (darker + 0.05)
}

/// Color roles used by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window background behind panels.
    pub background: Rgb,
    /// Primary panel/dialog surface.
    pub surface: Rgb,
    /// Secondary surface for inputs and inactive controls.
    pub surface_alt: Rgb,
    /// Primary text.
    pub text: Rgb,
    /// Secondary text; still meets 4.5:1 on both surfaces.
    pub text_muted: Rgb,
    /// Accent used for links, highlights, and selected states.
    pub accent: Rgb,
    /// Fill of a primary (accent) button.
    pub accent_fill: Rgb,
    /// Text drawn on [`Palette::accent_fill`].
    pub on_accent: Rgb,
    /// Keyboard focus outline.
    pub focus: Rgb,
    /// Error/destructive role.
    pub danger: Rgb,
    /// Success role.
    pub success: Rgb,
    /// Warning role.
    pub warning: Rgb,
    /// Hairline borders and separators.
    pub border: Rgb,
}

/// Dark theme (the default workspace look).
pub const DARK: Palette = Palette {
    background: Rgb::new(20, 22, 27),
    surface: Rgb::new(29, 32, 39),
    surface_alt: Rgb::new(42, 46, 56),
    text: Rgb::new(242, 244, 248),
    text_muted: Rgb::new(169, 177, 191),
    accent: Rgb::new(76, 154, 255),
    accent_fill: Rgb::new(76, 154, 255),
    on_accent: Rgb::new(16, 24, 36),
    focus: Rgb::new(124, 196, 255),
    danger: Rgb::new(255, 107, 107),
    success: Rgb::new(91, 214, 154),
    warning: Rgb::new(242, 193, 78),
    border: Rgb::new(106, 114, 130),
};

/// Light theme.
pub const LIGHT: Palette = Palette {
    background: Rgb::new(247, 248, 250),
    surface: Rgb::new(255, 255, 255),
    surface_alt: Rgb::new(238, 240, 244),
    text: Rgb::new(26, 29, 35),
    text_muted: Rgb::new(90, 98, 112),
    accent: Rgb::new(11, 98, 214),
    accent_fill: Rgb::new(11, 98, 214),
    on_accent: Rgb::new(255, 255, 255),
    focus: Rgb::new(11, 98, 214),
    danger: Rgb::new(179, 38, 30),
    success: Rgb::new(27, 110, 58),
    warning: Rgb::new(138, 90, 0),
    border: Rgb::new(128, 136, 150),
};

/// Spacing scale in logical points (egui scales these by the OS DPI factor).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spacing {
    /// Extra-small gap.
    pub xs: f32,
    /// Small gap.
    pub s: f32,
    /// Medium gap.
    pub m: f32,
    /// Large gap.
    pub l: f32,
    /// Extra-large gap.
    pub xl: f32,
    /// Corner radius for panels and controls.
    pub radius: f32,
    /// Height of the tab strip.
    pub tab_height: f32,
    /// Width of the focus outline.
    pub focus_stroke: f32,
    /// Minimum width of the side navigation.
    pub nav_width: f32,
}

/// Corner radius in integer points (for egui's `CornerRadius`).
pub const CORNER_RADIUS: u8 = 6;
/// Menu margin in integer points (for egui's `Margin`).
pub const MENU_MARGIN: i8 = 8;

/// The default spacing scale.
pub const SPACING: Spacing = Spacing {
    xs: 2.0,
    s: 4.0,
    m: 8.0,
    l: 12.0,
    xl: 20.0,
    radius: 6.0,
    tab_height: 30.0,
    focus_stroke: 2.0,
    nav_width: 200.0,
};

impl Spacing {
    /// A uniformly scaled copy, used to reason about OS display scaling.
    #[must_use]
    pub fn scaled(self, factor: f32) -> Self {
        Self {
            xs: self.xs * factor,
            s: self.s * factor,
            m: self.m * factor,
            l: self.l * factor,
            xl: self.xl * factor,
            radius: self.radius * factor,
            tab_height: self.tab_height * factor,
            focus_stroke: self.focus_stroke * factor,
            nav_width: self.nav_width * factor,
        }
    }
}

/// Font sizes in logical points.
pub const FONT_SMALL: f32 = 11.0;
/// Default body font size.
pub const FONT_BODY: f32 = 14.0;
/// Button font size.
pub const FONT_BUTTON: f32 = 14.0;
/// Section heading font size.
pub const FONT_HEADING: f32 = 20.0;
/// Hero/title font size.
pub const FONT_TITLE: f32 = 26.0;
/// Monospace detail font size.
pub const FONT_MONO: f32 = 12.0;

/// Minimum logical size the shell needs before OS scaling.
/// At 200% scaling on a 1280x800 physical window the shell still gets
/// 640x400 logical points, which is above this.
#[must_use]
pub fn minimum_window_size() -> egui::Vec2 {
    egui::vec2(560.0, 360.0)
}

/// The palette for the requested theme.
#[must_use]
pub fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

/// Apply the project's visuals, spacing, and typography to `ctx`.
pub fn apply(ctx: &egui::Context, dark: bool) {
    let palette = palette(dark);
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.override_text_color = Some(palette.text.to_color32());
    visuals.panel_fill = palette.background.to_color32();
    visuals.window_fill = palette.surface.to_color32();
    visuals.faint_bg_color = palette.surface_alt.to_color32();
    visuals.extreme_bg_color = palette.background.to_color32();
    visuals.window_stroke = egui::Stroke::new(1.0, palette.border.to_color32());
    visuals.window_corner_radius = egui::CornerRadius::same(CORNER_RADIUS);
    visuals.hyperlink_color = palette.accent.to_color32();
    visuals.warn_fg_color = palette.warning.to_color32();
    visuals.error_fg_color = palette.danger.to_color32();
    visuals.selection.bg_fill = palette.accent.to_color32().gamma_multiply(0.35);
    visuals.selection.stroke = egui::Stroke::new(SPACING.focus_stroke, palette.focus.to_color32());

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = palette.surface.to_color32();
    widgets.noninteractive.weak_bg_fill = palette.surface.to_color32();
    widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, palette.border.to_color32());
    widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, palette.text.to_color32());

    widgets.inactive.bg_fill = palette.surface_alt.to_color32();
    widgets.inactive.weak_bg_fill = palette.surface_alt.to_color32();
    widgets.inactive.bg_stroke = egui::Stroke::new(1.0, palette.border.to_color32());
    widgets.inactive.fg_stroke = egui::Stroke::new(1.0, palette.text.to_color32());

    widgets.hovered.bg_fill = palette.accent.to_color32().gamma_multiply(0.25);
    widgets.hovered.weak_bg_fill = palette.surface_alt.to_color32();
    widgets.hovered.bg_stroke = egui::Stroke::new(1.0, palette.accent.to_color32());
    widgets.hovered.fg_stroke = egui::Stroke::new(1.0, palette.text.to_color32());

    // egui reuses the "active" visuals for keyboard focus, so this is where
    // the 3:1 focus outline is defined.
    widgets.active.bg_fill = palette.accent.to_color32().gamma_multiply(0.3);
    widgets.active.weak_bg_fill = palette.surface_alt.to_color32();
    widgets.active.bg_stroke = egui::Stroke::new(SPACING.focus_stroke, palette.focus.to_color32());
    widgets.active.fg_stroke = egui::Stroke::new(1.0, palette.text.to_color32());
    widgets.active.expansion = 1.0;

    widgets.open.bg_fill = palette.surface_alt.to_color32();
    widgets.open.bg_stroke = egui::Stroke::new(1.0, palette.border.to_color32());
    widgets.open.fg_stroke = egui::Stroke::new(1.0, palette.text.to_color32());

    ctx.set_visuals(visuals);

    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(SPACING.m, SPACING.s);
        style.spacing.button_padding = egui::vec2(SPACING.l, SPACING.s);
        style.spacing.menu_margin = egui::Margin::same(MENU_MARGIN);
        style.spacing.interact_size.y = 24.0;
        style.visuals.menu_corner_radius = egui::CornerRadius::same(CORNER_RADIUS);
        apply_typography(style);
    });
}

/// Install the project's text styles into `style`.
pub fn apply_typography(style: &mut egui::Style) {
    use egui::{FontFamily, FontId, TextStyle};
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(FONT_SMALL, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Body,
        FontId::new(FONT_BODY, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(FONT_BUTTON, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(FONT_HEADING, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(FONT_MONO, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Name("Title".into()),
        FontId::new(FONT_TITLE, FontFamily::Proportional),
    );
}

/// Semantic tone of a status message.
///
/// Every tone pairs a color with an icon and a text label, so status is never
/// conveyed by color alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    /// Neutral information.
    Info,
    /// Operation succeeded.
    Success,
    /// Operation needs attention.
    Warning,
    /// Operation failed.
    Error,
}

impl StatusTone {
    /// The color role for this tone.
    #[must_use]
    pub fn color(self, palette: &Palette) -> Rgb {
        match self {
            Self::Info => palette.accent,
            Self::Success => palette.success,
            Self::Warning => palette.warning,
            Self::Error => palette.danger,
        }
    }

    /// Short glyph drawn next to the label (never color alone).
    #[must_use]
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Info => "i",
            Self::Success => "✓",
            Self::Warning => "!",
            Self::Error => "×",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DARK, LIGHT, Palette, SPACING, StatusTone, contrast_ratio, minimum_window_size, palette,
    };

    const ALL_PALETTES: &[(&str, &Palette)] = &[("dark", &DARK), ("light", &LIGHT)];

    fn assert_at_least(actual: f64, required: f64, what: &str) {
        assert!(
            actual >= required,
            "{what}: contrast {actual:.2} is below {required:.1}"
        );
    }

    #[test]
    fn body_text_meets_aa_on_every_surface() {
        for (name, p) in ALL_PALETTES {
            for (surface_name, surface) in [
                ("background", p.background),
                ("surface", p.surface),
                ("surface_alt", p.surface_alt),
            ] {
                assert_at_least(
                    contrast_ratio(p.text, surface),
                    4.5,
                    &format!("{name} text on {surface_name}"),
                );
                assert_at_least(
                    contrast_ratio(p.text_muted, surface),
                    4.5,
                    &format!("{name} muted text on {surface_name}"),
                );
            }
        }
    }

    #[test]
    fn focus_outline_meets_three_to_one() {
        for (name, p) in ALL_PALETTES {
            for (surface_name, surface) in [
                ("background", p.background),
                ("surface", p.surface),
                ("surface_alt", p.surface_alt),
            ] {
                assert_at_least(
                    contrast_ratio(p.focus, surface),
                    3.0,
                    &format!("{name} focus on {surface_name}"),
                );
            }
        }
    }

    #[test]
    fn accent_and_status_roles_meet_component_contrast() {
        for (name, p) in ALL_PALETTES {
            for (role, color) in [
                ("accent", p.accent),
                ("danger", p.danger),
                ("success", p.success),
                ("warning", p.warning),
            ] {
                assert_at_least(
                    contrast_ratio(color, p.background),
                    3.0,
                    &format!("{name} {role} on background"),
                );
                assert_at_least(
                    contrast_ratio(color, p.surface),
                    3.0,
                    &format!("{name} {role} on surface"),
                );
            }
            // Primary button: fill against the panel, and its label on top.
            assert_at_least(
                contrast_ratio(p.accent_fill, p.surface),
                3.0,
                &format!("{name} accent fill on surface"),
            );
            assert_at_least(
                contrast_ratio(p.on_accent, p.accent_fill),
                4.5,
                &format!("{name} button label on accent fill"),
            );
        }
    }

    #[test]
    fn theme_selection_returns_matching_palette() {
        assert_eq!(palette(true), &DARK);
        assert_eq!(palette(false), &LIGHT);
    }

    #[test]
    fn status_tones_never_rely_on_color_alone() {
        for tone in [
            StatusTone::Info,
            StatusTone::Success,
            StatusTone::Warning,
            StatusTone::Error,
        ] {
            assert!(!tone.glyph().is_empty());
            for (_, p) in ALL_PALETTES {
                assert_at_least(
                    contrast_ratio(tone.color(p), p.background),
                    3.0,
                    "status tone on background",
                );
            }
        }
    }

    #[test]
    fn spacing_scales_monotonically_for_os_zoom() {
        let base = SPACING;
        for factor in [1.0_f32, 1.25, 1.5, 2.0] {
            let scaled = base.scaled(factor);
            assert!((scaled.tab_height - base.tab_height * factor).abs() < f32::EPSILON);
            assert!(scaled.tab_height >= base.tab_height);
            assert!(scaled.focus_stroke >= base.focus_stroke);
            assert!(scaled.nav_width >= base.nav_width);
        }
    }

    #[test]
    fn minimum_window_fits_a_1280x800_physical_window_at_200_percent() {
        let min = minimum_window_size();
        let available = eframe::egui::vec2(1280.0 / 2.0, 800.0 / 2.0);
        assert!(
            min.x <= available.x,
            "min width {} > {}",
            min.x,
            available.x
        );
        assert!(
            min.y <= available.y,
            "min height {} > {}",
            min.y,
            available.y
        );
    }
}
