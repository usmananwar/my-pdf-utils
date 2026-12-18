//! Content insertion and annotation flattening on [`Document`].
//!
//! This module owns the engine half of the editing domain's Insert tools:
//!
//! - [`Document::add_text_overlay`] stamps text (watermarks, headers,
//!   footers, page numbers) onto a page as ordinary page content using a
//!   standard Type 1 font with `WinAnsi` encoding;
//! - [`Document::add_image_overlay`] places an RGB or grayscale image as an
//!   image `XObject`;
//! - [`Document::add_link_annotation`] adds a standard URI link
//!   annotation (the software itself never opens the target - a viewer
//!   follows it only on an explicit click through the OS handler);
//! - [`Document::flatten_annotations`] bakes annotation appearances (and
//!   link borders) into static page content and removes the annotations;
//! - [`Document::find_text_region`] locates a literal string in simple page
//!   text so a link can be attached to existing text;
//! - [`Document::insert_pages_at`] imports pages at the start, the end, or
//!   after a given page.
//!
//! Text overlays are limited to the `WinAnsi` glyph repertoire of the
//! standard fonts: characters outside it are written as `?` and counted in
//! [`OverlaySummary::glyphs_replaced`] so callers can warn instead of
//! producing corrupt output. Text-width estimation is approximate (exact
//! font metrics are not embedded), which only affects centring and the
//! size of searched-text regions.

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

use crate::Document;
use crate::document::{
    add_object_checked, box_from_array, inherited_raw, materialize_page, number_object, page_ids,
    resolved_array_owned, resolved_dict_owned,
};
use crate::form_appearance::number_text;

/// Largest image (in pixels) an overlay accepts, to bound memory use.
pub const MAX_OVERLAY_IMAGE_PIXELS: u64 = 100_000_000;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn unsupported(message: impl Into<String>) -> MpdfuError {
    MpdfuError::unsupported(message)
}

// ---------------------------------------------------------------------------
// Public model
// ---------------------------------------------------------------------------

/// Standard Type 1 font used for overlay text.
///
/// These are the base-14 fonts every conforming viewer ships, so no font
/// program has to be embedded. They use `WinAnsi` encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum StandardFont {
    /// Helvetica (sans serif).
    #[default]
    Helvetica,
    /// Helvetica Bold.
    HelveticaBold,
    /// Helvetica Oblique.
    HelveticaOblique,
    /// Times Roman (serif).
    TimesRoman,
    /// Times Bold.
    TimesBold,
    /// Times Italic.
    TimesItalic,
    /// Courier (monospaced).
    Courier,
    /// Courier Bold.
    CourierBold,
}

impl StandardFont {
    /// PDF base-font name written into the font dictionary.
    #[must_use]
    pub const fn base_font(self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::HelveticaOblique => "Helvetica-Oblique",
            Self::TimesRoman => "Times-Roman",
            Self::TimesBold => "Times-Bold",
            Self::TimesItalic => "Times-Italic",
            Self::Courier => "Courier",
            Self::CourierBold => "Courier-Bold",
        }
    }

    /// Stable machine-readable name (the CLI/GUI selector value).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Helvetica => "helvetica",
            Self::HelveticaBold => "helvetica-bold",
            Self::HelveticaOblique => "helvetica-oblique",
            Self::TimesRoman => "times",
            Self::TimesBold => "times-bold",
            Self::TimesItalic => "times-italic",
            Self::Courier => "courier",
            Self::CourierBold => "courier-bold",
        }
    }

    /// Parse a selector value (`helvetica`, `times`, `courier`, ...).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "helvetica" | "sans" => Some(Self::Helvetica),
            "helvetica-bold" | "sans-bold" => Some(Self::HelveticaBold),
            "helvetica-oblique" | "helvetica-italic" => Some(Self::HelveticaOblique),
            "times" | "times-roman" | "serif" => Some(Self::TimesRoman),
            "times-bold" | "serif-bold" => Some(Self::TimesBold),
            "times-italic" => Some(Self::TimesItalic),
            "courier" | "mono" => Some(Self::Courier),
            "courier-bold" | "mono-bold" => Some(Self::CourierBold),
            _ => None,
        }
    }
}

/// Named placement of overlay content on a page.
///
/// Positions are measured inside the page's visible box (crop box when
/// present, else media box), in unrotated page space. `Top*` is the visual
/// top of an unrotated page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TextPreset {
    /// Upper-left corner.
    TopLeft,
    /// Top edge, centred.
    TopCenter,
    /// Upper-right corner.
    TopRight,
    /// Left edge, vertically centred.
    MiddleLeft,
    /// Page centre.
    #[default]
    Center,
    /// Right edge, vertically centred.
    MiddleRight,
    /// Lower-left corner.
    BottomLeft,
    /// Bottom edge, centred.
    BottomCenter,
    /// Lower-right corner.
    BottomRight,
}

impl TextPreset {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopCenter => "top-center",
            Self::TopRight => "top-right",
            Self::MiddleLeft => "middle-left",
            Self::Center => "center",
            Self::MiddleRight => "middle-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomCenter => "bottom-center",
            Self::BottomRight => "bottom-right",
        }
    }

    /// Parse a selector value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "top-left" => Some(Self::TopLeft),
            "top-center" | "top" => Some(Self::TopCenter),
            "top-right" => Some(Self::TopRight),
            "middle-left" | "left" => Some(Self::MiddleLeft),
            "center" | "centre" | "middle" => Some(Self::Center),
            "middle-right" | "right" => Some(Self::MiddleRight),
            "bottom-left" => Some(Self::BottomLeft),
            "bottom-center" | "bottom" => Some(Self::BottomCenter),
            "bottom-right" => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Where overlay text goes: a named preset or an absolute point.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextPlacement {
    /// Named placement.
    Preset(TextPreset),
    /// Absolute anchor in page space (points from the bottom-left).
    Absolute {
        /// Horizontal coordinate.
        x: f64,
        /// Vertical coordinate.
        y: f64,
    },
}

impl Default for TextPlacement {
    fn default() -> Self {
        Self::Preset(TextPreset::default())
    }
}

impl TextPlacement {
    /// Stable machine-readable name.
    #[must_use]
    pub fn as_str(self) -> String {
        match self {
            Self::Preset(preset) => preset.as_str().to_owned(),
            Self::Absolute { x, y } => format!("{x},{y}"),
        }
    }
}

/// One text overlay stamped onto a page.
#[derive(Debug, Clone, PartialEq)]
pub struct TextOverlay {
    /// Text to draw.
    pub text: String,
    /// Placement preset or absolute anchor.
    pub placement: TextPlacement,
    /// Standard font.
    pub font: StandardFont,
    /// Font size in points.
    pub font_size: f64,
    /// Fill colour as RGB components in `0.0..=1.0`.
    pub color: [f64; 3],
    /// Opacity in `0.0..=1.0` (1 is fully opaque).
    pub opacity: f64,
    /// Counter-clockwise rotation in degrees around the text centre.
    pub rotation_degrees: f64,
}

impl TextOverlay {
    /// An opaque black 36 pt Helvetica overlay centred on the page.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            placement: TextPlacement::default(),
            font: StandardFont::default(),
            font_size: 36.0,
            color: [0.0, 0.0, 0.0],
            opacity: 1.0,
            rotation_degrees: 0.0,
        }
    }

    /// Place at a preset.
    #[must_use]
    pub fn at(mut self, preset: TextPreset) -> Self {
        self.placement = TextPlacement::Preset(preset);
        self
    }

    /// Place at an absolute anchor.
    #[must_use]
    pub fn at_point(mut self, x: f64, y: f64) -> Self {
        self.placement = TextPlacement::Absolute { x, y };
        self
    }

    /// Set the font size.
    #[must_use]
    pub fn size(mut self, font_size: f64) -> Self {
        self.font_size = font_size;
        self
    }

    /// Set the fill colour.
    #[must_use]
    pub fn color(mut self, color: [f64; 3]) -> Self {
        self.color = color;
        self
    }

    /// Set the opacity.
    #[must_use]
    pub fn opacity(mut self, opacity: f64) -> Self {
        self.opacity = opacity;
        self
    }

    /// Set the rotation.
    #[must_use]
    pub fn rotation(mut self, degrees: f64) -> Self {
        self.rotation_degrees = degrees;
        self
    }
}

/// Summary of one overlay operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OverlaySummary {
    /// Characters outside the `WinAnsi` repertoire that were drawn as `?`.
    pub glyphs_replaced: usize,
}

