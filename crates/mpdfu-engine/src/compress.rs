//! Size/quality compression profiles on [`Document`].
//!
//! The engine owns PDF writing, so compression is implemented here rather
//! than in a frontend. Four profiles are supported:
//!
//! - [`CompressionProfile::Screen`] — images are capped at 150 dpi and
//!   re-encoded as JPEG at moderate quality; other streams are losslessly
//!   recompressed and unreferenced objects are removed.
//! - [`CompressionProfile::Ebook`] — the same pipeline at 300 dpi and
//!   higher JPEG quality, intended for on-screen reading.
//! - [`CompressionProfile::Printer`] — **lossless**: no image is
//!   downsampled or re-encoded; only redundant streams are compressed and
//!   unreferenced objects are removed.
//! - [`CompressionProfile::Custom`] — explicit dpi cap and JPEG quality,
//!   both range-checked.
//!
//! Text, vector content, outlines, forms, annotations, metadata and
//! attachments are never rewritten by a profile. An image is capped at
//! `page_width_points * dpi / 72` (and likewise for height), i.e. the
//! profile dpi assumes the image spans the page it is drawn on; smaller
//! images keep their resolution. Images whose codec cannot be decoded
//! (JPX/JBIG2/CCITT) are left alone and reported in
//! [`CompressionSummary::warnings`]. Vector-only documents are reported
//! honestly: no fake reduction is claimed.
//!
//! ## Quality rubric
//!
//! [`compression_quality_score`] compares two same-size RGBA renders and
//! maps a PSNR-like measurement onto a documented 1..=5 scale. A score of
//! **4** (PSNR >= 32 dB) or better is the Ebook text-page acceptance
//! threshold. Hero text is vector and is untouched by the profiles, so an
//! unchanged text page scores 5.

use std::collections::HashMap;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, RgbImage};
use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_runtime::{MpdfuError, Result};

use crate::document::Document;
use crate::model::RenderedPage;

/// A lossless/lossy size/quality profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionProfile {
    /// 150 dpi image cap, JPEG quality 60.
    Screen,
    /// 300 dpi image cap, JPEG quality 78.
    Ebook,
    /// Lossless stream cleanup only: no downsampling and no re-encoding.
    Printer,
    /// Explicit image dpi cap (24..=1200) and JPEG quality (10..=100).
    Custom {
        /// Maximum effective image resolution in dpi.
        dpi: u32,
        /// JPEG quality in `10..=100`.
        quality: u8,
    },
}

impl CompressionProfile {
    /// Parse a profile name (`screen`, `ebook`, `printer`, `custom`).
    ///
    /// `custom` alone needs `--dpi` and `--quality` and is accepted by the
    /// parser so the CLI can validate those companion flags in one place.
    ///
    /// # Errors
    /// Usage error for an unknown profile name.
    pub fn parse(text: &str) -> Result<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "screen" => Ok(Self::Screen),
            "ebook" => Ok(Self::Ebook),
            "printer" => Ok(Self::Printer),
            "custom" => Ok(Self::Custom {
                dpi: 300,
                quality: 78,
            }),
            other => Err(MpdfuError::usage(format!(
                "unknown compression profile '{other}'; use screen, ebook, printer, or custom"
            ))),
        }
    }

    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Ebook => "ebook",
            Self::Printer => "printer",
            Self::Custom { .. } => "custom",
        }
    }

    /// Whether images may be downsampled/re-encoded.
    #[must_use]
    pub const fn is_lossless(self) -> bool {
        matches!(self, Self::Printer)
    }

    /// Effective image dpi cap, or `None` for the lossless profile.
    #[must_use]
    pub const fn dpi_cap(self) -> Option<u32> {
        match self {
            Self::Screen => Some(150),
            Self::Ebook => Some(300),
            Self::Printer => None,
            Self::Custom { dpi, .. } => Some(dpi),
        }
    }

    /// Effective JPEG quality, or `None` for the lossless profile.
    #[must_use]
    pub const fn jpeg_quality(self) -> Option<u8> {
        match self {
            Self::Screen => Some(60),
            Self::Ebook => Some(78),
            Self::Printer => None,
            Self::Custom { quality, .. } => Some(quality),
        }
    }

    /// Build a validated custom profile.
    ///
    /// # Errors
    /// Usage error when `dpi` or `quality` is outside its documented range.
    pub fn custom(dpi: u32, quality: u8) -> Result<Self> {
        if !(24..=1200).contains(&dpi) {
            return Err(MpdfuError::usage(
                "custom compression dpi must be between 24 and 1200",
            ));
        }
        if !(10..=100).contains(&quality) {
            return Err(MpdfuError::usage(
                "custom compression quality must be between 10 and 100",
            ));
        }
        Ok(Self::Custom { dpi, quality })
    }
}

