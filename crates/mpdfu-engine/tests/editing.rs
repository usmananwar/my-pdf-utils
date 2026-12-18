//! Engine-level tests for in-place editing: object discovery, byte-exact
//! edits, pixel-diff preservation, geometry, extraction, font substitution,
//! non-editable detection, and reversible transactions.

use std::fmt::Write as _;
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

fn cid_font_pdf() -> Vec<u8> {
    let content = "BT /F1 14 Tf 20 90 Td <00480069> Tj ET";
    let objects: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned()),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
             /Resources << /Font << /F1 << /Type /Font /Subtype /Type0 \
             /BaseFont /ExampleCID /Encoding /Identity-H \
             /DescendantFonts [] >> >> >> >>"
                .to_owned(),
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

fn custom_encoding_pdf() -> Vec<u8> {
    let content = "BT /F1 14 Tf 20 90 Td (encoded) Tj ET";
    let objects: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
        (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned()),
        (
            3,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
             /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 \
             /BaseFont /ExampleCustom /Encoding /MacRomanEncoding >> >> >> >>"
                .to_owned(),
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

fn raw_winansi_mixed_pdf() -> TestResult<Vec<u8>> {
    let mut pdf = mixed_pdf();
    let original = b"(TARGET-TEXT-42) Tj";
    let mut replacement = b"(caf\xe9)".to_vec();
    replacement.extend_from_slice(b"           ");
    replacement.extend_from_slice(b"Tj");
    if replacement.len() != original.len() {
        return Err("raw WinAnsi fixture replacement changed the stream length".into());
    }
    let start = pdf
        .windows(original.len())
        .position(|window| window == original)
        .ok_or("raw WinAnsi fixture target text is missing")?;
    pdf.splice(start..start + original.len(), replacement);
    Ok(pdf)
}

fn contains_raw_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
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
    clippy::too_many_lines,
    reason = "this regression checks raw byte preservation and pixel diffs across move, resize, save, reopen, and delete"
)]
fn moving_winansi_text_preserves_raw_high_bytes_and_discovery() -> TestResult<()> {
    let mut doc = open(&raw_winansi_mixed_pdf()?)?;
    let target = doc
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("café"))
        .ok_or("raw WinAnsi text was not discovered as café")?;
    assert!(target.editable);
    let original_bytes = doc.to_bytes()?;
    assert!(contains_raw_bytes(
        &original_bytes,
        b"(caf\xe9)           Tj"
    ));
    let id = target.id.clone();
    let region = PageBox {
        x1: target.bounds.x1 - 20.0,
        y1: target.bounds.y1 - 20.0,
        x2: target.bounds.x2 + 120.0,
        y2: target.bounds.y2 + 20.0,
    };
    let diff_counts = |before: &mpdfu_engine::RenderedPage, after: &mpdfu_engine::RenderedPage| {
        let mut inside = 0_usize;
        let mut outside = 0_usize;
        for y in 0..before.height_px as usize {
            for x in 0..before.width_px as usize {
                let index = (y * before.width_px as usize + x) * 4;
                if before.rgba8[index..index + 4] == after.rgba8[index..index + 4] {
                    continue;
                }
                let px = x as f64;
                let py = 200.0 - y as f64;
                if px >= region.x1 && px <= region.x2 && py >= region.y1 && py <= region.y2 {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
        }
        (inside, outside)
    };
    let before_move = doc.render_page_at_dpi(1, 72.0)?;

    doc.move_objects(1, &[id.clone()], 30.0, 0.0)?;
    let after_move = doc.render_page_at_dpi(1, 72.0)?;
    let (move_inside, move_outside) = diff_counts(&before_move, &after_move);
    assert!(
        move_inside > 0,
        "moving the high-byte text must change pixels"
    );
    assert_eq!(
        move_outside, 0,
        "moving it must preserve surrounding pixels"
    );
    let moved = doc
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.id == id && object.text.as_deref() == Some("café"))
        .ok_or("moved WinAnsi text was not rediscovered")?;
    assert!(moved.editable);
    let moved_bytes = doc.to_bytes()?;
    assert!(
        contains_raw_bytes(&moved_bytes, b"caf\xe9"),
        "moving the object must retain its original WinAnsi byte"
    );

    doc.resize_objects(1, &[moved.id.clone()], 1.4, 1.0)?;
    let after_resize = doc.render_page_at_dpi(1, 72.0)?;
    let (resize_inside, resize_outside) = diff_counts(&after_move, &after_resize);
    assert!(
        resize_inside > 0,
        "resizing the high-byte text must change pixels"
    );
    assert_eq!(
        resize_outside, 0,
        "resizing it must preserve surrounding pixels"
    );
    let resized = doc
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("café"))
        .ok_or("resized WinAnsi text was not rediscovered")?;
    assert!(resized.editable);

    let dir = tempfile::tempdir()?;
    let output = dir.path().join("raw-winansi-moved.pdf");
    doc.save(&output)?;
    let mut reopened = open(&std::fs::read(&output)?)?;
    assert!(
        reopened
            .edit_page(1)?
            .objects
            .iter()
            .any(|object| object.text.as_deref() == Some("café") && object.editable),
        "the text and its editable WinAnsi status must survive save/reopen"
    );
    assert_eq!(
        reopened.render_page_at_dpi(1, 72.0)?.rgba8,
        after_resize.rgba8,
        "save/reopen must preserve rendered output"
    );

    let delete_id = reopened
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("café"))
        .map(|object| object.id)
        .ok_or("reopened WinAnsi text was not discovered")?;
    let before_delete = reopened.render_page_at_dpi(1, 72.0)?;
    reopened.delete_objects(1, &[delete_id])?;
    let after_delete = reopened.render_page_at_dpi(1, 72.0)?;
    let (delete_inside, delete_outside) = diff_counts(&before_delete, &after_delete);
    assert!(delete_inside > 0, "deleting it must remove rendered text");
    assert_eq!(
        delete_outside, 0,
        "deleting it must preserve surrounding pixels"
    );
    let remaining = reopened.edit_page(1)?.objects;
    assert!(
        remaining
            .iter()
            .any(|object| object.kind == EditableKind::Image),
        "deleting the text must preserve the neighboring image"
    );
    assert!(
        remaining
            .iter()
            .any(|object| object.kind == EditableKind::Shape),
        "deleting the text must preserve the neighboring shape"
    );
    let remaining_bytes = reopened.to_bytes()?;
    assert!(!contains_raw_bytes(&remaining_bytes, b"caf\xe9"));
    assert!(bytes_contains(&remaining_bytes, "KEEP-SENTINEL-77"));
    Ok(())
}

