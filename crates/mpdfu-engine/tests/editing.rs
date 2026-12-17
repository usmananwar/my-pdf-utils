//! Engine-level tests for in-place editing: object discovery, byte-exact
//! edits, pixel-diff preservation, geometry, extraction, font substitution,
//! non-editable detection, and reversible transactions.

use std::io::Cursor;
use std::path::Path;

use mpdfu_engine::{
    Document, EditableKind, FontRequest, FontStyle, NonEditableReason, PageBox, PageGeometry,
};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Build a one-page PDF whose content keeps a sentinel rect, two text runs,
/// a filled shape, and an image `XObject`. Every block is independent.
fn mixed_pdf() -> Vec<u8> {
    let content = "\
1 0 0 rg\n10 10 40 20 re f\n0 0 0 rg\n\
BT /F1 14 Tf 20 120 Td (KEEP-SENTINEL-77) Tj ET\n\
BT /F1 14 Tf 20 90 Td (TARGET-TEXT-42) Tj ET\n\
q\n100 0 0 30 20 40 cm\n/Im0 Do\nQ\n";
    let objects: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned()),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] \
             /Contents 4 0 R /Resources << /Font << /F1 << /Type /Font \
             /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> >> \
             /XObject << /Im0 5 0 R >> >> >>"
                .to_owned(),
        ),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ),
        (
            5,
            "<< /Type /XObject /Subtype /Image /Width 3 /Height 2 \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 18 >>\nstream\n"
                .to_owned()
                + "abcdefghijklmnopqr"
                + "\nendstream",
        ),
    ];
    assemble(objects)
}

fn simple_pdf(content: &str, box_array: &str, extra_resources: &str) -> Vec<u8> {
    let objects: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned()),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox {box_array} /Contents 4 0 R \
                 /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 \
                 /BaseFont /Helvetica >> >> {extra_resources} >> >>"
            ),
        ),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ),
    ];
    assemble(objects)
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "fixture builder consumes its object table"
)]
fn assemble(objects: Vec<(u32, String)>) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    for (number, body) in &objects {
        offsets.push((*number, out.len()));
        out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref_start = out.len();
    let size = objects.iter().map(|(number, _)| *number).max().unwrap_or(0) + 1;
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
    out
}

fn open(bytes: &[u8]) -> TestResult<Document> {
    Ok(Document::open_from_bytes(bytes, None)?)
}

fn bytes_contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[test]
fn discover_text_image_and_shape_objects() -> TestResult<()> {
    let doc = open(&mixed_pdf())?;
    let info = doc.edit_page(1)?;
    assert_eq!(
        info.objects
            .iter()
            .filter(|o| o.kind == EditableKind::Text)
            .count(),
        2
    );
    assert_eq!(
        info.objects
            .iter()
            .filter(|o| o.kind == EditableKind::Shape)
            .count(),
        1
    );
    assert_eq!(
        info.objects
            .iter()
            .filter(|o| o.kind == EditableKind::Image)
            .count(),
        1
    );
    let target = info
        .objects
        .iter()
        .find(|o| o.text.as_deref() == Some("TARGET-TEXT-42"))
        .ok_or("target text was not discovered")?;
    assert_eq!(target.font_name.as_deref(), Some("Helvetica"));
    assert_eq!(target.font_size, Some(14.0));
    assert!(target.bounds.width() > 0.0);
    assert!(info.non_editable.is_none());
    Ok(())
}

#[test]
fn edit_text_reopens_with_replacement_and_keeps_surroundings() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut doc = open(&mixed_pdf())?;
    let id = doc
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("TARGET-TEXT-42"))
        .map(|object| object.id)
        .ok_or("no target")?;
    let tx = doc.edit_object_text(1, &id, "NEW-TEXT-99", None, None, None)?;
    assert!(!tx.is_empty());
    let out = dir.path().join("edited.pdf");
    doc.save(&out)?;
    let mut reopened = open(&std::fs::read(&out)?)?;
    let reloaded = reopened.to_bytes()?;
    assert!(bytes_contains(&reloaded, "NEW-TEXT-99"));
    assert!(!bytes_contains(&reloaded, "TARGET-TEXT-42"));
    assert!(bytes_contains(&reloaded, "KEEP-SENTINEL-77"));
    Ok(())
}

