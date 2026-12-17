//! Page rendering on top of the pure-Rust `hayro` rasterizer
//! (Apache-2.0 OR MIT, pinned to the 0.5 series for the workspace
//! Rust 1.88 toolchain).
//!
//! Rendering is deliberately lazy and bounded:
//!
//! - Only the requested page is rasterised; no pixel buffer is ever
//!   allocated for other pages, however large the document is.
//! - The parsed document is serialised once per mutation generation
//!   and cached (see [`crate::Document`]); repeated renders of the same
//!   page at the same scale are served from a single-entry cache.
//! - Requested sizes are capped ([`MAX_RENDER_DIMENSION`] per side and
//!   [`MAX_RENDER_PIXELS`] per page) so a hostile page box or DPI
//!   cannot force an unbounded allocation.
//!
//! Documents opened with a password are rendered from their decrypted
//! in-memory form: the engine serialises the decrypted document and
//! hands those bytes to the rasterizer, so encrypted inputs render
//! through exactly the same path as plain ones. Rendering is
//! deterministic on a given platform for a given input.

use mpdfu_runtime::{MpdfuError, Result};

use crate::document::{CachedRender, Document, lock};
use crate::model::{RenderOptions, RenderedPage};

/// Largest rendered width or height, in pixels.
pub const MAX_RENDER_DIMENSION: u32 = 8192;

/// Largest rendered pixel count for one page (8192 x 8192).
pub const MAX_RENDER_PIXELS: usize = 64 * 1024 * 1024;

fn usage(message: String) -> MpdfuError {
    MpdfuError::usage(message)
}

fn unsupported(message: String) -> MpdfuError {
    MpdfuError::unsupported(message)
}

impl Document {
    /// Render one page (1-based) at the requested DPI.
    ///
    /// # Errors
    ///
    /// - Usage error for an out-of-range page or a non-positive /
    ///   non-finite / oversized DPI.
    /// - Unsupported error when the page has no usable box, the render
    ///   would exceed the size caps, or the rasterizer cannot parse the
    ///   serialised document.
    pub fn render_page(&self, page_number: u32, options: &RenderOptions) -> Result<RenderedPage> {
        if !options.dpi.is_finite() || options.dpi <= 0.0 {
            return Err(usage(format!(
                "render_page: dpi must be finite and positive (got {})",
                options.dpi
            )));
        }
        let info = self.page_info(page_number)?;
        if info.width_points <= 0.0 || info.height_points <= 0.0 {
            return Err(unsupported(format!(
                "page {page_number} has no usable page box to render"
            )));
        }
        let scale = options.scale();
        let width_est = (info.width_points * scale).floor();
        let height_est = (info.height_points * scale).floor();
        check_render_size(width_est, height_est)?;

        let scale_bits = scale.to_bits();
        {
            let guard = lock(&self.render_cache);
            if let Some(cached) = guard.as_ref() {
                if cached.generation == self.generation
                    && cached.page_number == page_number
                    && cached.scale_bits == scale_bits
                {
                    return Ok(cached.image.clone());
                }
            }
        }

        let rendered = self.render_page_uncached(page_number, options.dpi, scale)?;
        let mut guard = lock(&self.render_cache);
        *guard = Some(CachedRender {
            generation: self.generation,
            page_number,
            scale_bits,
            image: rendered.clone(),
        });
        Ok(rendered)
    }

    /// Render one page at an explicit DPI (see [`Document::render_page`]).
    ///
    /// # Errors
    /// Same as [`Document::render_page`].
    pub fn render_page_at_dpi(&self, page_number: u32, dpi: f64) -> Result<RenderedPage> {
        self.render_page(page_number, &RenderOptions::new(dpi))
    }

    fn render_page_uncached(&self, page_number: u32, dpi: f64, scale: f64) -> Result<RenderedPage> {
        let bytes = self.serialized_bytes()?;
        let page_index = (page_number - 1) as usize;
        let expected_pages = self.page_count();
        let scale_f32 = to_f32_scale(scale);
        // Contain any rasterizer panic on hostile content as a typed
        // error. The payload is deliberately not included: it may echo
        // input-derived text.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let data: hayro::hayro_syntax::PdfData = bytes;
            let pdf = hayro::hayro_syntax::Pdf::new(data)
                .map_err(|_| "the rasterizer could not parse the serialised document")?;
            let pages = pdf.pages();
            let page = pages.get(page_index).ok_or_else(|| {
                format!(
                    "the rasterizer found {} page(s) but the document has {expected_pages}",
                    pages.len()
                )
            })?;
            let settings = hayro::hayro_interpret::InterpreterSettings::default();
            let render_settings = hayro::RenderSettings {
                x_scale: scale_f32,
                y_scale: scale_f32,
                width: None,
                height: None,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            };
            let pixmap = hayro::render(page, &settings, &render_settings);
            Ok::<_, String>((
                pixmap.width(),
                pixmap.height(),
                pixmap.data_as_u8_slice().to_vec(),
            ))
        }));
        let (width, height, rgba8) = match outcome {
            Ok(Ok(parts)) => parts,
            Ok(Err(message)) => return Err(unsupported(message)),
            Err(_) => {
                return Err(unsupported(
                    "the rasterizer failed on this page; the failure was contained".to_owned(),
                ));
            }
        };
        let width_px = u32::from(width);
        let height_px = u32::from(height);
        check_render_size(f64::from(width_px), f64::from(height_px))?;
        let expected_len = (width_px as usize)
            .checked_mul(height_px as usize)
            .and_then(|pixels| pixels.checked_mul(4));
        match expected_len {
            Some(len) if len == rgba8.len() => {}
            _ => {
                return Err(MpdfuError::internal(
                    "the rasterizer returned a pixel buffer of unexpected size",
                ));
            }
        }
        Ok(RenderedPage {
            page_number,
            width_px,
            height_px,
            dpi,
            scale,
            rgba8,
        })
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "scale is range-checked by the caller before this cast"
)]
fn to_f32_scale(scale: f64) -> f32 {
    scale as f32
}

#[allow(
    clippy::cast_precision_loss,
    reason = "the pixel cap is far below the exactly representable integer range"
)]
fn check_render_size(width_est: f64, height_est: f64) -> Result<()> {
    if width_est < 1.0 || height_est < 1.0 {
        return Err(usage(
            "render_page: the requested size rounds to zero pixels".to_owned(),
        ));
    }
    if width_est > f64::from(MAX_RENDER_DIMENSION) || height_est > f64::from(MAX_RENDER_DIMENSION) {
        return Err(usage(format!(
            "render_page: rendered dimensions would exceed {MAX_RENDER_DIMENSION} pixels per side; use a lower dpi"
        )));
    }
    let pixels = width_est * height_est;
    if pixels > MAX_RENDER_PIXELS as f64 {
        return Err(usage(format!(
            "render_page: rendered size would exceed {MAX_RENDER_PIXELS} pixels; use a lower dpi"
        )));
    }
    Ok(())
}