#[test]
fn mixed_winansi_text_image_and_shape_transforms_preserve_raw_stream_bytes() -> TestResult<()> {
    let mut doc = open(&raw_winansi_mixed_pdf()?)?;
    let objects = doc.edit_page(1)?.objects;
    let mut ids = Vec::new();
    for (kind, text) in [
        (EditableKind::Text, Some("café")),
        (EditableKind::Shape, None),
        (EditableKind::Image, None),
    ] {
        let id = objects
            .iter()
            .find(|object| object.kind == kind && object.text.as_deref() == text)
            .map(|object| object.id.clone())
            .ok_or("mixed-content object was not discovered")?;
        ids.push(id);
    }

    doc.move_objects(1, &ids, 12.0, 6.0)?;
    doc.resize_objects(1, &ids, 1.1, 1.1)?;
    let transformed = doc.edit_page(1)?.objects;
    assert!(transformed.iter().any(|object| {
        object.kind == EditableKind::Text
            && object.text.as_deref() == Some("café")
            && object.editable
    }));
    assert!(
        transformed
            .iter()
            .any(|object| object.kind == EditableKind::Image)
    );
    assert!(
        transformed
            .iter()
            .any(|object| object.kind == EditableKind::Shape)
    );
    let bytes = doc.to_bytes()?;
    assert!(contains_raw_bytes(&bytes, b"caf\xe9"));
    assert!(bytes_contains(&bytes, "KEEP-SENTINEL-77"));

    let reopened = open(&bytes)?;
    let output_objects = reopened.edit_page(1)?.objects;
    assert!(output_objects.iter().any(|object| {
        object.kind == EditableKind::Text
            && object.text.as_deref() == Some("café")
            && object.editable
    }));
    assert!(
        output_objects
            .iter()
            .any(|object| object.kind == EditableKind::Image)
    );
    assert!(
        output_objects
            .iter()
            .any(|object| object.kind == EditableKind::Shape)
    );
    Ok(())
}