/// What one compression run changed. Size figures are deliberately not
/// stored here: callers compute them from the exact bytes they write, which
/// keeps reported sizes within the documented tolerance.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompressionSummary {
    /// Profile used.
    pub profile: &'static str,
    /// Page count (unchanged by a profile).
    pub pages: u32,
    /// Number of image `XObjects` considered.
    pub images_seen: usize,
    /// Images whose pixel dimensions were reduced.
    pub images_downsampled: usize,
    /// Images re-encoded to JPEG.
    pub images_reencoded: usize,
    /// Unreferenced objects removed.
    pub objects_removed: usize,
    /// Images skipped because their codec cannot be decoded.
    pub images_skipped: usize,
    /// Non-fatal details (skipped codecs, discarded soft masks, and so on).
    pub warnings: Vec<String>,
}

/// A preview computed from the *actual* proposed output.
#[derive(Debug, Clone)]
pub struct CompressionPreview {
    /// Exact size of the source file in bytes.
    pub source_bytes: u64,
    /// Exact size of the proposed output in bytes.
    pub projected_bytes: u64,
    /// Signed size change (`projected - source`).
    pub delta_bytes: i64,
    /// `projected / source`, or `1.0` for an empty source.
    pub ratio: f64,
    /// Representative page rendered from the proposed output.
    pub page: RenderedPage,
    /// What the preview operation changed.
    pub summary: CompressionSummary,
}

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Compress this document in memory using `profile`.
///
/// The document is mutated; nothing reaches disk until the caller saves it.
/// The returned summary reports exactly what changed. To report sizes,
/// serialise once with [`Document::to_bytes`] and write those same bytes.
///
/// # Errors
/// Usage error for an invalid custom profile; unsupported-input category
/// when an object graph cannot be rewritten.
pub fn compress_document(
    doc: &mut Document,
    profile: &CompressionProfile,
) -> Result<CompressionSummary> {
    if let CompressionProfile::Custom { dpi, quality } = profile {
        if !(24..=1200).contains(dpi) || !(10..=100).contains(quality) {
            return Err(usage(
                "custom compression requires dpi 24..=1200 and quality 10..=100",
            ));
        }
    }
    let pages = doc.page_count();
    let caps = image_caps(&doc.inner);
    let mut summary = CompressionSummary {
        profile: profile.as_str(),
        pages,
        ..CompressionSummary::default()
    };

    // Snapshot the ids so we can mutate the object table while iterating.
    let mut image_ids: Vec<ObjectId> = doc
        .inner
        .objects
        .iter()
        .filter(|(_, object)| is_image_stream(object))
        .map(|(id, _)| *id)
        .collect();
    image_ids.sort_unstable();

    for id in image_ids {
        summary.images_seen += 1;
        let cap = caps.get(&id).copied();
        match reencode_image(&mut doc.inner, id, cap, *profile) {
            Ok(ImageAction::None) => {}
            Ok(ImageAction::Skipped(reason)) => {
                summary.images_skipped += 1;
                summary.warnings.push(reason);
            }
            Ok(ImageAction::Downsampled) => summary.images_downsampled += 1,
            Ok(ImageAction::Reencoded) => summary.images_reencoded += 1,
            Ok(ImageAction::Both) => {
                summary.images_downsampled += 1;
                summary.images_reencoded += 1;
            }
            Err(message) => summary.warnings.push(message),
        }
    }

    doc.inner.compress();
    let removed = doc.inner.prune_objects();
    summary.objects_removed = removed.len();
    doc.touch();
    Ok(summary)
}