/// Colour space of an overlay image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageColorSpace {
    /// One byte per pixel, grayscale.
    Gray,
    /// Three bytes per pixel, RGB.
    Rgb,
}

impl ImageColorSpace {
    /// Bytes per pixel.
    #[must_use]
    pub const fn components(self) -> u32 {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
        }
    }

    /// PDF colour-space name.
    #[must_use]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::Gray => "DeviceGray",
            Self::Rgb => "DeviceRGB",
        }
    }
}

/// Raw decoded image pixels for an overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Component layout of `data`.
    pub color_space: ImageColorSpace,
    /// Row-major pixel bytes (`width * height * components`).
    pub data: Vec<u8>,
}

impl PdfImage {
    /// Validate and build an image from decoded pixels.
    ///
    /// # Errors
    /// Usage error for zero dimensions, an oversized image, or a byte
    /// length that does not match the dimensions.
    pub fn new(
        width: u32,
        height: u32,
        color_space: ImageColorSpace,
        data: Vec<u8>,
    ) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(usage("image dimensions must be positive"));
        }
        let pixels = u64::from(width) * u64::from(height);
        if pixels > MAX_OVERLAY_IMAGE_PIXELS {
            return Err(usage(format!(
                "the image is larger than the {MAX_OVERLAY_IMAGE_PIXELS}-pixel limit"
            )));
        }
        let expected = pixels * u64::from(color_space.components());
        if u64::try_from(data.len()).unwrap_or(u64::MAX) != expected {
            return Err(usage(format!(
                "image data has {} byte(s) but {width}x{height} needs {expected}",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            color_space,
            data,
        })
    }
}

/// One image overlay placed on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageOverlay {
    /// Decoded pixels.
    pub image: PdfImage,
    /// Target rectangle in page space.
    pub rect: crate::model::PageBox,
    /// Opacity in `0.0..=1.0`.
    pub opacity: f64,
}

impl ImageOverlay {
    /// An opaque image filling `rect`.
    #[must_use]
    pub fn new(image: PdfImage, rect: crate::model::PageBox) -> Self {
        Self {
            image,
            rect,
            opacity: 1.0,
        }
    }

    /// Set the opacity.
    #[must_use]
    pub fn opacity(mut self, opacity: f64) -> Self {
        self.opacity = opacity;
        self
    }
}

/// Highlight mode of a link annotation (`/H`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LinkHighlight {
    /// No visual change on click (`/N`).
    None,
    /// Invert the region on click (`/I`).
    #[default]
    Invert,
    /// Invert the border on click (`/O`).
    Outline,
    /// Push the appearance down on click (`/P`).
    Push,
}

impl LinkHighlight {
    /// PDF name value.
    #[must_use]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::None => "N",
            Self::Invert => "I",
            Self::Outline => "O",
            Self::Push => "P",
        }
    }

    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Invert => "invert",
            Self::Outline => "outline",
            Self::Push => "push",
        }
    }

    /// Parse a selector value.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "invert" => Some(Self::Invert),
            "outline" => Some(Self::Outline),
            "push" => Some(Self::Push),
            _ => None,
        }
    }
}

/// Visible border of a link annotation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LinkBorder {
    /// Line width in points (`0` hides the border).
    pub width: f64,
    /// RGB components in `0.0..=1.0`.
    pub color: [f64; 3],
    /// Draw a dashed border.
    pub dashed: bool,
}

impl Default for LinkBorder {
    fn default() -> Self {
        Self {
            width: 1.0,
            color: [0.0, 0.35, 0.8],
            dashed: false,
        }
    }
}

/// A standard URI link annotation to add to a page.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkAnnotation {
    /// 1-based target page.
    pub page_number: u32,
    /// Clickable rectangle in page space.
    pub rect: crate::model::PageBox,
    /// Target URI; only `http` and `https` links are accepted.
    pub uri: String,
    /// Visible border (`None` = no border).
    pub border: Option<LinkBorder>,
    /// Click highlight mode.
    pub highlight: LinkHighlight,
    /// Optional annotation contents (tooltip text).
    pub contents: Option<String>,
}

impl LinkAnnotation {
    /// A borderless link over `rect` on `page_number`.
    pub fn new(page_number: u32, rect: crate::model::PageBox, uri: impl Into<String>) -> Self {
        Self {
            page_number,
            rect,
            uri: uri.into(),
            border: Some(LinkBorder::default()),
            highlight: LinkHighlight::default(),
            contents: None,
        }
    }

    /// Set the border style (`None` hides it).
    #[must_use]
    pub fn border(mut self, border: Option<LinkBorder>) -> Self {
        self.border = border;
        self
    }

    /// Set the click highlight mode.
    #[must_use]
    pub fn highlight(mut self, highlight: LinkHighlight) -> Self {
        self.highlight = highlight;
        self
    }

    /// Set the tooltip contents.
    #[must_use]
    pub fn contents(mut self, contents: impl Into<String>) -> Self {
        self.contents = Some(contents.into());
        self
    }
}

/// Options for [`Document::flatten_annotations`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag selects one independent annotation class"
)]
pub struct AnnotationFlattenOptions {
    /// Flatten every non-widget annotation that has an appearance.
    pub flatten_annotations: bool,
    /// Flatten link annotations (baking their border) and remove them.
    pub flatten_links: bool,
}

impl AnnotationFlattenOptions {
    /// Flatten annotations and links (widgets belong to the form flatten).
    #[must_use]
    pub fn all() -> Self {
        Self {
            flatten_annotations: true,
            flatten_links: true,
        }
    }

    /// Flatten links only.
    #[must_use]
    pub fn links() -> Self {
        Self {
            flatten_annotations: false,
            flatten_links: true,
        }
    }
}

/// Result of [`Document::flatten_annotations`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AnnotationFlattenSummary {
    /// Non-link annotations painted and removed.
    pub annotations_flattened: usize,
    /// Link annotations removed (their border baked when visible).
    pub links_flattened: usize,
    /// Annotations left in place (no appearance, or not selected).
    pub kept: usize,
    /// Loss or limitation notes.
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Document methods
// ---------------------------------------------------------------------------

impl Document {
    /// Stamp text onto one page as ordinary page content.
    ///
    /// The text uses a standard Type 1 font with `WinAnsi` encoding. It is
    /// placed inside the page's visible box (unrotated page space), centred
    /// on its anchor and rotated around its centre. Characters outside
    /// `WinAnsi` are drawn as `?` and counted in the returned summary.
    ///
    /// # Errors
    /// Usage error for an out-of-range page, empty text, or an invalid
    /// size/opacity/colour/rotation; unsupported-input category when the
    /// page content or resources cannot be extended.
    pub fn add_text_overlay(
        &mut self,
        page_number: u32,
        overlay: &TextOverlay,
    ) -> Result<OverlaySummary> {
        self.require_in_range(&[page_number], "text overlay")?;
        if overlay.text.is_empty() {
            return Err(usage("overlay text must not be empty"));
        }
        if !overlay.font_size.is_finite() || !(1.0..=1000.0).contains(&overlay.font_size) {
            return Err(usage("font size must be between 1 and 1000 points"));
        }
        if !overlay.opacity.is_finite() || !(0.0..=1.0).contains(&overlay.opacity) {
            return Err(usage("opacity must be between 0 and 1"));
        }
        if !overlay.rotation_degrees.is_finite() {
            return Err(usage("rotation must be a finite number of degrees"));
        }
        validate_color(overlay.color, "colour")?;
        let page_id = self.page_object(page_number)?;
        let page_box = visible_page_box(&self.inner, page_id);
        let encoded = encode_win_ansi(&overlay.text);
        let width = estimated_text_width(
            &String::from_utf8_lossy(&encoded.bytes),
            overlay.font_size,
            overlay.font,
        );
        let height = overlay.font_size;
        let (anchor_x, anchor_y) = placement_anchor(overlay.placement, page_box, width, height);
        let radians = overlay.rotation_degrees.to_radians();
        let matrix = text_matrix(anchor_x, anchor_y, width, height, radians);
        let font_name = add_font_resource(&mut self.inner, page_id, overlay.font)?;
        let graphics_name = add_opacity_resource(&mut self.inner, page_id, overlay.opacity)?;
        let graphics = graphics_name
            .map(|name| format!("/{name} gs\n"))
            .unwrap_or_default();
        let snippet = format!(
            "q\n{graphics}{} {} {} rg\nBT\n/{font_name} {} Tf\n{} {} {} {} {} {} Tm\n({}) Tj\nET\nQ\n",
            number_text(overlay.color[0]),
            number_text(overlay.color[1]),
            number_text(overlay.color[2]),
            number_text(overlay.font_size),
            number_text(matrix[0]),
            number_text(matrix[1]),
            number_text(matrix[2]),
            number_text(matrix[3]),
            number_text(matrix[4]),
            number_text(matrix[5]),
            escape_literal(encoded.bytes.as_slice()),
        );
        append_page_content(&mut self.inner, page_id, snippet.as_bytes())?;
        self.touch();
        Ok(OverlaySummary {
            glyphs_replaced: encoded.replaced,
        })
    }