#[test]
#[allow(
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "the test independently checks move, resize, and delete pixel diffs"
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
    let before_resize = after;
    let after_resize = doc.render_page_at_dpi(1, 72.0)?;
    let intended_region = PageBox {
        x1: region.x1 - 10.0,
        y1: region.y1 - 10.0,
        x2: region.x2 + 100.0,
        y2: region.y2 + 10.0,
    };
    let mut resize_inside = 0_usize;
    let mut resize_outside = 0_usize;
    for y in 0..before_resize.height_px as usize {
        for x in 0..before_resize.width_px as usize {
            let index = (y * before_resize.width_px as usize + x) * 4;
            if before_resize.rgba8[index..index + 4] == after_resize.rgba8[index..index + 4] {
                continue;
            }
            let px = x as f64;
            let py = 200.0 - y as f64;
            if px >= intended_region.x1
                && px <= intended_region.x2
                && py >= intended_region.y1
                && py <= intended_region.y2
            {
                resize_inside += 1;
            } else {
                resize_outside += 1;
            }
        }
    }
    assert!(
        resize_inside > 0,
        "resizing text must alter its rendered pixels"
    );
    assert_eq!(
        resize_outside, 0,
        "resize changed pixels outside the text region"
    );

    let before_delete = after_resize;
    let deleted = doc.delete_objects(1, &[id])?;
    assert!(!deleted.is_empty());
    let after_delete = doc.render_page_at_dpi(1, 72.0)?;
    let mut delete_inside = 0_usize;
    let mut delete_outside = 0_usize;
    for y in 0..before_delete.height_px as usize {
        for x in 0..before_delete.width_px as usize {
            let index = (y * before_delete.width_px as usize + x) * 4;
            if before_delete.rgba8[index..index + 4] == after_delete.rgba8[index..index + 4] {
                continue;
            }
            let px = x as f64;
            let py = 200.0 - y as f64;
            if px >= intended_region.x1
                && px <= intended_region.x2
                && py >= intended_region.y1
                && py <= intended_region.y2
            {
                delete_inside += 1;
            } else {
                delete_outside += 1;
            }
        }
    }
    assert!(
        delete_inside > 0,
        "deleting text must alter its rendered pixels"
    );
    assert_eq!(
        delete_outside, 0,
        "delete changed pixels outside the text region"
    );
    let final_bytes = doc.to_bytes()?;
    assert!(!bytes_contains(&final_bytes, "TARGET-TEXT-42"));
    assert!(bytes_contains(&final_bytes, "KEEP-SENTINEL-77"));
    Ok(())
}

