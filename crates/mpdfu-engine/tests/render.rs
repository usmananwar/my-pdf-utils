//! Rendering acceptance tests: dimensions scale with DPI, content is
//! visibly non-blank, repeated renders are byte-identical, rotation
//! swaps dimensions, and a multi-hundred-page document renders single
//! pages without materialising pixel buffers for the rest.

mod common;

use std::time::{Duration, Instant};

use common::{DocSpec, PageSpec, TestResult, build_bytes};
use mpdfu_engine::{Document, PageSize, RenderOptions};

fn non_white_pixels(rgba8: &[u8]) -> usize {
    rgba8
        .chunks_exact(4)
        .filter(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
        .count()
}

fn has_red_pixel(rgba8: &[u8]) -> bool {
    rgba8
        .chunks_exact(4)
        .any(|px| px[0] > 200 && px[1] < 80 && px[2] < 80)
}

#[test]
fn dimensions_scale_with_dpi_and_renders_are_deterministic() -> TestResult<()> {
    let bytes = build_bytes(&DocSpec {
        pages: vec![PageSpec::new("Render me")],
        ..DocSpec::default()
    })?;
    let doc = Document::open_from_bytes(&bytes, None)?;

    let at_72 = doc.render_page(1, &RenderOptions::new(72.0))?;
    assert_eq!((at_72.width_px, at_72.height_px), (612, 792));
    assert_eq!(at_72.rgba8.len(), 612 * 792 * 4);
    assert!(
        non_white_pixels(&at_72.rgba8) > 1000,
        "text and rect must be visible"
    );

    let at_144 = doc.render_page(1, &RenderOptions::new(144.0))?;
    assert_eq!((at_144.width_px, at_144.height_px), (1224, 1584));

    let at_200 = doc.render_page_at_dpi(1, 200.0)?;
    // The rasterizer applies scale in f32, so a mathematically exact
    // 1700px width can floor to 1699; allow one pixel of rounding.
    assert!(
        (1699..=1700).contains(&at_200.width_px),
        "width was {}",
        at_200.width_px
    );
    assert_eq!(at_200.height_px, 2200);
    assert!((at_200.dpi - 200.0).abs() < 1e-9, "dpi was {}", at_200.dpi);

    // Determinism: same platform, same input, byte-identical pixels.
    let again = doc.render_page(1, &RenderOptions::new(72.0))?;
    assert_eq!(again.rgba8, at_72.rgba8);
    // A fresh open of the same bytes renders identically too.
    let reopened = Document::open_from_bytes(&bytes, None)?;
    let fresh = reopened.render_page_at_dpi(1, 72.0)?;
    assert_eq!(fresh.rgba8, at_72.rgba8);
    Ok(())
}

#[test]
fn rotated_and_cropped_pages_render_with_effective_geometry() -> TestResult<()> {
    let bytes = build_bytes(&DocSpec {
        pages: vec![
            PageSpec::new("sideways").rotated(90),
            PageSpec::new("cropped").cropped([10.0, 10.0, 310.0, 410.0]),
        ],
        ..DocSpec::default()
    })?;
    let doc = Document::open_from_bytes(&bytes, None)?;
    let rotated = doc.render_page_at_dpi(1, 72.0)?;
    assert_eq!((rotated.width_px, rotated.height_px), (792, 612));
    let cropped = doc.render_page_at_dpi(2, 72.0)?;
    assert_eq!((cropped.width_px, cropped.height_px), (300, 400));
    Ok(())
}

#[test]
fn image_page_renders_colours() -> TestResult<()> {
    let bytes = build_bytes(&DocSpec {
        pages: vec![PageSpec::new("").with_image()],
        ..DocSpec::default()
    })?;
    let doc = Document::open_from_bytes(&bytes, None)?;
    let rendered = doc.render_page_at_dpi(1, 72.0)?;
    assert!(
        has_red_pixel(&rendered.rgba8),
        "image red quadrant must render"
    );
    assert!(non_white_pixels(&rendered.rgba8) > 1000);
    Ok(())
}

#[test]
fn blank_pages_render_white_and_render_errors_are_typed() -> TestResult<()> {
    let bytes = build_bytes(&DocSpec::default())?;
    let mut doc = Document::open_from_bytes(&bytes, None)?;
    doc.append_blank_pages(1, &PageSize::A4)?;
    let blank = doc.render_page_at_dpi(2, 72.0)?;
    assert_eq!((blank.width_px, blank.height_px), (595, 842));
    assert_eq!(
        non_white_pixels(&blank.rgba8),
        0,
        "appended blank page must be white"
    );

    let bad_page = doc.render_page_at_dpi(99, 72.0);
    match bad_page {
        Ok(_) => return Err("out-of-range render unexpectedly succeeded".into()),
        Err(err) => assert_eq!(err.exit_code(), 2),
    }
    let bad_dpi = doc.render_page_at_dpi(1, 0.0);
    match bad_dpi {
        Ok(_) => return Err("zero-dpi render unexpectedly succeeded".into()),
        Err(err) => assert_eq!(err.exit_code(), 2),
    }
    let huge_dpi = doc.render_page_at_dpi(1, 100_000.0);
    match huge_dpi {
        Ok(_) => return Err("oversized render unexpectedly succeeded".into()),
        Err(err) => assert_eq!(err.exit_code(), 2),
    }
    Ok(())
}

#[test]
fn multi_hundred_page_document_renders_single_pages_lazily() -> TestResult<()> {
    // 300 generated pages: rendering page 1 (and then page 300) must
    // produce only that page's pixels (612x792x4 bytes here), nowhere
    // near a whole-document pixel buffer, and must stay fast.
    let mut pages = Vec::new();
    for index in 1..=300 {
        pages.push(PageSpec::new(&format!("page {index}")));
    }
    let bytes = build_bytes(&DocSpec {
        pages,
        ..DocSpec::default()
    })?;
    let doc = Document::open_from_bytes(&bytes, None)?;
    assert_eq!(doc.page_count(), 300);

    let started = Instant::now();
    let first = doc.render_page_at_dpi(1, 72.0)?;
    let last = doc.render_page_at_dpi(300, 72.0)?;
    let elapsed = started.elapsed();
    assert_eq!(first.rgba8.len(), 612 * 792 * 4);
    assert_eq!(last.rgba8.len(), 612 * 792 * 4);
    assert!(non_white_pixels(&first.rgba8) > 0);
    assert!(
        elapsed < Duration::from_secs(60),
        "single-page renders of a 300-page document took {elapsed:?}"
    );
    Ok(())
}