    /// Place an image on one page as an image `XObject`.
    ///
    /// # Errors
    /// Usage error for an out-of-range page, an invalid rectangle, or an
    /// opacity outside `0.0..=1.0`; unsupported-input category when the page
    /// resources or content cannot be extended.
    pub fn add_image_overlay(&mut self, page_number: u32, overlay: &ImageOverlay) -> Result<()> {
        self.require_in_range(&[page_number], "image overlay")?;
        validate_rect(overlay.rect, "image rectangle")?;
        if !overlay.opacity.is_finite() || !(0.0..=1.0).contains(&overlay.opacity) {
            return Err(usage("opacity must be between 0 and 1"));
        }
        let image = &overlay.image;
        // Re-validate even when the value was built field by field.
        let expected = u64::from(image.width)
            * u64::from(image.height)
            * u64::from(image.color_space.components());
        if image.width == 0
            || image.height == 0
            || u64::try_from(image.data.len()).unwrap_or(u64::MAX) != expected
        {
            return Err(usage("image dimensions do not match its pixel data"));
        }
        let page_id = self.page_object(page_number)?;
        let mut dict = Dictionary::new();
        dict.set(b"Type", Object::Name(b"XObject".to_vec()));
        dict.set(b"Subtype", Object::Name(b"Image".to_vec()));
        dict.set(b"Width", Object::Integer(i64::from(image.width)));
        dict.set(b"Height", Object::Integer(i64::from(image.height)));
        dict.set(
            b"ColorSpace",
            Object::Name(image.color_space.pdf_name().as_bytes().to_vec()),
        );
        dict.set(b"BitsPerComponent", Object::Integer(8));
        let stream = Stream::new(dict, image.data.clone());
        let image_id = add_object_checked(&mut self.inner, Object::Stream(stream))?;
        let image_name = add_xobject_resource(&mut self.inner, page_id, image_id)?;
        let graphics_name = add_opacity_resource(&mut self.inner, page_id, overlay.opacity)?;
        let graphics = graphics_name
            .map(|name| format!("/{name} gs\n"))
            .unwrap_or_default();
        let snippet = format!(
            "q\n{graphics}{} 0 0 {} {} {} cm\n/{image_name} Do\nQ\n",
            number_text(overlay.rect.width()),
            number_text(overlay.rect.height()),
            number_text(overlay.rect.x1),
            number_text(overlay.rect.y1),
        );
        append_page_content(&mut self.inner, page_id, snippet.as_bytes())?;
        self.touch();
        Ok(())
    }

    /// Add a URI link annotation to a page.
    ///
    /// Only `http` and `https` targets are accepted: other URI schemes
    /// (for example script-prefixed ones) could execute code in a viewer.
    /// The software never opens the target itself; a viewer follows it only
    /// when the user clicks it, through the operating system's handler.
    ///
    /// # Errors
    /// Usage error for an out-of-range page, an invalid rectangle, or a
    /// target that is not an `http`/`https` URI; unsupported-input category
    /// when the annotation cannot be attached.
    pub fn add_link_annotation(&mut self, link: &LinkAnnotation) -> Result<()> {
        self.require_in_range(&[link.page_number], "link annotation")?;
        validate_rect(link.rect, "link rectangle")?;
        validate_uri(&link.uri)?;
        let page_id = self.page_object(link.page_number)?;
        let mut dict = Dictionary::new();
        dict.set(b"Type", Object::Name(b"Annot".to_vec()));
        dict.set(b"Subtype", Object::Name(b"Link".to_vec()));
        dict.set(b"Rect", rect_object(link.rect));
        let border_width = link.border.map_or(0.0, |border| border.width.max(0.0));
        dict.set(
            b"Border",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                number_object(border_width),
            ]),
        );
        if let Some(border) = link.border {
            validate_color(border.color, "border colour")?;
            dict.set(
                b"C",
                Object::Array(border.color.iter().map(|c| number_object(*c)).collect()),
            );
        }
        dict.set(
            b"H",
            Object::Name(link.highlight.pdf_name().as_bytes().to_vec()),
        );
        if let Some(contents) = &link.contents {
            dict.set(b"Contents", Object::string_literal(contents.as_str()));
        }
        let mut action = Dictionary::new();
        action.set(b"S", Object::Name(b"URI".to_vec()));
        action.set(b"URI", Object::string_literal(link.uri.as_str()));
        dict.set(b"A", Object::Dictionary(action));
        if let Some(border) = link.border {
            if border.width > 0.0 {
                let appearance = link_appearance(link.rect, border)?;
                let appearance_id =
                    add_object_checked(&mut self.inner, Object::Stream(appearance))?;
                let mut ap = Dictionary::new();
                ap.set(b"N", Object::Reference(appearance_id));
                dict.set(b"AP", Object::Dictionary(ap));
            }
        }
        let annotation_id = add_object_checked(&mut self.inner, Object::Dictionary(dict))?;
        append_annotation(&mut self.inner, page_id, annotation_id);
        self.touch();
        Ok(())
    }

    /// Bake annotation appearances into page content and remove them.
    ///
    /// Widget annotations are left untouched (the interactive form is
    /// flattened by [`Document::flatten_form_fields`]). Link annotations are
    /// removed even when they have no appearance; a visible border is
    /// painted first so the page looks the same but carries no clickable
    /// object.
    ///
    /// # Errors
    /// Unsupported-input category when the page annotation arrays cannot be
    /// updated or an appearance cannot be added to the page.
    pub fn flatten_annotations(
        &mut self,
        options: &AnnotationFlattenOptions,
    ) -> Result<AnnotationFlattenSummary> {
        let mut summary = AnnotationFlattenSummary::default();
        for page_id in page_ids(&self.inner) {
            let existing = self
                .inner
                .get_dictionary(page_id)
                .ok()
                .and_then(|page| page.get(b"Annots").ok().cloned());
            let Some(existing) = existing else {
                continue;
            };
            let items = resolved_array_owned(&self.inner, &existing).unwrap_or_default();
            let mut kept: Vec<Object> = Vec::new();
            for item in items {
                let Some(annot) = resolved_dict_owned(&self.inner, &item) else {
                    kept.push(item);
                    summary.kept += 1;
                    continue;
                };
                let subtype =
                    crate::document::dict_name(&self.inner, &annot, b"Subtype").unwrap_or_default();
                if subtype == "Widget" {
                    kept.push(item);
                    continue;
                }
                let is_link = subtype == "Link";
                let selected = if is_link {
                    options.flatten_links
                } else {
                    options.flatten_annotations
                };
                if !selected {
                    kept.push(item);
                    summary.kept += 1;
                    continue;
                }
                let painted =
                    match crate::form_flatten::paint_annotation(&mut self.inner, page_id, &item) {
                        Ok(painted) => painted,
                        Err(err) => {
                            summary.warnings.push(format!(
                                "an annotation could not be painted and was kept: {err}"
                            ));
                            false
                        }
                    };
                if !painted && is_link {
                    if let Err(err) = paint_link_border(&mut self.inner, page_id, &annot) {
                        summary.warnings.push(format!(
                            "a link border could not be painted; the link was still removed: {err}"
                        ));
                    }
                }
                if painted || is_link {
                    if is_link {
                        summary.links_flattened += 1;
                    } else {
                        summary.annotations_flattened += 1;
                    }
                } else {
                    summary
                        .warnings
                        .push("an annotation without a usable appearance was kept".to_owned());
                    kept.push(item);
                    summary.kept += 1;
                }
            }
            match existing {
                Object::Reference(array_id) => {
                    if let Ok(object) = self.inner.get_object_mut(array_id) {
                        *object = Object::Array(kept);
                    }
                }
                _ => {
                    if let Ok(page) = self.inner.get_dictionary_mut(page_id) {
                        page.set(b"Annots", Object::Array(kept));
                    }
                }
            }
        }
        self.touch();
        Ok(summary)
    }

    /// Find the first literal text match on a page and return its region.
    ///
    /// Best effort: it understands the simple text-showing operators
    /// (`Tj`, `TJ`, `'`, `"`) of the page's own content streams, assumes a
    /// WinAnsi-compatible encoding, and estimates the width from average
    /// glyph metrics. Text inside form `XObject`s is not searched.
    ///
    /// # Errors
    /// Usage error for an out-of-range page or an empty search string;
    /// unsupported-input category when the page content cannot be read.
    pub fn find_text_region(
        &self,
        page_number: u32,
        needle: &str,
    ) -> Result<Option<crate::model::PageBox>> {
        if needle.is_empty() {
            return Err(usage("the text to find must not be empty"));
        }
        self.require_in_range(&[page_number], "text search")?;
        let page_id = self.page_object(page_number)?;
        let content = self
            .inner
            .get_page_content(page_id)
            .map_err(|_| unsupported("the page content cannot be read"))?;
        Ok(search_text(&content, needle))
    }

    /// Import pages from `source` so they start at a chosen position.
    ///
    /// `index` is the 0-based insertion point in the current page order:
    /// `0` inserts before the first page, `page_count()` appends at the end,
    /// and `n` inserts after page `n`. Outlines and forms are retargeted by
    /// the underlying import and reorder, and any loss is reported in the
    /// summary warnings.
    ///
    /// # Errors
    /// Usage error for an out-of-range insertion point or an invalid source
    /// selection.
    pub fn insert_pages_at(
        &mut self,
        source: &Document,
        page_numbers: &[u32],
        index: u32,
    ) -> Result<crate::model::OperationSummary> {
        let original = self.page_count();
        if index > original {
            return Err(usage(format!(
                "insertion point {index} is out of range; the document has {original} page(s)"
            )));
        }
        let import_summary = self.import_pages(source, page_numbers)?;
        let imported = self.page_count().saturating_sub(original);
        if imported == 0 {
            return Ok(import_summary);
        }
        let mut order: Vec<u32> = Vec::with_capacity(self.page_count() as usize);
        order.extend(1..=index);
        order.extend((original + 1)..=(original + imported));
        order.extend((index + 1)..=original);
        let reorder_summary = self.reorder_pages(&order)?;
        let mut warnings = import_summary.warnings;
        warnings.extend(reorder_summary.warnings);
        Ok(crate::model::OperationSummary {
            pages_before: original,
            pages_after: self.page_count(),
            warnings,
        })
    }

    fn page_object(&self, page_number: u32) -> Result<ObjectId> {
        self.inner
            .get_pages()
            .get(&page_number)
            .copied()
            .ok_or_else(|| usage(format!("page {page_number} is out of range")))
    }
}