#[test]
#[allow(
    clippy::cast_precision_loss,
    reason = "pixel coordinates are bounded by the small test render"
)]
fn move_resize_and_delete_leave_surrounding_pixels_unchanged() -> TestResult<()> {
    let mut doc = open(&mixed_pdf())?;
    let info = doc.edit_page(1)?;
    let target = info
        .objects
        .iter()
        .find(|object| object.text.as_deref() == Some("TARGET-TEXT-42"))
        .ok_or("no target")?;
    let id = target.id.clone();
    let region = target.bounds;
    let before = doc.render_page_at_dpi(1, 72.0)?;

    let tx = doc.move_objects(1, &[id.clone()], 30.0, 0.0)?;
    assert!(!tx.is_empty());
    let after = doc.render_page_at_dpi(1, 72.0)?;
    assert_eq!(before.width_px, after.width_px);
    assert_eq!(before.height_px, after.height_px);
    // The sentinel and the shape are outside the moved run's original box.
    let outside = |x: usize, y: usize| -> bool {
        let px = x as f64;
        let py = 200.0 - y as f64;
        px < region.x1 - 5.0
            || px > region.x2 + 40.0
            || py < region.y1 - 5.0
            || py > region.y2 + 5.0
    };
    let mut changed_outside = 0_usize;
    for y in 0..before.height_px as usize {
        for x in 0..before.width_px as usize {
            if !outside(x, y) {
                continue;
            }
            let index = (y * before.width_px as usize + x) * 4;
            if before.rgba8[index..index + 4] != after.rgba8[index..index + 4] {
                changed_outside += 1;
            }
        }
    }
    assert_eq!(
        changed_outside, 0,
        "content outside the intended region moved"
    );

    let resized = doc.resize_objects(1, &[id.clone()], 1.5, 1.0)?;
    assert!(!resized.is_empty());
    let deleted = doc.delete_objects(1, &[id])?;
    assert!(!deleted.is_empty());
    let final_bytes = doc.to_bytes()?;
    assert!(!bytes_contains(&final_bytes, "TARGET-TEXT-42"));
    assert!(bytes_contains(&final_bytes, "KEEP-SENTINEL-77"));
    Ok(())
}

#[test]
fn geometry_boxes_and_rotation_roundtrip_structurally() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut doc = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (GEO) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    let tx = doc.set_page_geometry(
        1,
        &PageGeometry {
            media_box: Some(PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 400.0,
                y2: 300.0,
            }),
            crop_box: Some(PageBox {
                x1: 10.0,
                y1: 10.0,
                x2: 390.0,
                y2: 290.0,
            }),
            rotation: Some(90),
        },
    )?;
    assert_eq!(tx.geometry.len(), 3);
    let out = dir.path().join("geometry.pdf");
    doc.save(&out)?;
    let reopened = open(&std::fs::read(&out)?)?;
    let info = reopened.page_info(1)?;
    assert_eq!(info.rotation_degrees, 90);
    let media = info.media_box.ok_or("no media box")?;
    assert_eq!((media.width(), media.height()), (400.0, 300.0));
    let crop = info.crop_box.ok_or("no crop box")?;
    assert_eq!((crop.width(), crop.height()), (380.0, 280.0));
    Ok(())
}

#[test]
fn page_and_image_extraction_preserve_counts_and_bytes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let doc = open(&mixed_pdf())?;
    // The uncompressed RGB image is re-encoded as PNG.
    let images = doc.embedded_images()?;
    assert_eq!(images.len(), 1);
    assert_eq!((images[0].width_px, images[0].height_px), (3, 2));
    let paths = doc.extract_images(dir.path())?;
    assert_eq!(paths.len(), 1);
    assert_eq!(std::fs::read(&paths[0])?, images[0].bytes);

    let extracted = dir.path().join("page.pdf");
    #[allow(clippy::default_trait_access, reason = "engine write options default")]
    let options = Default::default();
    doc.extract_pages(&[1], &extracted, &options)?;
    let reopened = open(&std::fs::read(&extracted)?)?;
    assert_eq!(reopened.page_count(), 1);
    Ok(())
}

#[test]
fn scan_and_outlined_pages_are_reported_non_editable() -> TestResult<()> {
    let scan_content = "q\n300 0 0 200 0 0 cm\n/Im0 Do\nQ\n";
    let objects: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned()),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
             /Resources << /XObject << /Im0 5 0 R >> >> >>"
                .to_owned(),
        ),
        (
            4,
            format!(
                "<< /Length {} >>\nstream\n{scan_content}\nendstream",
                scan_content.len()
            ),
        ),
        (
            5,
            "<< /Type /XObject /Subtype /Image /Width 3 /Height 2 \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 18 >>\nstream\n"
                .to_owned()
                + "abcdefghijklmnopqr"
                + "\nendstream",
        ),
    ];
    let doc = open(&assemble(objects))?;
    let info = doc.edit_page(1)?;
    assert_eq!(info.non_editable, Some(NonEditableReason::ImageOnly));
    assert!(info.warnings.iter().any(|w| w.contains("OCR")));

    let mut path_ops = String::new();
    for _ in 0..30 {
        path_ops.push_str("10 10 5 5 re\n");
    }
    path_ops.push_str("0 0 0 rg f\n");
    let outlined = open(&simple_pdf(&path_ops, "[0 0 300 200]", ""))?;
    assert_eq!(
        outlined.edit_page(1)?.non_editable,
        Some(NonEditableReason::OutlinedText)
    );
    Ok(())
}

