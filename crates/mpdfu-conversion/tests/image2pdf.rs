//! Image-to-PDF domain tests against generated fixtures.

mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use mpdfu_conversion::image2pdf::{
    FitMode, Image2PdfTask, OrderMode, PageOrientation, PageSizeOption, build_document,
};
use mpdfu_engine::{Document, PdfEngine};
use mpdfu_runtime::OperationContext;
use support::{
    bmp_bytes, jpeg_bytes, jpeg_with_orientation, multipage_tiff_bytes, png_bytes, rgb_image,
    webp_bytes,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn write(path: &Path, bytes: &[u8]) -> TestResult {
    fs::write(path, bytes)?;
    Ok(())
}

fn task(inputs: Vec<PathBuf>) -> Image2PdfTask {
    let mut task = Image2PdfTask::new(inputs);
    task.layout.order = OrderMode::FileName;
    task
}

fn content_of(path: &Path, page: u32) -> TestResult<Vec<u8>> {
    let doc = lopdf::Document::load(path)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    Ok(doc.get_page_content(id)?)
}

#[test]
fn all_supported_formats_become_one_ordered_pdf() -> TestResult {
    let temp = tempfile::tempdir()?;
    let image = rgb_image(24, 16, 7);
    let entries = [
        ("a.png", png_bytes(&image)),
        ("b.jpg", jpeg_bytes(&image)),
        ("c.tiff", multipage_tiff_bytes(&image, &image)),
        ("d.bmp", bmp_bytes(&image)),
        ("e.webp", webp_bytes(&image)),
    ];
    let mut inputs = Vec::new();
    for (name, bytes) in &entries {
        let path = temp.path().join(name);
        write(&path, bytes)?;
        inputs.push(path);
    }
    // Supply in reverse order; the default ordering must still sort by name.
    inputs.reverse();
    let built = build_document(&task(inputs), &OperationContext::new(), None)?;
    assert_eq!(
        built.placements.len(),
        6,
        "multi-page TIFF adds an extra page"
    );
    let names: Vec<&str> = built
        .placements
        .iter()
        .map(|page| {
            Path::new(&page.source)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
        })
        .collect();
    assert_eq!(
        names,
        vec!["a.png", "b.jpg", "c.tiff", "c.tiff", "d.bmp", "e.webp"]
    );
    let document = Document::open_from_bytes(&built.bytes, None)?;
    assert_eq!(document.page_count(), 6);
    let info = document.inspect();
    for page in info.pages {
        assert!((page.width_points - 595.2756).abs() < 0.5);
        assert!((page.height_points - 841.8898).abs() < 0.5);
    }
    let output = temp.path().join("out.pdf");
    write(&output, &built.bytes)?;
    let reopened = PdfEngine::new().inspect_document(&output)?;
    assert_eq!(reopened.page_count, 6);
    Ok(())
}

#[test]
fn explicit_input_order_is_preserved() -> TestResult {
    let temp = tempfile::tempdir()?;
    let image = rgb_image(12, 8, 3);
    let first = temp.path().join("z.png");
    let second = temp.path().join("a.png");
    write(&first, &png_bytes(&image))?;
    write(&second, &png_bytes(&image))?;
    let mut job = task(vec![first, second]);
    job.layout.order = OrderMode::InputOrder;
    let built = build_document(&job, &OperationContext::new(), None)?;
    let names: Vec<&str> = built
        .placements
        .iter()
        .map(|page| {
            Path::new(&page.source)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
        })
        .collect();
    assert_eq!(names, vec!["z.png", "a.png"]);
    Ok(())
}

#[test]
fn multipage_tiff_uses_frame_dimensions_and_exif_orientation_rotates() -> TestResult {
    let temp = tempfile::tempdir()?;
    let wide = rgb_image(40, 20, 5);
    let tall = rgb_image(20, 40, 9);
    let tiff = temp.path().join("multi.tiff");
    write(&tiff, &multipage_tiff_bytes(&wide, &tall))?;
    let built = build_document(&task(vec![tiff]), &OperationContext::new(), None)?;
    assert_eq!(built.placements.len(), 2);
    assert_eq!(built.placements[0].image_width, 40);
    assert_eq!(built.placements[0].image_height, 20);
    assert_eq!(built.placements[1].image_width, 20);
    assert_eq!(built.placements[1].image_height, 40);

    let rotated = temp.path().join("rotated.jpg");
    write(&rotated, &jpeg_with_orientation(&wide, 6))?;
    let built = build_document(&task(vec![rotated]), &OperationContext::new(), None)?;
    assert_eq!(built.placements[0].image_width, 20);
    assert_eq!(built.placements[0].image_height, 40);
    Ok(())
}

#[test]
fn layout_modes_change_page_box_and_placement_geometry() -> TestResult {
    let temp = tempfile::tempdir()?;
    let image = rgb_image(60, 30, 11);
    let path = temp.path().join("layout.png");
    write(&path, &png_bytes(&image))?;

    let mut job = task(vec![path.clone()]);
    job.layout.page = PageSizeOption::Custom {
        width_points: 400.0,
        height_points: 300.0,
    };
    job.layout.orientation = PageOrientation::Landscape;
    job.layout.margin_points = 20.0;
    job.layout.fit = FitMode::FitToPage;
    let built = build_document(&job, &OperationContext::new(), None)?;
    let placement = &built.placements[0];
    assert_eq!(
        (placement.page_width, placement.page_height),
        (300.0, 400.0)
    );
    assert!(placement.draw_width <= 260.0 + 0.001);
    assert!(placement.draw_height <= 360.0 + 0.001);
    assert!((placement.draw_x - (300.0 - placement.draw_width) / 2.0).abs() < 0.001);

    job.layout.fit = FitMode::ActualSize;
    job.layout.actual_dpi = 10.0;
    let actual = build_document(&job, &OperationContext::new(), None)?;
    assert!((actual.placements[0].draw_width - 432.0).abs() < 0.001);
    assert!((actual.placements[0].draw_height - 216.0).abs() < 0.001);
    assert!(
        !actual.warnings.is_empty(),
        "oversized native image must warn"
    );

    let output = temp.path().join("layout.pdf");
    write(&output, &actual.bytes)?;
    let content = String::from_utf8(content_of(&output, 1)?)?;
    assert!(content.contains("cm"), "content must place the image");
    assert!(
        content.contains("/Im0 Do"),
        "content must draw the image XObject"
    );
    Ok(())
}

#[test]
fn crop_to_content_uses_the_visible_bounds() -> TestResult {
    let temp = tempfile::tempdir()?;
    let image = rgb_image(40, 40, 0);
    let path = temp.path().join("crop.png");
    write(&path, &png_bytes(&image))?;
    let mut job = task(vec![path]);
    job.layout.fit = FitMode::CropToContent;
    let built = build_document(&job, &OperationContext::new(), None)?;
    // The generated gradient fills the frame, so crop keeps the full bounds.
    assert_eq!(built.placements[0].image_width, 40);
    assert_eq!(built.placements[0].image_height, 40);
    Ok(())
}

#[test]
fn corrupt_and_unsupported_files_fail_cleanly() -> TestResult {
    let temp = tempfile::tempdir()?;
    let corrupt = temp.path().join("bad.png");
    write(&corrupt, b"not an image")?;
    let mut job = task(vec![corrupt]);
    let err = match build_document(&job, &OperationContext::new(), None) {
        Ok(_) => return Err("corrupt image unexpectedly built".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);

    let unsupported = temp.path().join("notes.txt");
    write(&unsupported, b"plain text, not an image")?;
    job = task(vec![unsupported]);
    let err = match build_document(&job, &OperationContext::new(), None) {
        Ok(_) => return Err("unsupported file unexpectedly built".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);

    let missing = temp.path().join("missing.png");
    job = task(vec![missing]);
    let err = match build_document(&job, &OperationContext::new(), None) {
        Ok(_) => return Err("missing image unexpectedly built".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 3);
    Ok(())
}

#[test]
fn deterministic_output_is_byte_equal_and_inputs_are_unchanged() -> TestResult {
    let temp = tempfile::tempdir()?;
    let image = rgb_image(16, 12, 13);
    let bytes = png_bytes(&image);
    let path = temp.path().join("stable.png");
    write(&path, &bytes)?;
    let job = task(vec![path.clone()]);
    let context = OperationContext {
        deterministic: true,
        ..OperationContext::new()
    };
    let first = build_document(&job, &context, None)?;
    let second = build_document(&job, &context, None)?;
    assert_eq!(first.bytes, second.bytes);
    assert_eq!(fs::read(&path)?, bytes, "input must never be modified");
    Ok(())
}

#[test]
fn ocr_disabled_adds_no_text_layer() -> TestResult {
    let temp = tempfile::tempdir()?;
    let image = rgb_image(32, 24, 17);
    let path = temp.path().join("plain.png");
    write(&path, &png_bytes(&image))?;
    let built = build_document(&task(vec![path]), &OperationContext::new(), None)?;
    let document = Document::open_from_bytes(&built.bytes, None)?;
    assert!(
        !document.page_has_text(1)?,
        "disabled OCR must not invent text"
    );
    let raw_content = content_of_bytes(&built.bytes, 1)?;
    let content = String::from_utf8_lossy(&raw_content);
    assert!(!content.contains("3 Tr"));
    Ok(())
}

fn content_of_bytes(bytes: &[u8], page: u32) -> TestResult<Vec<u8>> {
    let doc = lopdf::Document::load_mem(bytes)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    Ok(doc.get_page_content(id)?)
}