// ---------------------------------------------------------------------------
// Geometry and text encoding
// ---------------------------------------------------------------------------

fn validate_color(color: [f64; 3], what: &str) -> Result<()> {
    for component in color {
        if !component.is_finite() || !(0.0..=1.0).contains(&component) {
            return Err(usage(format!("{what} components must be between 0 and 1")));
        }
    }
    Ok(())
}

fn validate_rect(rect: crate::model::PageBox, what: &str) -> Result<()> {
    let values = [rect.x1, rect.y1, rect.x2, rect.y2];
    if values.iter().any(|value| !value.is_finite()) || rect.width() <= 0.0 || rect.height() <= 0.0
    {
        return Err(usage(format!(
            "{what} needs finite coordinates and a positive width and height"
        )));
    }
    Ok(())
}

fn validate_uri(uri: &str) -> Result<()> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(usage("link target must not be empty"));
    }
    if trimmed.chars().any(char::is_control) || trimmed.contains(char::is_whitespace) {
        return Err(usage(
            "link target must be one URI without spaces or control characters",
        ));
    }
    let lowered = trimmed.to_ascii_lowercase();
    if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
        return Err(usage(
            "only http:// and https:// link targets are supported",
        ));
    }
    Ok(())
}

fn rect_object(rect: crate::model::PageBox) -> Object {
    Object::Array(vec![
        number_object(rect.x1),
        number_object(rect.y1),
        number_object(rect.x2),
        number_object(rect.y2),
    ])
}

/// Visible box of a page: crop box when present, else media box, in
/// unrotated page space.
pub(crate) fn visible_page_box(doc: &lopdf::Document, page_id: ObjectId) -> crate::model::PageBox {
    let media = inherited_raw(doc, page_id, b"MediaBox").and_then(|raw| box_from_array(doc, &raw));
    let crop = inherited_raw(doc, page_id, b"CropBox").and_then(|raw| box_from_array(doc, &raw));
    crop.or(media).unwrap_or(crate::model::PageBox {
        x1: 0.0,
        y1: 0.0,
        x2: 612.0,
        y2: 792.0,
    })
}

/// Margin used by corner presets, in points.
const PRESET_MARGIN: f64 = 36.0;

/// Baseline start of the text box for a placement.
fn placement_anchor(
    placement: TextPlacement,
    page: crate::model::PageBox,
    width: f64,
    height: f64,
) -> (f64, f64) {
    let (x, y) = match placement {
        TextPlacement::Absolute { x, y } => return (x, y),
        TextPlacement::Preset(preset) => match preset {
            TextPreset::TopLeft => (page.x1 + PRESET_MARGIN, page.y2 - PRESET_MARGIN - height),
            TextPreset::TopCenter => (
                page.x1 + (page.width() - width) / 2.0,
                page.y2 - PRESET_MARGIN - height,
            ),
            TextPreset::TopRight => (
                page.x2 - PRESET_MARGIN - width,
                page.y2 - PRESET_MARGIN - height,
            ),
            TextPreset::MiddleLeft => (
                page.x1 + PRESET_MARGIN,
                page.y1 + (page.height() - height) / 2.0,
            ),
            TextPreset::Center => (
                page.x1 + (page.width() - width) / 2.0,
                page.y1 + (page.height() - height) / 2.0,
            ),
            TextPreset::MiddleRight => (
                page.x2 - PRESET_MARGIN - width,
                page.y1 + (page.height() - height) / 2.0,
            ),
            TextPreset::BottomLeft => (page.x1 + PRESET_MARGIN, page.y1 + PRESET_MARGIN),
            TextPreset::BottomCenter => (
                page.x1 + (page.width() - width) / 2.0,
                page.y1 + PRESET_MARGIN,
            ),
            TextPreset::BottomRight => (page.x2 - PRESET_MARGIN - width, page.y1 + PRESET_MARGIN),
        },
    };
    (x, y)
}

/// Text matrix that rotates the text box around its centre.
fn text_matrix(x: f64, y: f64, width: f64, height: f64, radians: f64) -> [f64; 6] {
    let (sin, cos) = radians.sin_cos();
    let center_x = x + width / 2.0;
    let center_y = y + height / 2.0;
    [
        cos,
        sin,
        -sin,
        cos,
        center_x - cos * width / 2.0 + sin * height / 2.0,
        center_y - sin * width / 2.0 - cos * height / 2.0,
    ]
}

/// Approximate advance width of `text` at `size` for `font`.
///
/// Standard-font metrics are not embedded, so this uses per-character
/// average factors: exact for Courier (0.6 em), approximate otherwise.
/// Only centring and searched-text region widths depend on it.
#[must_use]
pub fn estimated_text_width(text: &str, size: f64, font: StandardFont) -> f64 {
    let mut units = 0.0;
    for ch in text.chars() {
        units += match font {
            StandardFont::Courier | StandardFont::CourierBold => 0.6,
            _ => match ch {
                '0'..='9' => 0.556,
                ' ' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' => 0.278,
                'i' | 'l' | 'j' | 'f' | 't' | 'r' => 0.3,
                'm' | 'w' => 0.85,
                'M' | 'W' => 0.9,
                'A'..='Z' => 0.667,
                'a'..='z' => 0.5,
                _ => 0.55,
            },
        };
    }
    units * size
}

/// WinAnsi-encoded text plus the number of replaced characters.
struct EncodedText {
    bytes: Vec<u8>,
    replaced: usize,
}

