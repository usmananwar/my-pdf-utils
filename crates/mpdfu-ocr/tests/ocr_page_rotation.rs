//! End-to-end OCR for pages whose *dictionary* carries `/Rotate` and a
//! non-zero-origin `CropBox`.
//!
//! The raster fixtures are never pre-rotated or pre-clipped: each page shows
//! a normal upright scan through explicit page geometry, so the renderer
//! displays it rotated exactly like a scanned page with rotation metadata.
//! Every check works on the page *as displayed*: the invisible layer is
//! parsed from the output, its text matrices are mapped to pixels with an
//! independent rotation-matrix derivation (not the product's per-quadrant
//! table), and every baseline must sit within 5 pt of the real ink of the
//! rendered input page.

// Not every fixture helper is used by this test binary.
#[allow(dead_code)]
mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use image::{DynamicImage, GenericImageView};
use mpdfu_engine::PdfEngine;
use mpdfu_ocr::OrientationMode;
use support::{
    EXPECTED_WORDS, LINES, image_stream, layer_text, local_helper, local_tessdata, options_for,
    page_content, render_page, run,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// Rasterisation dpi for every fixture and probe in this file.
const DPI: f64 = 300.0;

/// Visible window of the fixture in media-box points: 572 x 200 pt with a
/// **non-zero origin**, so both the crop offset and `/Rotate` matter.
const CROP: [f64; 4] = [20.0, 500.0, 592.0, 700.0];

/// Tolerance for baseline-to-ink alignment, in points (the claim in the
/// issue and the docs).
const TOLERANCE_PT: f64 = 5.0;

/// Build an image-only PDF whose page dictionary carries `crop` and
/// `/Rotate <rotation>` while the embedded raster stays upright.
fn fixture(temp: &Path, rotation: i32) -> TestResult<PathBuf> {
    let text = support::text_pdf(1, LINES);
    let image = support::render_text_page(&text, 1, DPI)?;
    let jpeg = support::jpeg_bytes(&image)?;
    let (width, height) = image.dimensions();
    let pdf = support::image_pdf_geometry(&[jpeg], width, height, DPI, Some(CROP), rotation);
    let path = temp.join(format!("rotate-{rotation}.pdf"));
    fs::write(&path, pdf)?;
    Ok(path)
}

/// The text-matrix basis each `/Rotate` value must produce, stated here as
/// the requirement (text reads left-to-right in the *displayed* page) so the
/// test does not borrow the product's own table.
fn expected_basis(rotation: i32) -> [f64; 4] {
    match rotation {
        90 => [0.0, 1.0, -1.0, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0],
        270 => [0.0, -1.0, 1.0, 0.0],
        _ => [1.0, 0.0, 0.0, 1.0],
    }
}

/// Every invisible-layer text matrix `(a b c d e f)` followed by `Tm`.
fn layer_matrices(content: &[u8]) -> Vec<[f64; 6]> {
    let text = String::from_utf8_lossy(content);
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 7 && parts[6] == "Tm" {
            let mut values = [0.0_f64; 6];
            let mut parsed = true;
            for (slot, part) in values.iter_mut().zip(parts.iter().take(6)) {
                match part.parse::<f64>() {
                    Ok(value) => *slot = value,
                    Err(_) => parsed = false,
                }
            }
            if parsed {
                out.push(values);
            }
        }
    }
    out
}

/// Map a user-space point to the displayed raster using the fixture's own
/// geometry, derived from the rotation matrix rather than from the
/// product's per-quadrant table: rotate the crop-local point clockwise by
/// `/Rotate`, shift it back into the visible box, then convert the
/// displayed point to top-left pixel rows at `dpi`.
fn display_pixel(anchor: (f64, f64), rotation: i32, dpi: f64) -> (f64, f64) {
    let (x1, y1, x2, y2) = (CROP[0], CROP[1], CROP[2], CROP[3]);
    let (crop_w, crop_h) = (x2 - x1, y2 - y1);
    let (x, y) = (anchor.0 - x1, anchor.1 - y1);
    let (sin, cos) = (f64::from(rotation).to_radians()).sin_cos();
    // Clockwise rotation of the page for display, as a rotation matrix.
    let (rotated_x, rotated_y) = (x * cos + y * sin, -x * sin + y * cos);
    let (shift_x, shift_y) = match rotation {
        90 => (0.0, crop_w),
        180 => (crop_w, crop_h),
        270 => (crop_h, 0.0),
        _ => (0.0, 0.0),
    };
    let (display_x, display_y) = (rotated_x + shift_x, rotated_y + shift_y);
    // The displayed page swaps its dimensions for a quarter turn.
    let display_h = if rotation == 90 || rotation == 270 {
        crop_w
    } else {
        crop_h
    };
    (display_x / 72.0 * dpi, (display_h - display_y) / 72.0 * dpi)
}