#[test]
fn transactions_revert_and_reapply_exact_bytes() -> TestResult<()> {
    let mut doc = open(&mixed_pdf())?;
    let original = doc.to_bytes()?;
    let id = doc
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("TARGET-TEXT-42"))
        .map(|object| object.id)
        .ok_or("no target")?;
    let tx = doc.edit_object_text(1, &id, "STEP-ONE", None, None, None)?;
    let changed = doc.to_bytes()?;
    assert_ne!(original, changed);
    doc.revert_transaction(&tx)?;
    assert_eq!(doc.to_bytes()?, original);
    doc.apply_transaction(&tx)?;
    assert_eq!(doc.to_bytes()?, changed);
    Ok(())
}

#[test]
fn font_substitution_is_deterministic_and_reported() -> TestResult<()> {
    let request = FontRequest::new("A font that does not exist").style(FontStyle::Bold);
    let mut first = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (A) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    let tx1 = first.insert_text(
        1,
        "HELLO",
        PageBox {
            x1: 10.0,
            y1: 10.0,
            x2: 110.0,
            y2: 30.0,
        },
        &request,
        12.0,
        [0.0, 0.0, 0.0],
    )?;
    let notices1 = tx1.substitution_notices();
    assert_eq!(notices1.len(), 1);
    assert!(notices1[0].contains("A font that does not exist"));

    let mut second = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (A) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    let tx2 = second.insert_text(
        1,
        "HELLO",
        PageBox {
            x1: 10.0,
            y1: 10.0,
            x2: 110.0,
            y2: 30.0,
        },
        &request,
        12.0,
        [0.0, 0.0, 0.0],
    )?;
    assert_eq!(tx1.fonts, tx2.fonts, "substitution must be deterministic");
    assert_eq!(notices1, tx2.substitution_notices());

    let standard = FontRequest::new("Helvetica").style(FontStyle::Italic);
    let mut third = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (A) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    let tx3 = third.insert_text(
        1,
        "HELLO",
        PageBox {
            x1: 10.0,
            y1: 10.0,
            x2: 110.0,
            y2: 30.0,
        },
        &standard,
        12.0,
        [0.0, 0.0, 0.0],
    )?;
    assert!(tx3.substitution_notices().is_empty());
    Ok(())
}

#[test]
fn inserted_png_image_reopens_and_extracts() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 3, image::Rgb([10, 20, 30])))
        .write_to(&mut png, image::ImageFormat::Png)?;
    let mut doc = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (A) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    let tx = doc.insert_image_bytes(
        1,
        &png.into_inner(),
        PageBox {
            x1: 20.0,
            y1: 20.0,
            x2: 120.0,
            y2: 120.0,
        },
    )?;
    assert!(!tx.is_empty());
    let out = dir.path().join("with-image.pdf");
    doc.save(&out)?;
    let reopened = open(&std::fs::read(&out)?)?;
    let images = reopened.embedded_images()?;
    assert!(
        images
            .iter()
            .any(|image| (image.width_px, image.height_px) == (4, 3))
    );
    let extracted = reopened.extract_images(dir.path())?;
    assert!(extracted.iter().any(|path| path.is_file()));
    Ok(())
}

#[test]
fn invalid_edits_do_not_corrupt_the_document() -> TestResult<()> {
    let mut doc = open(&mixed_pdf())?;
    let before = doc.to_bytes()?;
    assert!(
        doc.edit_object_text(1, "missing", "X", None, None, None)
            .is_err()
    );
    assert!(
        doc.move_objects(1, &["t0".to_owned()], f64::NAN, 0.0)
            .is_err()
    );
    assert!(doc.resize_objects(1, &["t0".to_owned()], 0.0, 1.0).is_err());
    assert!(
        doc.set_page_geometry(
            1,
            &PageGeometry::media(PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 0.0,
                y2: 10.0,
            }),
        )
        .is_err()
    );
    assert_eq!(doc.to_bytes()?, before);
    assert_eq!(doc.page_count(), 1);
    assert!(doc.edit_page(1)?.objects.len() >= 3);
    Ok(())
}

#[test]
fn fork_preserves_source_and_allows_editing() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("source.pdf");
    std::fs::write(&path, mixed_pdf())?;
    let doc = Document::open(&path, None)?;
    let mut fork = doc.fork_for_session()?;
    assert_eq!(fork.source_path(), Some(path.as_path()));
    let id = fork
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("TARGET-TEXT-42"))
        .map(|object| object.id)
        .ok_or("no target")?;
    assert!(
        !fork
            .edit_object_text(1, &id, "FORKED", None, None, None)?
            .is_empty()
    );
    assert_eq!(doc.page_count(), fork.page_count());
    Ok(())
}

#[test]
fn image_file_insert_requires_a_local_path() -> TestResult<()> {
    let mut doc = open(&mixed_pdf())?;
    let missing = Path::new("definitely-not-a-real-image-file.png");
    assert!(
        doc.insert_image_file(
            1,
            missing,
            PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
            },
        )
        .is_err()
    );
    Ok(())
}