#[test]
#[allow(
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "pixel coordinates are bounded by the generated test page"
)]
fn image_shape_multi_select_edits_change_only_the_intended_pixels_and_reopen() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut doc = open(&mixed_pdf())?;
    let objects = doc.edit_page(1)?.objects;
    let shape = objects
        .iter()
        .find(|object| object.kind == EditableKind::Shape)
        .ok_or("no vector shape discovered")?;
    let image = objects
        .iter()
        .find(|object| object.kind == EditableKind::Image)
        .ok_or("no embedded image discovered")?;
    let ids = vec![shape.id.clone(), image.id.clone()];
    let before = doc.render_page_at_dpi(1, 72.0)?;

    doc.move_objects(1, &ids, 24.0, 8.0)?;
    doc.resize_objects(1, &ids, 1.2, 1.15)?;
    let changed = doc.render_page_at_dpi(1, 72.0)?;
    let intended_region = PageBox {
        x1: 0.0,
        y1: 0.0,
        x2: 175.0,
        y2: 100.0,
    };
    let mut changed_inside = 0_usize;
    let mut changed_outside = 0_usize;
    for y in 0..before.height_px as usize {
        for x in 0..before.width_px as usize {
            let index = (y * before.width_px as usize + x) * 4;
            if before.rgba8[index..index + 4] == changed.rgba8[index..index + 4] {
                continue;
            }
            let px = x as f64;
            let py = 200.0 - y as f64;
            if px >= intended_region.x1
                && px <= intended_region.x2
                && py >= intended_region.y1
                && py <= intended_region.y2
            {
                changed_inside += 1;
            } else {
                changed_outside += 1;
            }
        }
    }
    assert!(
        changed_inside > 0,
        "the image and vector shape should move/resize"
    );
    assert_eq!(
        changed_outside, 0,
        "multi-select edits changed pixels outside the objects' intended region"
    );

    let output = dir.path().join("moved-image-shape.pdf");
    doc.save(&output)?;
    let reopened = open(&std::fs::read(&output)?)?;
    assert_eq!(
        reopened.render_page_at_dpi(1, 72.0)?.rgba8,
        changed.rgba8,
        "saved and reopened output must render identically"
    );

    let mut reopened = reopened;
    let reopened_objects = reopened.edit_page(1)?.objects;
    let reopened_ids = vec![
        reopened_objects
            .iter()
            .find(|object| object.kind == EditableKind::Shape)
            .map(|object| object.id.clone())
            .ok_or("reopened shape missing")?,
        reopened_objects
            .iter()
            .find(|object| object.kind == EditableKind::Image)
            .map(|object| object.id.clone())
            .ok_or("reopened image missing")?,
    ];
    let before_delete = reopened.render_page_at_dpi(1, 72.0)?;
    reopened.delete_objects(1, &reopened_ids)?;
    let after_delete = reopened.render_page_at_dpi(1, 72.0)?;
    let mut delete_outside = 0_usize;
    let mut delete_inside = 0_usize;
    for y in 0..before_delete.height_px as usize {
        for x in 0..before_delete.width_px as usize {
            let index = (y * before_delete.width_px as usize + x) * 4;
            if before_delete.rgba8[index..index + 4] == after_delete.rgba8[index..index + 4] {
                continue;
            }
            let px = x as f64;
            let py = 200.0 - y as f64;
            if px >= intended_region.x1
                && px <= intended_region.x2
                && py >= intended_region.y1
                && py <= intended_region.y2
            {
                delete_inside += 1;
            } else {
                delete_outside += 1;
            }
        }
    }
    assert!(
        delete_inside > 0,
        "deleting both object kinds must change pixels"
    );
    assert_eq!(
        delete_outside, 0,
        "deletion must preserve surrounding pixels"
    );
    let bytes = reopened.to_bytes()?;
    assert!(bytes_contains(&bytes, "KEEP-SENTINEL-77"));
    assert!(bytes_contains(&bytes, "TARGET-TEXT-42"));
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
    doc.revert_transaction(&tx)?;
    let restored = doc.page_info(1)?;
    assert_eq!(restored.rotation_degrees, 0);
    assert_eq!(
        restored
            .media_box
            .map(|box_value| (box_value.width(), box_value.height())),
        Some((300.0, 200.0))
    );
    assert!(restored.crop_box.is_none());
    doc.apply_transaction(&tx)?;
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
    let mut doc = open(&mixed_pdf())?;
    let original = doc.to_bytes()?;
    let cancelled = doc.extract_to_document_with_check(&[1], || {
        Err(mpdfu_runtime::MpdfuError::cancelled("test extraction"))
    });
    assert!(
        cancelled
            .as_ref()
            .is_err_and(|error| error.category() == mpdfu_runtime::error::ErrorCategory::Cancelled)
    );
    assert_eq!(
        doc.to_bytes()?,
        original,
        "cancelled extraction must not mutate input"
    );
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
    for index in 0..24 {
        let x = 10 + (index % 8) * 12;
        let y = 10 + (index / 8) * 20;
        let _ = writeln!(
            &mut path_ops,
            "{x} {y} m {} {y} {} {} {} {} c f",
            x + 3,
            x + 3,
            y + 8,
            x + 6,
            y + 8
        );
    }
    let outlined = open(&simple_pdf(&path_ops, "[0 0 300 200]", ""))?;
    assert_eq!(
        outlined.edit_page(1)?.non_editable,
        Some(NonEditableReason::OutlinedText)
    );

    let mut vector_shapes_content = String::new();
    for index in 0..30 {
        let _ = writeln!(vector_shapes_content, "{} 10 5 5 re f", 5 + index * 8);
    }
    let vector_shapes = open(&simple_pdf(&vector_shapes_content, "[0 0 300 200]", ""))?;
    assert_eq!(vector_shapes.edit_page(1)?.non_editable, None);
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
fn system_truetype_font_is_embedded_reopened_and_remains_editable() -> TestResult<()> {
    let catalog = mpdfu_engine::FontCatalog::discover();
    let mut selected = None;
    for system_font in &catalog.fonts {
        if !system_font
            .path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf"))
        {
            continue;
        }
        let mut candidate = open(&simple_pdf("", "[0 0 300 200]", ""))?;
        let transaction = candidate.insert_text(
            1,
            "EMBEDDED-FONT",
            PageBox {
                x1: 20.0,
                y1: 80.0,
                x2: 180.0,
                y2: 105.0,
            },
            &FontRequest::new(&system_font.family),
            18.0,
            [0.0, 0.0, 0.0],
        );
        if let Ok(transaction) = transaction
            && transaction.fonts.first().is_some_and(|font| font.embedded)
            && candidate
                .render_page_at_dpi(1, 72.0)
                .is_ok_and(|rendered| rendered.rgba8.chunks_exact(4).any(|pixel| pixel[0] < 240))
        {
            selected = Some((candidate, system_font.family.clone()));
            break;
        }
    }
    let (mut doc, family) = selected.ok_or("no readable system TrueType font was found")?;
    let dir = tempfile::tempdir()?;
    let first = dir.path().join("embedded-font.pdf");
    doc.save(&first)?;
    let mut reopened = Document::open(&first, None)?;
    let parsed = lopdf::Document::load_mem(&std::fs::read(&first)?)?;
    let page_id = *parsed.get_pages().get(&1).ok_or("reopened page missing")?;
    let resources_id = parsed
        .get_dictionary(page_id)?
        .get(b"Resources")?
        .as_reference()?;
    let resources = parsed.get_dictionary(resources_id)?;
    let fonts = resources.get(b"Font")?.as_dict()?;
    let embedded = fonts.iter().any(|(_, value)| {
        let Ok(reference) = value.as_reference() else {
            return false;
        };
        let Ok(font) = parsed.get_dictionary(reference) else {
            return false;
        };
        let Ok(descriptor) = font.get(b"FontDescriptor") else {
            return false;
        };
        let Ok(descriptor_id) = descriptor.as_reference() else {
            return false;
        };
        parsed
            .get_dictionary(descriptor_id)
            .is_ok_and(|dict| dict.get(b"FontFile2").is_ok())
    });
    assert!(embedded, "a reopened font resource must contain FontFile2");

    let object = reopened
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("EMBEDDED-FONT"))
        .ok_or("inserted text using the embedded font was not discoverable")?;
    assert!(object.editable);
    reopened.edit_object_text(1, &object.id, "EDITED-EMBEDDED", None, None, None)?;
    let second = dir.path().join("edited-embedded-font.pdf");
    reopened.save(&second)?;
    let final_doc = Document::open(&second, None)?;
    let bytes = std::fs::read(&second)?;
    assert!(bytes_contains(&bytes, "EDITED-EMBEDDED"));
    let rendered = final_doc.render_page_at_dpi(1, 72.0)?;
    assert!(
        rendered.rgba8.chunks_exact(4).any(|pixel| pixel[0] < 240),
        "the reopened embedded font should render visible glyph pixels (family {family})"
    );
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
fn extracted_jpeg_keeps_its_original_encoded_bytes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut jpeg = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(3, 2, image::Rgb([30, 60, 90])))
        .write_to(&mut jpeg, image::ImageFormat::Jpeg)?;
    let jpeg_bytes = jpeg.into_inner();
    let mut doc = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (BASE) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    doc.insert_image_bytes(
        1,
        &jpeg_bytes,
        PageBox {
            x1: 30.0,
            y1: 40.0,
            x2: 90.0,
            y2: 80.0,
        },
    )?;
    let output = dir.path().join("jpeg.pdf");
    doc.save(&output)?;
    let reopened = open(&std::fs::read(&output)?)?;
    let image = reopened
        .embedded_images()?
        .into_iter()
        .find(|image| image.format == mpdfu_engine::ImageFormat::Jpeg)
        .ok_or("reopened JPEG image was not discovered")?;
    assert_eq!(image.bytes, jpeg_bytes);
    let paths = reopened.extract_images(dir.path())?;
    let extracted = paths
        .into_iter()
        .find(|path| path.extension().is_some_and(|ext| ext == "jpg"))
        .ok_or("JPEG was not extracted with its native extension")?;
    assert_eq!(std::fs::read(extracted)?, jpeg_bytes);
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
    assert!(
        doc.insert_image_bytes(
            1,
            b"not an image",
            PageBox {
                x1: 10.0,
                y1: 10.0,
                x2: 40.0,
                y2: 40.0,
            },
        )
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
    let bounds = PageBox {
        x1: 10.0,
        y1: 10.0,
        x2: 100.0,
        y2: 30.0,
    };
    let font = FontRequest::new("A missing family");
    for (box_value, size, color, text) in [
        (bounds, 0.0, [0.0, 0.0, 0.0], "INSERT"),
        (
            PageBox {
                x1: 10.0,
                y1: 10.0,
                x2: 10.0,
                y2: 30.0,
            },
            12.0,
            [0.0, 0.0, 0.0],
            "INSERT",
        ),
        (bounds, 12.0, [0.0, 1.5, 0.0], "INSERT"),
        (bounds, 12.0, [0.0, 0.0, 0.0], "UNSUPPORTED-☃"),
    ] {
        assert!(
            doc.insert_text(1, text, box_value, &font, size, color)
                .is_err()
        );
        assert_eq!(doc.to_bytes()?, before);
    }
    assert_eq!(doc.to_bytes()?, before);
    assert_eq!(doc.page_count(), 1);
    assert!(doc.edit_page(1)?.objects.len() >= 3);
    Ok(())
}