/// Compute an output preview without writing anything.
///
/// `page_number` must exist in the document. The caller gets the exact
/// projected byte count and a representative page rendered from the
/// proposed (compressed) document, so a GUI preview always reflects the
/// output that would be produced.
///
/// # Errors
/// Usage error for an out-of-range preview page or an invalid profile;
/// unsupported-input category if rendering fails.
pub fn compression_preview(
    doc: &Document,
    profile: &CompressionProfile,
    page_number: u32,
) -> Result<CompressionPreview> {
    doc.require_in_range(&[page_number], "compression preview")?;
    let source_bytes = match doc
        .source_path()
        .and_then(|path| std::fs::metadata(path).ok())
    {
        Some(metadata) => metadata.len(),
        None => doc.to_bytes_for_inspection()?.len() as u64,
    };
    let mut proposed = doc.clone_for_preview();
    let summary = compress_document(&mut proposed, profile)?;
    let projected_bytes = proposed.to_bytes_for_inspection()?.len() as u64;
    let page = proposed.render_page_at_dpi(page_number, crate::model::DEFAULT_RENDER_DPI)?;
    let delta_bytes = i64::try_from(projected_bytes)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(source_bytes).unwrap_or(i64::MAX));
    #[allow(
        clippy::cast_precision_loss,
        reason = "byte counts far below 2^53 convert exactly to f64"
    )]
    let ratio = if source_bytes == 0 {
        1.0
    } else {
        projected_bytes as f64 / source_bytes as f64
    };
    Ok(CompressionPreview {
        source_bytes,
        projected_bytes,
        delta_bytes,
        ratio,
        page,
        summary,
    })
}

/// Score the visual fidelity of two same-size renders on a 1..=5 scale.
///
/// The metric is a PSNR-like comparison over RGB channels:
///
/// | Score | PSNR |
/// | --- | --- |
/// | 5 | >= 40 dB (visually identical) |
/// | 4 | >= 32 dB (Ebook acceptance threshold) |
/// | 3 | >= 26 dB |
/// | 2 | >= 20 dB |
/// | 1 | below 20 dB |
///
/// Different dimensions score 1. Fully identical buffers score 5.
#[must_use]
pub fn compression_quality_score(original: &RenderedPage, candidate: &RenderedPage) -> f64 {
    if original.width_px != candidate.width_px
        || original.height_px != candidate.height_px
        || original.rgba8.len() != candidate.rgba8.len()
    {
        return 1.0;
    }
    let mut squared = 0_f64;
    let mut samples = 0_u64;
    for (before, after) in original
        .rgba8
        .chunks_exact(4)
        .zip(candidate.rgba8.chunks_exact(4))
    {
        for channel in 0..3 {
            let difference = i32::from(before[channel]) - i32::from(after[channel]);
            squared += f64::from(difference * difference);
            samples += 1;
        }
    }
    if samples == 0 {
        return 5.0;
    }
    #[allow(
        clippy::cast_precision_loss,
        reason = "pixel sample counts below 2^53 convert exactly to f64"
    )]
    let mse = squared / samples as f64;
    if mse <= 0.0 {
        return 5.0;
    }
    let psnr = 10.0 * (255.0_f64 * 255.0 / mse).log10();
    if psnr >= 40.0 {
        5.0
    } else if psnr >= 32.0 {
        4.0
    } else if psnr >= 26.0 {
        3.0
    } else if psnr >= 20.0 {
        2.0
    } else {
        1.0
    }
}

// ---------------------------------------------------------------------------
// Image helpers
// ---------------------------------------------------------------------------

enum ImageAction {
    None,
    Skipped(String),
    Downsampled,
    Reencoded,
    Both,
}

fn is_image_stream(object: &Object) -> bool {
    let Ok(stream) = object.as_stream() else {
        return false;
    };
    stream
        .dict
        .get(b"Subtype")
        .ok()
        .and_then(|value| value.as_name().ok())
        == Some(b"Image".as_slice())
}