/// Direction a user-space vector takes in display pixels (y downwards),
/// using the same independent rotation-matrix derivation.
fn display_vector(direction: (f64, f64), rotation: i32) -> (f64, f64) {
    let (sin, cos) = (f64::from(rotation).to_radians()).sin_cos();
    let (x, y) = direction;
    let (rotated_x, rotated_y) = (x * cos + y * sin, -x * sin + y * cos);
    (rotated_x, -rotated_y)
}

/// Independently check one page's layer against the real displayed ink:
/// every matrix must carry the expected rotation basis, stay finite, read
/// horizontally in display space, and put its baseline anchor within
/// `tol_pt` of a dark pixel of the rendered input page.
/// Returns the number of checked baselines.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "pixel coordinates are clamped to the image bounds before the cast"
)]
fn assert_layer_aligns_with_displayed_ink(
    content: &[u8],
    page_image: &DynamicImage,
    rotation: i32,
    dpi: f64,
    tol_pt: f64,
) -> usize {
    let matrices = layer_matrices(content);
    assert!(
        matrices.len() >= 8,
        "rotate {rotation}: expected a text layer with several words, got {} matrices",
        matrices.len()
    );
    let basis = expected_basis(rotation);
    let limit_px = tol_pt / 72.0 * dpi;
    let window = limit_px.ceil() as i64 + 4;
    let (bound_x, bound_y) = (
        i64::from(page_image.width()),
        i64::from(page_image.height()),
    );
    let mut checked = 0usize;
    for matrix in &matrices {
        for (index, (got, want)) in matrix[..4].iter().zip(basis.iter()).enumerate() {
            assert!(
                (got - want).abs() < 1e-9,
                "rotate {rotation}: matrix element {index} is {got}, expected {want} \
                 for a page displayed with /Rotate {rotation}"
            );
        }
        assert!(
            matrix.iter().all(|value| value.is_finite()),
            "rotate {rotation}: matrix {matrix:?} must be finite"
        );
        // The reading direction must be horizontal and left-to-right in the
        // displayed page, not merely somewhere on the page.
        let (dir_x, dir_y) = display_vector((matrix[0], matrix[1]), rotation);
        assert!(
            dir_x > 0.999 && dir_y.abs() < 1e-6,
            "rotate {rotation}: text direction in display pixels is ({dir_x}, {dir_y})"
        );
        let (x_pt, y_pt) = (matrix[4], matrix[5]);
        let (pixel_x, pixel_y) = display_pixel((x_pt, y_pt), rotation, dpi);
        let (x, y) = (pixel_x.round() as i64, pixel_y.round() as i64);
        let mut nearest = f64::INFINITY;
        for dy in -window..=window {
            let yy = y + dy;
            if yy < 0 || yy >= bound_y {
                continue;
            }
            for dx in -window..=window {
                let xx = x + dx;
                if xx < 0 || xx >= bound_x {
                    continue;
                }
                if page_image.get_pixel(xx as u32, yy as u32).0[0] < 160 {
                    let distance = ((dx * dx + dy * dy) as f64).sqrt();
                    nearest = nearest.min(distance);
                }
            }
        }
        assert!(
            nearest <= limit_px,
            "rotate {rotation}: baseline ({x_pt}, {y_pt}) pt lands at pixel \
             ({pixel_x:.1}, {pixel_y:.1}) which is {nearest:.1} px from the nearest \
             ink (limit {limit_px:.1} px = {tol_pt} pt)"
        );
        checked = checked.saturating_add(1);
    }
    checked
}

fn assert_expected_words(content: &[u8], stage: &str) {
    let recognised = layer_text(content).to_ascii_lowercase();
    for expected in EXPECTED_WORDS {
        assert!(
            recognised.contains(expected),
            "{stage}: the real words must be recognised, got: {recognised}"
        );
    }
}