#[test]
fn invalid_late_geometry_and_text_options_leave_document_bytes_unchanged() -> TestResult<()> {
    let mut doc = open(&mixed_pdf())?;
    let text_id = doc
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("TARGET-TEXT-42"))
        .map(|object| object.id)
        .ok_or("no target")?;

    let before_geometry = doc.to_bytes()?;
    assert!(
        doc.set_page_geometry(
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
                    x2: 10.0,
                    y2: 290.0,
                }),
                rotation: Some(90),
            },
        )
        .is_err()
    );
    assert_eq!(doc.to_bytes()?, before_geometry);

    let before_text = doc.to_bytes()?;
    for (size, color) in [(Some(f64::NAN), None), (None, Some([0.0, 1.1, 0.0]))] {
        assert!(
            doc.edit_object_text(
                1,
                &text_id,
                "REPLACEMENT",
                Some(&FontRequest::new("A missing family")),
                size,
                color,
            )
            .is_err()
        );
        assert_eq!(doc.to_bytes()?, before_text);
    }
    assert!(
        doc.edit_object_text(1, &text_id, "unsupported-☃", None, None, None)
            .is_err()
    );
    assert_eq!(doc.to_bytes()?, before_text);

    let mut default_encoding = open(&simple_pdf(
        "BT /F1 12 Tf 10 10 Td (ASCII) Tj ET",
        "[0 0 300 200]",
        "",
    ))?;
    let id = default_encoding
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.kind == EditableKind::Text)
        .map(|object| object.id)
        .ok_or("no default-encoding text")?;
    let before = default_encoding.to_bytes()?;
    assert!(
        default_encoding
            .edit_object_text(1, &id, "café", None, None, None)
            .is_err()
    );
    assert_eq!(default_encoding.to_bytes()?, before);
    Ok(())
}