/// Map one character to a `WinAnsi` code.
fn win_ansi_code(ch: char) -> Option<u8> {
    match ch {
        '\u{20}'..='\u{7e}' => Some(u8::try_from(u32::from(ch)).ok()?),
        '\u{a0}'..='\u{ff}' => Some(u8::try_from(u32::from(ch)).ok()?),
        '\u{20ac}' => Some(0x80),
        '\u{201a}' => Some(0x82),
        '\u{192}' => Some(0x83),
        '\u{201e}' => Some(0x84),
        '\u{2026}' => Some(0x85),
        '\u{2020}' => Some(0x86),
        '\u{2021}' => Some(0x87),
        '\u{2c6}' => Some(0x88),
        '\u{2030}' => Some(0x89),
        '\u{160}' => Some(0x8a),
        '\u{2039}' => Some(0x8b),
        '\u{152}' => Some(0x8c),
        '\u{17d}' => Some(0x8e),
        '\u{2018}' => Some(0x91),
        '\u{2019}' => Some(0x92),
        '\u{201c}' => Some(0x93),
        '\u{201d}' => Some(0x94),
        '\u{2022}' => Some(0x95),
        '\u{2013}' => Some(0x96),
        '\u{2014}' => Some(0x97),
        '\u{2dc}' => Some(0x98),
        '\u{2122}' => Some(0x99),
        '\u{161}' => Some(0x9a),
        '\u{203a}' => Some(0x9b),
        '\u{153}' => Some(0x9c),
        '\u{17e}' => Some(0x9e),
        '\u{178}' => Some(0x9f),
        _ => None,
    }
}

fn encode_win_ansi(text: &str) -> EncodedText {
    let mut bytes = Vec::with_capacity(text.len());
    let mut replaced = 0;
    for ch in text.chars() {
        if let Some(code) = win_ansi_code(ch) {
            bytes.push(code);
        } else {
            bytes.push(b'?');
            replaced += 1;
        }
    }
    EncodedText { bytes, replaced }
}