/// A page whose dictionary carries `/Rotate` (0/90/180/270) and a non-zero
/// `CropBox` gets a real, horizontal, correctly placed text layer: the words
/// are recognisable and searchable, the matrices counter-rotate with the
/// page, and every baseline sits within 5 pt of the visible ink when the
/// page is displayed with its metadata rotation.
#[test]
fn page_rotation_metadata_gets_a_horizontal_aligned_text_layer() -> TestResult {
    let explicit = local_helper();
    let tessdata = local_tessdata()?;
    assert!(
        tessdata.join("osd.traineddata").is_file(),
        "orientation data (osd.traineddata) is required in {}",
        tessdata.display()
    );
    let temp = tempfile::tempdir()?;
    for rotation in [0, 90, 180, 270] {
        let input = fixture(temp.path(), rotation)?;
        let input_before = fs::read(&input)?;
        let mut options = options_for(explicit.as_deref());
        options.orientation = OrientationMode::Auto;
        options.out = Some(temp.path().join(format!("rotate-{rotation}-ocr.pdf")));
        let outcome = run(&input, options)?;
        let output = outcome.outputs.first().ok_or("no output")?.clone();
        let data = outcome.data.clone().ok_or("no JSON data")?;
        let stage = format!("rotate {rotation}");

        // The page really was OCRed, not skipped.
        assert_eq!(
            data["pages_ocr"].as_u64(),
            Some(1),
            "{stage}: page must gain a text layer: {data}"
        );
        assert!(
            data["words"].as_u64().unwrap_or(0) >= 8,
            "{stage}: expected recognised words: {data}"
        );
        let rotation_applied = data["max_rotation_applied"].as_i64().unwrap_or(-1);
        if rotation == 0 {
            assert_eq!(
                rotation_applied, 0,
                "{stage}: an upright control page needs no quarter turn: {data}"
            );
        } else {
            assert_ne!(
                rotation_applied, 0,
                "{stage}: the sideways display must be detected and corrected: {data}"
            );
        }

        // The original page image is preserved byte for byte.
        assert_eq!(
            image_stream(&output, 1)?,
            image_stream(&input, 1)?,
            "{stage}: the original image XObject must be preserved"
        );

        // Real words, searchable through the engine's own search API.
        let content = page_content(&output, 1)?;
        assert_expected_words(&content, &stage);
        let doc = PdfEngine::new().open(&output, None)?;
        assert!(doc.page_has_text(1)?, "{stage}: layer missing");
        for needle in ["quick", "network"] {
            assert!(
                doc.find_text_region(1, needle)?.is_some(),
                "{stage}: '{needle}' must be findable by search"
            );
        }

        // Independent geometry check against the rendered ink.
        let page_image = render_page(&input, 1, DPI)?;
        let checked = assert_layer_aligns_with_displayed_ink(
            &content,
            &page_image,
            rotation,
            DPI,
            TOLERANCE_PT,
        );
        assert!(checked >= 8, "{stage}: checked {checked} baselines");

        assert_eq!(
            fs::read(&input)?,
            input_before,
            "{stage}: the input must never change"
        );
    }
    Ok(())
}

/// `off` never writes a sideways layer: a page whose display is quarter
/// turned is skipped, leaving the image bytes untouched.
#[test]
fn orientation_off_leaves_a_rotated_page_without_a_text_layer() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), 90)?;
    let input_before = fs::read(&input)?;
    let mut options = options_for(explicit.as_deref());
    options.orientation = OrientationMode::Off;
    options.out = Some(temp.path().join("rotate-90-off.pdf"));
    let outcome = run(&input, options)?;
    let output = outcome.outputs.first().ok_or("no output")?.clone();
    let data = outcome.data.clone().ok_or("no JSON data")?;
    assert_eq!(data["pages_ocr"].as_u64(), Some(0), "{data}");
    assert_eq!(data["max_rotation_applied"].as_i64(), Some(0), "{data}");
    assert!(
        data["pages_skipped"].as_u64().unwrap_or(0) >= 1,
        "the sideways page must be counted as skipped: {data}"
    );
    let doc = PdfEngine::new().open(&output, None)?;
    assert!(
        !doc.page_has_text(1)?,
        "off must not write a sideways text layer"
    );
    assert_eq!(
        image_stream(&output, 1)?,
        image_stream(&input, 1)?,
        "off must keep the image bytes"
    );
    assert_eq!(
        fs::read(&input)?,
        input_before,
        "the input must never change"
    );
    Ok(())
}