#[test]
fn cid_and_custom_encoding_text_is_marked_read_only_and_preserved() -> TestResult<()> {
    let original = cid_font_pdf();
    let mut doc = open(&original)?;
    let before = doc.to_bytes()?;
    let info = doc.edit_page(1)?;
    let text = info
        .objects
        .iter()
        .find(|object| object.kind == EditableKind::Text)
        .ok_or("CID text was not discovered")?;
    assert!(!text.editable);
    assert!(
        text.text.is_none(),
        "unmapped character codes must not be presented as decoded text"
    );
    assert!(
        text.editability_issue
            .as_deref()
            .is_some_and(|issue| issue.contains("Type 0/CID"))
    );
    assert!(
        info.warnings
            .iter()
            .any(|warning| warning.contains("read-only"))
    );
    assert!(
        doc.edit_object_text(1, &text.id, "damaged", None, None, None)
            .is_err()
    );
    assert_eq!(doc.to_bytes()?, before);

    let mut custom = open(&custom_encoding_pdf())?;
    let original_custom = custom.to_bytes()?;
    let custom_text = custom
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.kind == EditableKind::Text)
        .ok_or("custom-encoded text was not discovered")?;
    assert!(!custom_text.editable);
    assert!(
        custom
            .edit_object_text(1, &custom_text.id, "damaged", None, None, None)
            .is_err()
    );
    assert_eq!(custom.to_bytes()?, original_custom);

    let mut win_ansi = open(&mixed_pdf())?;
    let supported = win_ansi
        .edit_page(1)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some("TARGET-TEXT-42"))
        .ok_or("WinAnsi text was not discovered")?;
    assert!(supported.editable);
    assert!(
        !win_ansi
            .edit_object_text(1, &supported.id, "still editable", None, None, None)?
            .is_empty()
    );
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