/// Escape bytes for a PDF literal string.
fn escape_literal(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(bytes.len());
    for byte in bytes {
        match byte {
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(char::from(*byte)),
            other => {
                let _ = write!(out, "\\{other:03o}");
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Resource helpers
// ---------------------------------------------------------------------------

/// `/Resources` dictionary of a page as an indirect object id.
fn resources_id(doc: &mut lopdf::Document, page_id: ObjectId) -> Result<ObjectId> {
    materialize_page(doc, page_id)?;
    let resources = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Resources").ok().cloned());
    match resources {
        Some(Object::Reference(id)) => Ok(id),
        Some(Object::Dictionary(dict)) => {
            let id = add_object_checked(doc, Object::Dictionary(dict))?;
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            Ok(id)
        }
        Some(_) => Err(unsupported("the page resources entry is not a dictionary")),
        None => {
            let id = add_object_checked(doc, Object::Dictionary(Dictionary::new()))?;
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Resources", Object::Reference(id));
            }
            Ok(id)
        }
    }
}

/// A sub-dictionary of `/Resources` (Font, `XObject`, `ExtGState`), created
/// when absent.
fn resources_category(doc: &mut lopdf::Document, resources: ObjectId, key: &[u8]) -> Dictionary {
    doc.get_dictionary(resources)
        .ok()
        .and_then(|dict| dict.get(key).ok().cloned())
        .and_then(|object| resolved_dict_owned(doc, &object))
        .unwrap_or_default()
}

fn store_resources_category(
    doc: &mut lopdf::Document,
    resources: ObjectId,
    key: &[u8],
    category: Dictionary,
) -> Result<()> {
    doc.get_dictionary_mut(resources)
        .map_err(|_| unsupported("the page resources dictionary cannot be updated"))?
        .set(key, Object::Dictionary(category));
    Ok(())
}

fn fresh_name(category: &Dictionary, prefix: &str) -> String {
    for index in 0..10_000_u32 {
        let candidate = format!("{prefix}{index}");
        if !category.has(candidate.as_bytes()) {
            return candidate;
        }
    }
    format!("{prefix}overflow")
}

fn add_font_resource(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    font: StandardFont,
) -> Result<String> {
    let resources = resources_id(doc, page_id)?;
    let mut fonts = resources_category(doc, resources, b"Font");
    // Reuse an equivalent font already on the page.
    for (name, value) in &fonts {
        let Some(dict) = resolved_dict_owned(doc, value) else {
            continue;
        };
        let base = dict.get(b"BaseFont").ok().and_then(|object| {
            crate::document::resolve(doc, object).and_then(|resolved| match resolved {
                Object::Name(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
                _ => None,
            })
        });
        if base.as_deref() == Some(font.base_font()) {
            return Ok(String::from_utf8_lossy(name).into_owned());
        }
    }
    let name = fresh_name(&fonts, "MPF");
    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"Font".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Type1".to_vec()));
    dict.set(
        b"BaseFont",
        Object::Name(font.base_font().as_bytes().to_vec()),
    );
    dict.set(b"Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let id = add_object_checked(doc, Object::Dictionary(dict))?;
    fonts.set(name.as_bytes(), Object::Reference(id));
    store_resources_category(doc, resources, b"Font", fonts)?;
    Ok(name)
}

/// Add an `/ExtGState` for `opacity`; `None` for fully opaque content.
fn add_opacity_resource(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    opacity: f64,
) -> Result<Option<String>> {
    if (opacity - 1.0).abs() < f64::EPSILON {
        return Ok(None);
    }
    let resources = resources_id(doc, page_id)?;
    let mut states = resources_category(doc, resources, b"ExtGState");
    let name = fresh_name(&states, "MPGS");
    let mut state = Dictionary::new();
    state.set(b"Type", Object::Name(b"ExtGState".to_vec()));
    state.set(b"ca", number_object(opacity));
    state.set(b"CA", number_object(opacity));
    let id = add_object_checked(doc, Object::Dictionary(state))?;
    states.set(name.as_bytes(), Object::Reference(id));
    store_resources_category(doc, resources, b"ExtGState", states)?;
    Ok(Some(name))
}

fn add_xobject_resource(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    xobject: ObjectId,
) -> Result<String> {
    let resources = resources_id(doc, page_id)?;
    let mut objects = resources_category(doc, resources, b"XObject");
    let name = fresh_name(&objects, "MPIm");
    objects.set(name.as_bytes(), Object::Reference(xobject));
    store_resources_category(doc, resources, b"XObject", objects)?;
    Ok(name)
}

/// Append a dictionary entry to a page's `/Annots` array.
fn append_annotation(doc: &mut lopdf::Document, page_id: ObjectId, annotation: ObjectId) {
    let existing = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Annots").ok().cloned());
    match existing {
        Some(Object::Reference(array_id)) => {
            let mut items = doc
                .get_object(array_id)
                .ok()
                .and_then(|object| match object {
                    Object::Array(items) => Some(items.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            items.push(Object::Reference(annotation));
            if let Ok(object) = doc.get_object_mut(array_id) {
                *object = Object::Array(items);
            }
        }
        Some(Object::Array(mut items)) => {
            items.push(Object::Reference(annotation));
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(b"Annots", Object::Array(items));
            }
        }
        _ => {
            if let Ok(page) = doc.get_dictionary_mut(page_id) {
                page.set(
                    b"Annots",
                    Object::Array(vec![Object::Reference(annotation)]),
                );
            }
        }
    }
}

/// Appearance stream drawing a link border inside `rect`.
fn link_appearance(rect: crate::model::PageBox, border: LinkBorder) -> Result<Stream> {
    let width = rect.width();
    let height = rect.height();
    if width <= 0.0 || height <= 0.0 {
        return Err(usage("link rectangle must be positive"));
    }
    let line = border.width.max(0.1);
    let inset = line / 2.0;
    let dash = if border.dashed { "[3 2] 0 d\n" } else { "" };
    let content = format!(
        "q\n{} {} {} RG\n{} {dash}{} {} {} {} re S\nQ\n",
        number_text(border.color[0]),
        number_text(border.color[1]),
        number_text(border.color[2]),
        number_text(line),
        number_text(inset),
        number_text(inset),
        number_text(width - line),
        number_text(height - line),
    );
    let mut dict = Dictionary::new();
    dict.set(b"Type", Object::Name(b"XObject".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Form".to_vec()));
    dict.set(b"FormType", Object::Integer(1));
    dict.set(
        b"BBox",
        Object::Array(vec![
            number_object(0.0),
            number_object(0.0),
            number_object(width),
            number_object(height),
        ]),
    );
    dict.set(b"Resources", Object::Dictionary(Dictionary::new()));
    Ok(Stream::new(dict, content.into_bytes()))
}

/// Paint a link's visible border directly into page content.
fn paint_link_border(
    doc: &mut lopdf::Document,
    page_id: ObjectId,
    annot: &Dictionary,
) -> Result<()> {
    let width = annot
        .get(b"Border")
        .ok()
        .and_then(|object| resolved_array_owned(doc, object))
        .and_then(|items| {
            items
                .get(2)
                .and_then(|item| crate::document::float_value(doc, item))
        })
        .or_else(|| {
            annot
                .get(b"BS")
                .ok()
                .and_then(|object| resolved_dict_owned(doc, object))
                .and_then(|dict| {
                    dict.get(b"W")
                        .ok()
                        .and_then(|item| crate::document::float_value(doc, item))
                })
        })
        .unwrap_or(0.0);
    if width <= 0.0 {
        return Ok(());
    }
    let rect = annot
        .get(b"Rect")
        .ok()
        .and_then(|object| box_from_array(doc, object));
    let Some(rect) = rect else {
        return Ok(());
    };
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return Ok(());
    }
    let color = annot
        .get(b"C")
        .ok()
        .and_then(|object| resolved_array_owned(doc, object))
        .map_or([0.0, 0.0, 1.0], |items| {
            let mut color = [0.0_f64; 3];
            for (slot, item) in color.iter_mut().zip(items.iter()) {
                *slot = crate::document::float_value(doc, item).unwrap_or(0.0);
            }
            color
        });
    let snippet = format!(
        "q\n{} {} {} RG\n{} w\n{} {} {} {} re S\nQ\n",
        number_text(color[0]),
        number_text(color[1]),
        number_text(color[2]),
        number_text(width),
        number_text(rect.x1),
        number_text(rect.y1),
        number_text(rect.width()),
        number_text(rect.height()),
    );
    append_page_content(doc, page_id, snippet.as_bytes())
}

/// Append a content snippet to a page, creating or extending its content.
fn append_page_content(doc: &mut lopdf::Document, page_id: ObjectId, snippet: &[u8]) -> Result<()> {
    crate::form_flatten::append_page_content(doc, page_id, snippet)
}

// ---------------------------------------------------------------------------
// Text search
// ---------------------------------------------------------------------------

/// One token of a page content stream, as far as text search needs it.
pub(crate) enum ContentToken {
    Number(f64),
    Text(Vec<u8>),
    Array(Vec<ContentToken>),
    Operator(String),
    Other,
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

pub(crate) fn tokenize_content(content: &[u8]) -> Vec<ContentToken> {
    let mut tokens = Vec::new();
    let mut stack: Vec<Vec<ContentToken>> = Vec::new();
    let mut current: Vec<ContentToken> = Vec::new();
    let mut index = 0_usize;
    while index < content.len() {
        let byte = content[index];
        if is_whitespace(byte) {
            index += 1;
            continue;
        }
        if byte == b'%' {
            while index < content.len() && content[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        match byte {
            b'(' => {
                let (bytes, next) = read_literal_string(content, index);
                current.push(ContentToken::Text(bytes));
                index = next;
            }
            b'<' if content.get(index + 1) == Some(&b'<') => {
                index += 2;
            }
            b'>' if content.get(index + 1) == Some(&b'>') => {
                index += 2;
            }
            b'<' => {
                let (bytes, next) = read_hex_string(content, index);
                current.push(ContentToken::Text(bytes));
                index = next;
            }
            b'[' => {
                stack.push(std::mem::take(&mut current));
                index += 1;
            }
            b']' => {
                let items = std::mem::take(&mut current);
                let parent = stack.pop().unwrap_or_default();
                current = parent;
                current.push(ContentToken::Array(items));
                index += 1;
            }
            b'/' => {
                index += 1;
                while index < content.len()
                    && !is_whitespace(content[index])
                    && !is_delimiter(content[index])
                {
                    index += 1;
                }
                current.push(ContentToken::Other);
            }
            b')' | b'{' | b'}' => index += 1,
            _ => {
                let start = index;
                while index < content.len()
                    && !is_whitespace(content[index])
                    && !is_delimiter(content[index])
                {
                    index += 1;
                }
                if start == index {
                    index += 1;
                    continue;
                }
                let text = String::from_utf8_lossy(&content[start..index]).into_owned();
                if let Ok(number) = text.parse::<f64>() {
                    current.push(ContentToken::Number(number));
                } else {
                    if text == "BI" {
                        // Inline image data is binary: stop interpreting.
                        tokens.append(&mut current);
                        return tokens;
                    }
                    current.push(ContentToken::Operator(text));
                }
            }
        }
    }
    tokens.append(&mut current);
    tokens
}

fn read_literal_string(content: &[u8], start: usize) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut depth = 1_usize;
    let mut index = start + 1;
    while index < content.len() {
        let byte = content[index];
        match byte {
            b'\\' => {
                index += 1;
                let Some(escaped) = content.get(index).copied() else {
                    break;
                };
                match escaped {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'0'..=b'7' => {
                        let mut value = u32::from(escaped - b'0');
                        for _ in 0..2 {
                            match content.get(index + 1).copied() {
                                Some(next @ b'0'..=b'7') => {
                                    value = value * 8 + u32::from(next - b'0');
                                    index += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push(u8::try_from(value % 256).unwrap_or(0));
                    }
                    b'\n' => {}
                    b'\r' => {
                        if content.get(index + 1) == Some(&b'\n') {
                            index += 1;
                        }
                    }
                    other => out.push(other),
                }
                index += 1;
            }
            b'(' => {
                depth += 1;
                out.push(byte);
                index += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return (out, index + 1);
                }
                out.push(byte);
                index += 1;
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    (out, index)
}

fn read_hex_string(content: &[u8], start: usize) -> (Vec<u8>, usize) {
    let mut digits: Vec<u8> = Vec::new();
    let mut index = start + 1;
    while index < content.len() && content[index] != b'>' {
        let byte = content[index];
        if byte.is_ascii_hexdigit() {
            digits.push(byte);
        }
        index += 1;
    }
    if digits.len() % 2 == 1 {
        digits.push(b'0');
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    for pair in digits.chunks(2) {
        let text = String::from_utf8_lossy(pair);
        if let Ok(value) = u8::from_str_radix(&text, 16) {
            out.push(value);
        }
    }
    (out, (index + 1).min(content.len()))
}

/// Text state while walking a content stream.
#[derive(Default)]
struct TextState {
    font_size: f64,
    matrix: [f64; 6],
    line_matrix: [f64; 6],
    line_text: String,
    line_x: f64,
    line_y: f64,
}

fn multiply_translate(matrix: [f64; 6], tx: f64, ty: f64) -> [f64; 6] {
    [
        matrix[0],
        matrix[1],
        matrix[2],
        matrix[3],
        matrix[4] + tx * matrix[0] + ty * matrix[2],
        matrix[5] + tx * matrix[1] + ty * matrix[3],
    ]
}

/// Every distinct occurrence of `needle` in a page content stream.
///
/// One pass is made over the content operators. Each text line buffer is
/// searched in full, so neither a line break nor a previous match can hide a
/// later occurrence. Capped at 64 results so a hostile stream cannot force
/// unbounded work.
pub(crate) fn search_text_all(content: &[u8], needle: &str) -> Vec<crate::model::PageBox> {
    let mut out = Vec::new();
    let tokens = tokenize_content(content);
    let mut stack: Vec<ContentToken> = Vec::new();
    let mut state = TextState {
        font_size: 12.0,
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        line_matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        ..TextState::default()
    };
    for token in tokens {
        let ContentToken::Operator(operator) = token else {
            stack.push(token);
            continue;
        };
        let numbers: Vec<f64> = stack
            .iter()
            .filter_map(|item| match item {
                ContentToken::Number(value) => Some(*value),
                _ => None,
            })
            .collect();
        match operator.as_str() {
            "BT" => {
                state.matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                state.line_matrix = state.matrix;
                state.line_text.clear();
            }
            "Tf" => {
                if let Some(size) = numbers.last() {
                    state.font_size = *size;
                }
            }
            "Tm" if numbers.len() >= 6 => {
                let mut matrix = [0.0_f64; 6];
                for (slot, value) in matrix.iter_mut().zip(numbers[numbers.len() - 6..].iter()) {
                    *slot = *value;
                }
                state.matrix = matrix;
                state.line_matrix = matrix;
                state.line_text.clear();
            }
            "Td" | "TD" if numbers.len() >= 2 => {
                let tx = numbers[numbers.len() - 2];
                let ty = numbers[numbers.len() - 1];
                state.line_matrix = multiply_translate(state.line_matrix, tx, ty);
                state.matrix = state.line_matrix;
                if ty != 0.0 {
                    state.line_text.clear();
                }
            }
            "T*" => {
                state.line_matrix =
                    multiply_translate(state.line_matrix, 0.0, -state.font_size * 1.2);
                state.matrix = state.line_matrix;
                state.line_text.clear();
            }
            "Tj" | "'" | "\"" => {
                if matches!(operator.as_str(), "'" | "\"") {
                    state.line_matrix =
                        multiply_translate(state.line_matrix, 0.0, -state.font_size * 1.2);
                    state.matrix = state.line_matrix;
                    state.line_text.clear();
                }
                if let Some(ContentToken::Text(bytes)) = stack.last() {
                    show_text_all(&mut state, bytes, needle, &mut out);
                }
            }
            "TJ" => {
                if let Some(ContentToken::Array(items)) = stack.last() {
                    let mut combined = Vec::new();
                    for item in items {
                        if let ContentToken::Text(bytes) = item {
                            combined.extend_from_slice(bytes);
                        }
                    }
                    show_text_all(&mut state, &combined, needle, &mut out);
                }
            }
            _ => {}
        }
        stack.clear();
        if out.len() >= 64 {
            break;
        }
    }
    out
}

fn search_text(content: &[u8], needle: &str) -> Option<crate::model::PageBox> {
    search_text_all(content, needle).into_iter().next()
}

/// Every text line of a content stream as `(text, x, y, font_size)`.
///
/// The walk is the same one text search uses: simple content streams only,
/// strings decoded from the operators, no font `ToUnicode` mapping. Lines
/// are split where the stream starts a new line (`T*`, a vertical `Td`,
/// `Tm`, or a new text object) and flushed at the end.
pub(crate) fn text_lines(content: &[u8]) -> Vec<(String, f64, f64, f64)> {
    let mut out = Vec::new();
    let tokens = tokenize_content(content);
    let mut stack: Vec<ContentToken> = Vec::new();
    let mut state = TextState {
        font_size: 12.0,
        matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        line_matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        ..TextState::default()
    };
    let flush = |state: &mut TextState, out: &mut Vec<(String, f64, f64, f64)>| {
        if !state.line_text.is_empty() {
            out.push((
                std::mem::take(&mut state.line_text),
                state.line_x,
                state.line_y,
                state.font_size,
            ));
        }
    };
    for token in tokens {
        let ContentToken::Operator(operator) = token else {
            stack.push(token);
            continue;
        };
        let numbers: Vec<f64> = stack
            .iter()
            .filter_map(|item| match item {
                ContentToken::Number(value) => Some(*value),
                _ => None,
            })
            .collect();
        match operator.as_str() {
            "BT" => {
                flush(&mut state, &mut out);
                state.matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
                state.line_matrix = state.matrix;
            }
            "Tf" => {
                if let Some(size) = numbers.last() {
                    state.font_size = *size;
                }
            }
            "Tm" if numbers.len() >= 6 => {
                flush(&mut state, &mut out);
                let mut matrix = [0.0_f64; 6];
                for (slot, value) in matrix.iter_mut().zip(numbers[numbers.len() - 6..].iter()) {
                    *slot = *value;
                }
                state.matrix = matrix;
                state.line_matrix = matrix;
            }
            "Td" | "TD" if numbers.len() >= 2 => {
                let tx = numbers[numbers.len() - 2];
                let ty = numbers[numbers.len() - 1];
                if ty != 0.0 {
                    flush(&mut state, &mut out);
                }
                state.line_matrix = multiply_translate(state.line_matrix, tx, ty);
                state.matrix = state.line_matrix;
            }
            "T*" => {
                flush(&mut state, &mut out);
                state.line_matrix =
                    multiply_translate(state.line_matrix, 0.0, -state.font_size * 1.2);
                state.matrix = state.line_matrix;
            }
            "Tj" | "'" | "\"" => {
                if matches!(operator.as_str(), "'" | "\"") {
                    flush(&mut state, &mut out);
                    state.line_matrix =
                        multiply_translate(state.line_matrix, 0.0, -state.font_size * 1.2);
                    state.matrix = state.line_matrix;
                }
                if let Some(ContentToken::Text(bytes)) = stack.last() {
                    append_line_text(&mut state, bytes);
                }
            }
            "TJ" => {
                if let Some(ContentToken::Array(items)) = stack.last() {
                    let mut combined = Vec::new();
                    for item in items {
                        if let ContentToken::Text(bytes) = item {
                            combined.extend_from_slice(bytes);
                        }
                    }
                    append_line_text(&mut state, &combined);
                }
            }
            _ => {}
        }
        stack.clear();
    }
    flush(&mut state, &mut out);
    out
}

/// Decode a simple-font PDF string using `WinAnsiEncoding` (CP1252).
///
/// Standard Type 1 fonts in generated PDFs use `WinAnsiEncoding`: bytes
/// `0x00..=0x7F` are ASCII, `0x80..=0x9F` are the `WinAnsi` punctuation and
/// currency repertoire, and `0xA0..=0xFF` map to the matching Latin-1 code
/// point. Bytes that have no `WinAnsi` meaning keep the safe replacement
/// character instead of turning into mojibake or silently disappearing.
///
/// Fonts with another (or unknown) encoding are not interpreted: callers that
/// need a different repertoire must provide an explicit `ToUnicode` mapping.
/// Decoding a non-WinAnsi byte string with this table may still produce the
/// replacement character for undefined code points, which is deliberately
/// safe rather than guessing.
pub(crate) fn decode_winansi(bytes: &[u8]) -> String {
    const SPECIALS: [u32; 32] = [
        0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
        0x2039, 0x0152, 0xFFFD, 0x017D, 0xFFFD, 0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
        0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0xFFFD, 0x017E, 0x0178,
    ];
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        let codepoint = match byte {
            0x00..=0x7F | 0xA0..=0xFF => u32::from(byte),
            0x80..=0x9F => SPECIALS[usize::from(byte - 0x80)],
        };
        // `char::from_u32` only fails for surrogate code points, which cannot
        // appear in the tables above; keep the same fallback for defence.
        out.push(char::from_u32(codepoint).unwrap_or('\u{FFFD}'));
    }
    out
}

/// Append shown text to the current line, recording the line origin.
fn append_line_text(state: &mut TextState, bytes: &[u8]) {
    if state.line_text.is_empty() {
        state.line_x = state.matrix[4];
        state.line_y = state.matrix[5];
    }
    state.line_text.push_str(&decode_winansi(bytes));
}

/// Append every occurrence contained in the text just shown.
///
/// Searching only the newly appended slice keeps earlier matches from being
/// reported twice, while the per-line reset above lets occurrences on later
/// lines be found even when a previous line already produced a match.
fn show_text_all(
    state: &mut TextState,
    bytes: &[u8],
    needle: &str,
    out: &mut Vec<crate::model::PageBox>,
) {
    if needle.is_empty() || out.len() >= 64 {
        return;
    }
    let text = decode_winansi(bytes);
    if state.line_text.is_empty() {
        state.line_x = state.matrix[4];
        state.line_y = state.matrix[5];
    }
    let offset = state.line_text.len();
    state.line_text.push_str(&text);
    let match_width = estimated_text_width(needle, state.font_size, StandardFont::Helvetica);
    let mut search_from = offset;
    while let Some(relative) = state
        .line_text
        .get(search_from..)
        .and_then(|tail| tail.find(needle))
    {
        let position = search_from + relative;
        if position + needle.len() > state.line_text.len() {
            break;
        }
        let prefix = &state.line_text[..position];
        let width = estimated_text_width(prefix, state.font_size, StandardFont::Helvetica);
        out.push(crate::model::PageBox {
            x1: state.line_x + width,
            y1: state.line_y - state.font_size * 0.2,
            x2: state.line_x + width + match_width,
            y2: state.line_y + state.font_size,
        });
        search_from = position + needle.len();
        if out.len() >= 64 {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::{
        AnnotationFlattenOptions, ImageOverlay, LinkAnnotation, LinkBorder, LinkHighlight,
        PdfImage, StandardFont, TextOverlay, TextPlacement, TextPreset, estimated_text_width,
    };
    use crate::model::PageBox;
    use crate::{Document, PdfEngine};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    /// Minimal three-page document; each page carries its own content.
    fn sample_document() -> TestResult<Document> {
        let mut objects: Vec<(u32, String)> = Vec::new();
        objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));
        let page_ids: Vec<u32> = (0..3).map(|index| 3 + index * 2).collect();
        let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
        objects.push((
            2,
            format!("<< /Type /Pages /Kids [{}] /Count 3 >>", kids.join(" ")),
        ));
        for (index, page_id) in page_ids.iter().enumerate() {
            let content = format!(
                "BT /F1 12 Tf 20 {} Td (page {}) Tj ET",
                700 - index * 20,
                index + 1
            );
            let content_id = page_id + 1;
            objects.push((
                *page_id,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 800] /Contents {content_id} 0 R /Resources << >> >>"
                ),
            ));
            objects.push((
                content_id,
                format!(
                    "<< /Length {} >>\nstream\n{content}\nendstream",
                    content.len()
                ),
            ));
        }
        let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets: Vec<(u32, usize)> = Vec::new();
        for (number, body) in &objects {
            offsets.push((*number, out.len()));
            out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
        }
        let xref_start = out.len();
        let size = u32::try_from(objects.len())? + 1;
        out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for number in 1..size {
            let offset = offsets
                .iter()
                .find(|(candidate, _)| *candidate == number)
                .map_or(0, |(_, offset)| *offset);
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n")
                .as_bytes(),
        );
        Ok(Document::open_from_bytes(&out, None)?)
    }

    fn page_content(document: &Document, page: u32) -> TestResult<String> {
        let page_id = document
            .inner
            .get_pages()
            .get(&page)
            .copied()
            .ok_or("missing page")?;
        let bytes = document.inner.get_page_content(page_id)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    #[test]
    fn simple_font_winansi_text_is_decoded_for_extraction() {
        assert_eq!(
            super::decode_winansi(b"Caf\xe9 \x96 \x97 \x93quoted\x94 \x80 100"),
            "Caf\u{e9} \u{2013} \u{2014} \u{201c}quoted\u{201d} \u{20ac} 100"
        );
        let lines =
            super::text_lines(b"BT /F1 12 Tf 20 700 Td (Caf\xe9 \x96 \x93quoted\x94 \x80) Tj ET");
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].0,
            "Caf\u{e9} \u{2013} \u{201c}quoted\u{201d} \u{20ac}"
        );
    }

    #[test]
    fn simple_font_undefined_winansi_bytes_use_safe_fallback() {
        assert_eq!(
            super::decode_winansi(&[0x81, 0x8D, 0x8F, 0x90, 0x9D]),
            "\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}\u{FFFD}"
        );
    }

    #[test]
    fn winansi_search_finds_non_ascii_needle() {
        let boxes = super::search_text_all(b"BT /F1 12 Tf 20 700 Td (Caf\xe9) Tj ET", "Caf\u{e9}");
        assert_eq!(boxes.len(), 1);
    }

    #[test]
    fn text_overlay_appends_content_and_reuses_standard_font() -> TestResult<()> {
        let mut document = sample_document()?;
        let overlay = TextOverlay::new("Confidential")
            .at(TextPreset::Center)
            .size(24.0)
            .rotation(45.0);
        document.add_text_overlay(1, &overlay)?;
        let content = page_content(&document, 1)?;
        assert!(content.contains("(Confidential) Tj"));
        assert!(content.contains("/MPF0 24 Tf"));
        // Second overlay on the same page reuses the font resource.
        document.add_text_overlay(1, &overlay)?;
        let content = page_content(&document, 1)?;
        assert_eq!(content.matches("/MPF0").count(), 2);
        assert!(!page_content(&document, 2)?.contains("Confidential"));
        Ok(())
    }

    #[test]
    fn text_overlay_replaces_non_winansi_glyphs() -> TestResult<()> {
        let mut document = sample_document()?;
        let summary = document.add_text_overlay(1, &TextOverlay::new("caf\u{e9} \u{4f60}"))?;
        assert_eq!(summary.glyphs_replaced, 1);
        let content = page_content(&document, 1)?;
        assert!(content.contains("caf\u{e9} ?") || content.contains("caf\\351 ?"));
        Ok(())
    }

    #[test]
    fn image_overlay_adds_an_xobject() -> TestResult<()> {
        let mut document = sample_document()?;
        let image = PdfImage::new(
            2,
            2,
            super::ImageColorSpace::Rgb,
            vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0],
        )?;
        let overlay = ImageOverlay::new(
            image,
            PageBox {
                x1: 10.0,
                y1: 20.0,
                x2: 110.0,
                y2: 120.0,
            },
        )
        .opacity(0.5);
        document.add_image_overlay(2, &overlay)?;
        let content = page_content(&document, 2)?;
        assert!(content.contains("/MPIm0 Do"));
        assert!(content.contains("100 0 0 100 10 20 cm"));
        assert!(content.contains("/MPGS0 gs"));
        Ok(())
    }

    #[test]
    fn link_annotations_are_clickable_until_flattened() -> TestResult<()> {
        let mut document = sample_document()?;
        let link = LinkAnnotation::new(
            1,
            PageBox {
                x1: 20.0,
                y1: 700.0,
                x2: 120.0,
                y2: 716.0,
            },
            "https://example.com/docs",
        )
        .border(Some(LinkBorder::default()))
        .highlight(LinkHighlight::Outline)
        .contents("Open the documentation");
        document.add_link_annotation(&link)?;
        let info = document.inspect();
        let links: Vec<_> = info
            .annotations
            .iter()
            .filter(|annotation| annotation.subtype == "Link")
            .collect();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].page_number, 1);

        let summary = document.flatten_annotations(&AnnotationFlattenOptions::links())?;
        assert_eq!(summary.links_flattened, 1);
        let info = document.inspect();
        assert!(
            info.annotations
                .iter()
                .all(|annotation| annotation.subtype != "Link"),
            "flattening must remove the clickable link"
        );
        assert!(
            page_content(&document, 1)?.contains(" Do"),
            "the link appearance must be painted into the page content"
        );
        Ok(())
    }

    #[test]
    fn non_http_targets_and_bad_rectangles_are_rejected() -> TestResult<()> {
        let mut document = sample_document()?;
        let rect = PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: 10.0,
            y2: 10.0,
        };
        for uri in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://example.com/a b",
        ] {
            let err = document
                .add_link_annotation(&LinkAnnotation::new(1, rect, uri))
                .err()
                .ok_or("expected rejection")?;
            assert_eq!(err.exit_code(), 2, "uri {uri:?}");
        }
        let bad = PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: 0.0,
            y2: 10.0,
        };
        let err = document
            .add_link_annotation(&LinkAnnotation::new(1, bad, "https://example.com"))
            .err()
            .ok_or("expected rejection")?;
        assert_eq!(err.exit_code(), 2);
        Ok(())
    }

    #[test]
    fn text_search_finds_a_literal_string() -> TestResult<()> {
        let document = sample_document()?;
        let region = document.find_text_region(2, "page 2")?;
        let region = region.ok_or("the fixture text must be found")?;
        assert!(region.width() > 0.0);
        assert!((region.y1 - 680.0).abs() < 30.0, "y={}", region.y1);
        assert!(document.find_text_region(2, "no such text")?.is_none());
        Ok(())
    }

    #[test]
    fn pages_insert_at_start_middle_and_end() -> TestResult<()> {
        let engine = PdfEngine::new();
        let _ = engine;
        let source = sample_document()?;
        let mut target = sample_document()?;
        let summary = target.insert_pages_at(&source, &[2], 0)?;
        assert_eq!(summary.pages_after, 4);
        // The inserted page is the source page 2, which says "page 2".
        let first = page_content(&target, 1)?;
        assert!(first.contains("page 2"));
        let second = page_content(&target, 2)?;
        assert!(second.contains("page 1"));

        let mut target = sample_document()?;
        target.insert_pages_at(&source, &[1], 2)?;
        assert!(page_content(&target, 2)?.contains("page 2"));
        assert!(page_content(&target, 3)?.contains("page 1"));

        let mut target = sample_document()?;
        target.insert_pages_at(&source, &[3], 3)?;
        assert!(page_content(&target, 4)?.contains("page 3"));
        Ok(())
    }

    #[test]
    fn width_estimation_is_monotonic_and_font_aware() {
        let helvetica = estimated_text_width("Hello", 12.0, StandardFont::Helvetica);
        assert!(helvetica > 0.0);
        assert!(estimated_text_width("Hello, world", 12.0, StandardFont::Helvetica) > helvetica);
        let width = estimated_text_width("abcd", 10.0, StandardFont::Courier);
        assert!((width - 24.0).abs() < 1e-9, "width={width}");
    }

    #[test]
    fn text_placement_reports_stable_names() {
        assert_eq!(
            TextPlacement::Preset(TextPreset::TopLeft).as_str(),
            "top-left"
        );
        assert_eq!(
            TextPlacement::Absolute { x: 10.0, y: 20.0 }.as_str(),
            "10,20"
        );
    }
}