fn resource_dict(doc: &lopdf::Document, value: Option<&Object>) -> Option<Dictionary> {
    match value? {
        Object::Reference(id) => doc
            .objects
            .get(id)
            .and_then(|object| object.as_dict().ok())
            .cloned(),
        Object::Dictionary(dict) => Some(dict.clone()),
        _ => None,
    }
}

fn box_size(page: &Dictionary) -> (f64, f64) {
    let array = page
        .get(b"CropBox")
        .or_else(|_| page.get(b"MediaBox"))
        .ok()
        .and_then(|value| value.as_array().ok());
    let Some(array) = array else {
        return (612.0, 792.0);
    };
    if array.len() < 4 {
        return (612.0, 792.0);
    }
    let width = number_value(&array[2], 612.0).abs();
    let height = number_value(&array[3], 792.0).abs();
    (width.max(1.0), height.max(1.0))
}

fn number_value(object: &Object, fallback: f64) -> f64 {
    if let Ok(value) = object.as_i64() {
        #[allow(
            clippy::cast_precision_loss,
            reason = "page geometry values are small integers"
        )]
        return value as f64;
    }
    match object {
        Object::Real(value) => f64::from(*value),
        _ => fallback,
    }
}

fn pixel_cap(points: f64, dpi: u32) -> u32 {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the cap is bounded by the page size and a 1200 dpi ceiling"
    )]
    let pixels = (points * f64::from(dpi) / 72.0).ceil() as u32;
    pixels.clamp(1, 12_000)
}

/// Map every image `XObject` referenced from a page to its pixel cap.
fn image_caps(doc: &lopdf::Document) -> HashMap<ObjectId, (f64, f64)> {
    let mut caps = HashMap::new();
    for page_id in doc.get_pages().values() {
        let Some(page) = doc.objects.get(page_id).and_then(|o| o.as_dict().ok()) else {
            continue;
        };
        let (width, height) = box_size(page);
        let resources = resource_dict(doc, page.get(b"Resources").ok());
        let Some(resources) = resources else {
            continue;
        };
        let xobjects = resource_dict(doc, resources.get(b"XObject").ok());
        let Some(xobjects) = xobjects else {
            continue;
        };
        walk_xobjects(doc, &xobjects, width, height, 0, &mut caps);
    }
    caps
}

#[allow(
    clippy::explicit_iter_loop,
    reason = "lopdf dictionaries expose iter(), not a borrow iterator"
)]
fn walk_xobjects(
    doc: &lopdf::Document,
    xobjects: &Dictionary,
    width: f64,
    height: f64,
    depth: usize,
    caps: &mut HashMap<ObjectId, (f64, f64)>,
) {
    if depth > 4 {
        return;
    }
    for (_, value) in xobjects.iter() {
        let Ok(id) = value.as_reference() else {
            continue;
        };
        let Some(stream) = doc.objects.get(&id).and_then(|o| o.as_stream().ok()) else {
            continue;
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|value| value.as_name().ok())
            .map_or(&[][..], |name| name);
        if subtype == b"Image" {
            caps.insert(id, (width, height));
        } else if subtype == b"Form" {
            let resources = resource_dict(doc, stream.dict.get(b"Resources").ok());
            if let Some(resources) = resources {
                if let Some(nested) = resource_dict(doc, resources.get(b"XObject").ok()) {
                    walk_xobjects(doc, &nested, width, height, depth + 1, caps);
                }
            }
        }
    }
}

/// Number of colour components for a supported colour space.
///
/// Only 8-bit `DeviceGray`, `DeviceRGB`, and `ICCBased` spaces with `N` 1 or
/// 3 are safe to reinterpret as RGB. CMYK, indexed, separation, device-N and
/// calibration spaces are deliberately unsupported: silently mapping them to
/// RGB would corrupt colours.
fn color_components(doc: &lopdf::Document, color: &Object) -> Option<u32> {
    match color {
        Object::Name(name) if name == b"DeviceGray" => Some(1),
        Object::Name(name) if name == b"DeviceRGB" => Some(3),
        Object::Name(name) if name == b"DeviceCMYK" => None,
        Object::Array(items) => {
            let family = items.first()?.as_name().ok()?;
            if family != b"ICCBased" {
                return None;
            }
            let profile = items.get(1)?;
            let Object::Reference(profile_id) = profile else {
                return None;
            };
            let profile_id = *profile_id;
            let profile_stream = doc.objects.get(&profile_id)?.as_stream().ok()?;
            let components = profile_stream.dict.get(b"N").ok()?.as_i64().ok()?;
            if components == 1 || components == 3 {
                u32::try_from(components).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

fn decoded_rgb(doc: &lopdf::Document, stream: &Stream) -> Option<(RgbImage, bool)> {
    let width = stream.dict.get(b"Width").ok()?.as_i64().ok()?;
    let height = stream.dict.get(b"Height").ok()?.as_i64().ok()?;
    if width <= 0 || height <= 0 || width > 12_000 || height > 12_000 {
        return None;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "dimensions were checked against 12000 above"
    )]
    let (width, height) = (width as u32, height as u32);
    let bits = stream
        .dict
        .get(b"BitsPerComponent")
        .ok()?
        .as_i64()
        .ok()
        .unwrap_or(8);
    if bits != 8 {
        return None;
    }
    // A stream with no /Filter is legal raw image data; filters() errors on
    // a missing key, so treat that case as an empty filter chain.
    let filters: Vec<&[u8]> = match stream.dict.get(b"Filter") {
        Ok(_) => stream.filters().ok()?,
        Err(_) => Vec::new(),
    };
    let jpeg = filters.iter().any(|name| *name == b"DCTDecode");
    let unsupported = filters
        .iter()
        .any(|name| matches!(*name, b"JPXDecode" | b"JBIG2Decode" | b"CCITTFaxDecode"));
    if unsupported {
        return None;
    }
    let raw = if jpeg {
        stream.content.clone()
    } else {
        stream.get_plain_content().ok()?
    };
    let color_value = stream.dict.get(b"ColorSpace").ok();
    let image = if jpeg {
        // Reject CMYK/four-component JPEGs before decoding: reinterpreting
        // those pixels as RGB would silently change the colours.
        if let Some(color) = color_value {
            let components = color_components(doc, color)?;
            if components != 1 && components != 3 {
                return None;
            }
        }
        let loaded = image::load_from_memory(&raw).ok()?;
        match loaded.color() {
            image::ColorType::L8
            | image::ColorType::Rgb8
            | image::ColorType::La8
            | image::ColorType::Rgba8 => loaded.to_rgb8(),
            _ => return None,
        }
    } else {
        let color = color_value?;
        let components = color_components(doc, color)?;
        let expected = u64::from(width) * u64::from(height) * u64::from(components);
        let expected = usize::try_from(expected).ok()?;
        if raw.len() < expected {
            return None;
        }
        if components == 3 {
            RgbImage::from_raw(width, height, raw[..expected].to_vec())?
        } else {
            let mut rgb = Vec::with_capacity(expected * 3);
            for value in &raw[..expected] {
                rgb.push(*value);
                rgb.push(*value);
                rgb.push(*value);
            }
            RgbImage::from_raw(width, height, rgb)?
        }
    };
    let has_smask = stream.dict.get(b"SMask").is_ok();
    Some((image, has_smask))
}

fn reencode_image(
    doc: &mut lopdf::Document,
    id: ObjectId,
    page_cap: Option<(f64, f64)>,
    profile: CompressionProfile,
) -> std::result::Result<ImageAction, String> {
    if profile.is_lossless() {
        return Ok(ImageAction::None);
    }
    let Some(stream) = doc
        .objects
        .get(&id)
        .and_then(|o| o.as_stream().ok())
        .cloned()
    else {
        return Ok(ImageAction::None);
    };
    let Some((image, has_smask)) = decoded_rgb(doc, &stream) else {
        return Ok(ImageAction::Skipped(
            "an image used an unsupported codec or colour space and was left unchanged".to_owned(),
        ));
    };
    if has_smask {
        return Ok(ImageAction::Skipped(
            "an image has a soft mask and was left unchanged to preserve transparency".to_owned(),
        ));
    }
    let (source_width, source_height) = image.dimensions();
    let (mut target_width, mut target_height) = (source_width, source_height);
    if let Some((page_width, page_height)) = page_cap {
        let dpi = profile.dpi_cap().unwrap_or(300);
        let cap = (pixel_cap(page_width, dpi), pixel_cap(page_height, dpi));
        let scale = (f64::from(cap.0) / f64::from(source_width))
            .min(f64::from(cap.1) / f64::from(source_height));
        if scale < 1.0 {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "dimensions are capped and scale is below one"
            )]
            {
                target_width = (f64::from(source_width) * scale).floor().max(1.0) as u32;
                target_height = (f64::from(source_height) * scale).floor().max(1.0) as u32;
            }
        }
    }
    let downsampled = target_width < source_width || target_height < source_height;
    let resized = if downsampled {
        DynamicImage::ImageRgb8(image).resize_exact(
            target_width,
            target_height,
            FilterType::Lanczos3,
        )
    } else {
        DynamicImage::ImageRgb8(image)
    };
    let quality = profile.jpeg_quality().unwrap_or(78);
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut jpeg, quality);
    if encoder.encode_image(&resized).is_err() {
        return Err("JPEG re-encoding failed; the image was left unchanged".to_owned());
    }
    if !downsampled && jpeg.len() >= stream.content.len() {
        return Ok(ImageAction::None);
    }
    let mut dict = stream.dict.clone();
    dict.remove(b"DecodeParms");
    dict.remove(b"SMask");
    dict.set(b"Type", Object::Name(b"XObject".to_vec()));
    dict.set(b"Subtype", Object::Name(b"Image".to_vec()));
    dict.set(b"Width", Object::Integer(i64::from(target_width)));
    dict.set(b"Height", Object::Integer(i64::from(target_height)));
    dict.set(b"BitsPerComponent", Object::Integer(8));
    dict.set(b"ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    dict.set(b"Filter", Object::Name(b"DCTDecode".to_vec()));
    dict.set(
        "Length",
        Object::Integer(i64::try_from(jpeg.len()).unwrap_or(i64::MAX)),
    );
    let mut replacement = Stream::new(dict, jpeg);
    replacement.allows_compression = false;
    doc.objects.insert(id, Object::Stream(replacement));
    let mut action = if downsampled {
        ImageAction::Downsampled
    } else {
        ImageAction::Reencoded
    };
    if downsampled {
        action = ImageAction::Both;
    }
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::{CompressionProfile, compression_quality_score};
    use crate::model::RenderedPage;

    fn page(rgba8: Vec<u8>) -> RenderedPage {
        RenderedPage {
            page_number: 1,
            width_px: 2,
            height_px: 2,
            dpi: 72.0,
            scale: 1.0,
            rgba8,
        }
    }

    fn parsed(text: &str) -> Option<CompressionProfile> {
        CompressionProfile::parse(text).ok()
    }

    #[test]
    fn profiles_parse_and_report_stable_names() {
        assert_eq!(parsed("screen"), Some(CompressionProfile::Screen));
        assert_eq!(parsed("EBOOK"), Some(CompressionProfile::Ebook));
        assert_eq!(parsed("printer"), Some(CompressionProfile::Printer));
        assert_eq!(parsed("custom"), CompressionProfile::custom(300, 78).ok());
        assert!(parsed("poster").is_none());
        assert!(CompressionProfile::custom(12, 78).is_err());
        assert!(CompressionProfile::custom(300, 4).is_err());
        assert!(CompressionProfile::Printer.is_lossless());
        assert_eq!(CompressionProfile::Screen.dpi_cap(), Some(150));
    }

    #[test]
    fn quality_score_rates_identical_and_different_pages() {
        let base = page(vec![255; 16]);
        assert!(
            (compression_quality_score(&base, &page(vec![255; 16])) - 5.0).abs() < f64::EPSILON
        );
        // A small, faint change still scores at the acceptance threshold.
        let mut near = vec![255; 16];
        near[0] = 250;
        assert!(compression_quality_score(&base, &page(near)) >= 4.0);
        assert!((compression_quality_score(&base, &page(vec![0; 16])) - 1.0).abs() < f64::EPSILON);
        assert!((compression_quality_score(&base, &page(vec![255; 8])) - 1.0).abs() < f64::EPSILON);
    }
}
