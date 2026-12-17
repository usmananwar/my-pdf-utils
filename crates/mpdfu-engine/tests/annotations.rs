//! Acceptance tests for standard PDF annotations.
//!
//! Fixtures are generated in memory from original text and image data. Every
//! assertion here reads the **reopened file**, not the in-memory document, so
//! a test cannot pass on state that was never serialised.

mod common;

use std::io::Cursor;

use common::{DocSpec, EncryptKind, PageSpec, TestResult, build_bytes, encrypt_bytes, write_in};
use image::{ImageFormat, RgbImage};
use lopdf::{Dictionary, Object};
use mpdfu_engine::{
    AnnotationFilter, AnnotationId, AnnotationPatch, AnnotationSpec, AnnotationType, Document,
    LineEnding, PageBox, RedactionSpec,
};

fn open(text: &str) -> TestResult<Document> {
    let bytes = build_bytes(&DocSpec {
        pages: vec![PageSpec::new(text).sized(300.0, 400.0)],
        ..DocSpec::default()
    })?;
    Ok(Document::open_from_bytes(&bytes, None)?)
}

fn rect() -> PageBox {
    PageBox {
        x1: 20.0,
        y1: 200.0,
        x2: 140.0,
        y2: 240.0,
    }
}

fn raw_annotations(bytes: &[u8]) -> TestResult<Vec<Dictionary>> {
    let doc = lopdf::Document::load_mem(bytes)?;
    let mut out = Vec::new();
    for object in doc.objects.values() {
        if let Ok(dict) = object.as_dict() {
            let is_annot = dict
                .get(b"Type")
                .ok()
                .and_then(|value| value.as_name().ok())
                .is_some_and(|name| name == b"Annot");
            if is_annot {
                out.push(dict.clone());
            }
        }
    }
    Ok(out)
}

fn name_of(dict: &Dictionary, key: &[u8]) -> Option<String> {
    dict.get(key)
        .ok()?
        .as_name()
        .ok()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    reason = "fixture geometry values are small whole or simple fractional points"
)]
fn number_of(dict: &Dictionary, key: &[u8]) -> Option<f64> {
    match dict.get(key).ok()? {
        Object::Real(value) => Some(f64::from(*value)),
        Object::Integer(value) => Some(*value as f64),
        _ => None,
    }
}

fn text_of(dict: &Dictionary, key: &[u8]) -> Option<String> {
    lopdf::decode_text_string(dict.get(key).ok()?).ok()
}

fn array_of<'a>(dict: &'a Dictionary, key: &[u8]) -> Option<&'a Vec<Object>> {
    dict.get(key).ok()?.as_array().ok()
}

fn sub_dict<'a>(dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    dict.get(key).ok()?.as_dict().ok()
}

fn find_annot<'a>(annots: &'a [Dictionary], subtype: &str) -> Option<&'a Dictionary> {
    annots
        .iter()
        .find(|dict| name_of(dict, b"Subtype").as_deref() == Some(subtype))
}

fn png_bytes() -> TestResult<Vec<u8>> {
    let image = RgbImage::from_pixel(4, 4, image::Rgb([10, 20, 30]));
    let mut cursor = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image).write_to(&mut cursor, ImageFormat::Png)?;
    Ok(cursor.into_inner())
}

// i18n-exempt: clippy allow reason, not UI copy.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one acceptance test asserts every standard annotation object in one reopened file"
)]
fn every_annotation_type_is_a_real_object_after_save_and_reopen() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "source.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("Anchor text").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;

    let note = AnnotationSpec::new(AnnotationType::Text, 1, rect())
        .with_author("Alice")
        .with_contents("a note")
        .with_modified("D:20260102030405Z");
    let stamp = AnnotationSpec::new(AnnotationType::Stamp, 1, rect())
        .with_stamp_name("Approved")
        .with_text("Approved")
        .with_opacity(0.8);
    let highlight = AnnotationSpec::new(AnnotationType::Highlight, 1, rect())
        .with_text("Anchor text")
        .with_color([0.1, 0.2, 0.3])
        .with_opacity(0.5);
    let ink = AnnotationSpec::new(AnnotationType::Ink, 1, rect())
        .with_color([0.4, 0.5, 0.6])
        .with_width(3.0)
        .with_strokes(vec![vec![(20.0, 200.0), (40.0, 220.0), (60.0, 210.0)]]);
    let shapes = [
        AnnotationType::Square,
        AnnotationType::Circle,
        AnnotationType::Line,
        AnnotationType::Polygon,
        AnnotationType::Polyline,
    ];
    let mut ids = vec![
        doc.add_annotation(&note)?,
        doc.add_annotation(&stamp)?,
        doc.add_annotation(&highlight)?,
        doc.add_annotation(&ink)?,
    ];
    for kind in shapes {
        let mut spec = AnnotationSpec::new(kind, 1, rect())
            .with_color([0.2, 0.4, 0.6])
            .with_fill([0.9, 0.8, 0.7])
            .with_opacity(0.75)
            .with_width(2.5);
        if kind == AnnotationType::Line {
            spec = spec.with_line_ends(LineEnding::None, LineEnding::OpenArrow);
        }
        if matches!(kind, AnnotationType::Polygon | AnnotationType::Polyline) {
            spec = spec.with_points(vec![(20.0, 200.0), (60.0, 220.0), (80.0, 240.0)]);
        }
        ids.push(doc.add_annotation(&spec)?);
    }
    let whiteout = AnnotationSpec::new(AnnotationType::Whiteout, 1, rect());
    ids.push(doc.add_annotation(&whiteout)?);

    let output = dir.path().join("annotated.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let reopened = Document::open(&output, None)?;
    let annots = raw_annotations(&bytes)?;
    assert_eq!(annots.len(), ids.len());

    let note_annot = find_annot(&annots, "Text").ok_or("missing /Text annotation")?;
    assert_eq!(text_of(note_annot, b"T").as_deref(), Some("Alice"));
    assert_eq!(text_of(note_annot, b"Contents").as_deref(), Some("a note"));
    assert_eq!(
        text_of(note_annot, b"M").as_deref(),
        Some("D:20260102030405Z")
    );
    assert!(note_annot.get(b"AP").is_ok());

    let stamp_annot = find_annot(&annots, "Stamp").ok_or("missing /Stamp annotation")?;
    assert_eq!(name_of(stamp_annot, b"Name").as_deref(), Some("Approved"));
    assert!(number_of(stamp_annot, b"CA").is_some_and(|value| (value - 0.8).abs() < 1.0e-6));
    assert!(stamp_annot.get(b"AP").is_ok());

    let highlight_annot = find_annot(&annots, "Highlight").ok_or("missing /Highlight")?;
    let quads = array_of(highlight_annot, b"QuadPoints").ok_or("missing /QuadPoints")?;
    assert_eq!(quads.len(), 8, "one text span has four quad points");
    assert!(
        quads
            .iter()
            .all(|value| matches!(value, Object::Real(_) | Object::Integer(_)))
    );

    let ink_annot = find_annot(&annots, "Ink").ok_or("missing /Ink")?;
    let ink_list = array_of(ink_annot, b"InkList").ok_or("missing /InkList")?;
    assert_eq!(ink_list.len(), 1);
    assert_eq!(ink_list[0].as_array().ok().map_or(0, Vec::len), 6);
    assert_eq!(number_of(ink_annot, b"W"), None);
    let border = sub_dict(ink_annot, b"BS").ok_or("missing /BS")?;
    assert_eq!(number_of(border, b"W"), Some(3.0));

    for subtype in ["Square", "Circle", "Line"] {
        let shape = find_annot(&annots, subtype).ok_or("missing shape")?;
        assert!(shape.get(b"AP").is_ok());
        assert_eq!(number_of(shape, b"CA"), Some(0.75));
        let color = array_of(shape, b"C").ok_or("missing /C")?;
        assert_eq!(color.len(), 3);
    }
    let line = find_annot(&annots, "Line").ok_or("missing line")?;
    assert_eq!(name_of(line, b"LE"), None); // /LE is an array, not a name
    let ends = array_of(line, b"LE").ok_or("missing /LE")?;
    assert_eq!(name_of_dict_object(&ends[1]), Some("OpenArrow".to_owned()));

    let inventory = reopened.annotation_inventory(&AnnotationFilter::new())?;
    assert_eq!(inventory.len(), ids.len());
    let kinds: Vec<AnnotationType> = inventory.iter().map(|record| record.kind).collect();
    assert!(kinds.contains(&AnnotationType::Whiteout));
    assert!(kinds.contains(&AnnotationType::Text));
    Ok(())
}

fn name_of_dict_object(object: &Object) -> Option<String> {
    object
        .as_name()
        .ok()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

#[test]
fn markup_anchor_survives_and_text_search_still_matches() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "text.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("the secret phrase is here").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    assert!(doc.find_text_region(1, "secret phrase")?.is_some());
    let spec = AnnotationSpec::new(AnnotationType::Underline, 1, rect())
        .with_text("secret phrase")
        .with_color([0.0, 0.0, 1.0]);
    let id = doc.add_annotation(&spec)?;

    let output = dir.path().join("marked.pdf");
    doc.save(&output)?;
    let mut reopened = Document::open(&output, None)?;
    let record = reopened.annotation(id)?.ok_or("annotation lost on save")?;
    assert_eq!(record.kind, AnnotationType::Underline);
    assert_eq!(record.quad_points.len(), 4);
    assert!(record.rect.x2 > record.rect.x1);
    assert!(reopened.find_text_region(1, "secret phrase")?.is_some());

    let missing =
        AnnotationSpec::new(AnnotationType::Highlight, 1, rect()).with_text("not on page");
    assert!(reopened.add_annotation(&missing).is_err());
    Ok(())
}

#[test]
fn custom_stamps_from_text_and_image_persist() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "stamps.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("stamp page").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let text_stamp = AnnotationSpec::new(AnnotationType::Stamp, 1, rect())
        .with_text("Custom label")
        .with_color([0.1, 0.2, 0.3]);
    let image_stamp = AnnotationSpec::new(AnnotationType::Stamp, 1, rect())
        .with_text("image")
        .with_image(png_bytes()?);
    doc.add_annotation(&text_stamp)?;
    doc.add_annotation(&image_stamp)?;
    let output = dir.path().join("stamped.pdf");
    doc.save(&output)?;

    let bytes = std::fs::read(&output)?;
    let annots = raw_annotations(&bytes)?;
    let stamps: Vec<&Dictionary> = annots
        .iter()
        .filter(|dict| name_of(dict, b"Subtype").as_deref() == Some("Stamp"))
        .collect();
    assert_eq!(stamps.len(), 2);
    assert!(stamps.iter().all(|dict| dict.get(b"AP").is_ok()));
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let has_image = parsed.objects.values().any(|object| {
        let dict = match object {
            Object::Stream(stream) => Some(&stream.dict),
            Object::Dictionary(dict) => Some(dict),
            _ => None,
        };
        dict.and_then(|dict| dict.get(b"Subtype").ok())
            .and_then(|value| value.as_name().ok())
            .is_some_and(|name| name == b"Image")
    });
    assert!(has_image, "custom image stamp must embed an image XObject");
    Ok(())
}

#[test]
fn unapplied_whiteout_is_removable_and_applied_whiteout_is_irrecoverable() -> TestResult<()> {
    let sentinel = "wh4t3out-s3nt1n3l";
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "whiteout.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new(sentinel).sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let original = std::fs::read(&input)?;

    let mut doc = Document::open(&input, None)?;
    let id = doc.add_annotation(&AnnotationSpec::new(AnnotationType::Whiteout, 1, rect()))?;
    assert_eq!(
        doc.annotation(id)?.ok_or("whiteout missing")?.kind,
        AnnotationType::Whiteout
    );
    assert!(doc.apply_whiteout_annotation(id, false).is_err());
    let output = dir.path().join("unapplied.pdf");
    doc.save(&output)?;
    let mut unapplied = Document::open(&output, None)?;
    assert_eq!(
        unapplied.annotation(id)?.ok_or("whiteout lost")?.kind,
        AnnotationType::Whiteout
    );
    assert!(unapplied.delete_annotation(id).is_ok());

    // A permanent application must go through the redaction pipeline.
    let mut doc = Document::open(&input, None)?;
    let id = doc.add_annotation(&AnnotationSpec::new(AnnotationType::Whiteout, 1, rect()))?;
    let summary = doc.apply_whiteout_annotation(id, true)?;
    assert_eq!(summary.pages_redacted, vec![1]);
    let applied = dir.path().join("applied.pdf");
    doc.save(&applied)?;
    let bytes = std::fs::read(&applied)?;
    assert!(
        raw_annotations(&bytes)?.is_empty(),
        "redaction removes every annotation"
    );
    assert!(
        find_ascii(&bytes, sentinel).is_none(),
        "sentinel must not survive in raw bytes"
    );
    let utf16: Vec<u8> = sentinel.encode_utf16().flat_map(u16::to_be_bytes).collect();
    assert!(
        find_bytes(&bytes, &utf16).is_none(),
        "sentinel must not survive as UTF-16"
    );
    assert_eq!(
        std::fs::read(&input)?,
        original,
        "input must stay byte-identical"
    );

    let reopened = Document::open(&applied, None)?;
    assert!(reopened.annotation(id)?.is_none());
    let rendered = reopened.render_page_at_dpi(1, 72.0)?;
    let scale_x = f64::from(rendered.width_px) / 300.0;
    let scale_y = f64::from(rendered.height_px) / 400.0;
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "bounded by the rendered page dimensions"
    )]
    let px = (
        (80.0 * scale_x) as usize,
        ((400.0 - 220.0) * scale_y) as usize,
    );
    let index = (px.1 * rendered.width_px as usize + px.0) * 4;
    assert!(index + 2 < rendered.rgba8.len());
    assert!(
        rendered.rgba8[index] < 16
            && rendered.rgba8[index + 1] < 16
            && rendered.rgba8[index + 2] < 16,
        "the whiteout region must be opaque black"
    );
    Ok(())
}

fn find_ascii(haystack: &[u8], needle: &str) -> Option<usize> {
    find_bytes(haystack, needle.as_bytes())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[test]
fn annotations_survive_page_preserving_operations() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "pages.pdf",
        &build_bytes(&DocSpec {
            pages: vec![
                PageSpec::new("first page").sized(300.0, 400.0),
                PageSpec::new("second page").sized(300.0, 400.0),
            ],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Text, 2, rect()).with_contents("keep me"),
    )?;
    doc.rotate_page(2, 90)?;
    let output = dir.path().join("rotated.pdf");
    doc.save(&output)?;
    let reopened = Document::open(&output, None)?;
    assert_eq!(
        reopened
            .annotation(id)?
            .ok_or("annotation lost after rotate")?
            .contents
            .as_deref(),
        Some("keep me")
    );

    let (mut extracted, _) = reopened.extract_to_document(&[2])?;
    let output2 = dir.path().join("extracted.pdf");
    extracted.save(&output2)?;
    let reopened2 = Document::open(&output2, None)?;
    assert_eq!(reopened2.page_count(), 1);
    let remaining = reopened2.annotation_inventory(&AnnotationFilter::new())?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].contents.as_deref(), Some("keep me"));
    Ok(())
}

#[test]
fn invalid_placement_is_rejected_and_input_is_untouched() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "invalid.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("plain text").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let original = std::fs::read(&input)?;
    let mut doc = Document::open(&input, None)?;
    let bad_page = AnnotationSpec::new(AnnotationType::Text, 99, rect());
    assert!(doc.add_annotation(&bad_page).is_err());
    let bad_rect = AnnotationSpec::new(
        AnnotationType::Text,
        1,
        PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: 0.0,
            y2: 10.0,
        },
    );
    assert!(doc.add_annotation(&bad_rect).is_err());
    let bad_color =
        AnnotationSpec::new(AnnotationType::Text, 1, rect()).with_color([2.0, 0.0, 0.0]);
    assert!(bad_color.validate(&doc).is_err());
    let spec = AnnotationSpec::new(AnnotationType::Text, 1, rect());
    let id = doc.add_annotation(&spec)?;
    assert!(
        doc.update_annotation(
            id,
            &AnnotationPatch::new().with_rect(PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 0.0,
                y2: 1.0,
            }),
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&input)?, original);

    // A permanent whiteout needs confirmation before anything is written.
    let whiteout = doc.add_annotation(&AnnotationSpec::new(AnnotationType::Whiteout, 1, rect()))?;
    assert!(doc.apply_whiteout_annotation(whiteout, false).is_err());
    let raw_spec = RedactionSpec::new(Vec::new());
    assert!(raw_spec.validate(&doc).is_err());
    Ok(())
}

#[test]
fn encrypted_input_can_be_annotated_and_saved() -> TestResult<()> {
    let mut fixture = lopdf::Document::load_mem(&build_bytes(&DocSpec {
        pages: vec![PageSpec::new("protected").sized(300.0, 400.0)],
        ..DocSpec::default()
    })?)?;
    let bytes = encrypt_bytes(&mut fixture, EncryptKind::Aes128, "owner", "user")?;
    let dir = tempfile::tempdir()?;
    let input = write_in(dir.path(), "protected.pdf", &bytes)?;
    assert!(Document::open(&input, None).is_err());
    let mut doc = Document::open(&input, Some("user"))?;
    let id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Text, 1, rect())
            .with_author("Reader")
            .with_contents("allowed"),
    )?;
    let output = dir.path().join("copy.pdf");
    let summary = doc.save(&output)?;
    assert!(summary.warnings.iter().any(|w| w.contains("not encrypted")));
    let reopened = Document::open(&output, None)?;
    assert_eq!(
        reopened
            .annotation(id)?
            .ok_or("annotation lost")?
            .contents
            .as_deref(),
        Some("allowed")
    );
    Ok(())
}

#[test]
fn annotation_handles_are_stable_across_inventory_filters() -> TestResult<()> {
    let mut doc = open("filter text")?;
    let id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Text, 1, rect())
            .with_author("Zoe")
            .with_contents("report"),
    )?;
    let filtered = doc.annotation_inventory(
        &AnnotationFilter::new()
            .with_author("zoe")
            .with_text("REPORT"),
    )?;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, id);
    assert_eq!(filtered[0].page, 1);
    assert!(filtered[0].has_appearance);
    Ok(())
}

#[test]
fn zero_id_handle_is_not_found() -> TestResult<()> {
    let doc = open("nothing")?;
    assert!(doc.annotation(AnnotationId::from_numbers(0, 0))?.is_none());
    Ok(())
}

fn normal_appearance<'a>(
    doc: &'a lopdf::Document,
    ann: &'a Dictionary,
) -> Option<&'a lopdf::Stream> {
    let ap = ann.get(b"AP").ok()?.as_dict().ok()?;
    let normal_id = ap.get(b"N").ok()?.as_reference().ok()?;
    doc.objects.get(&normal_id)?.as_stream().ok()
}

fn resolved_dict(doc: &lopdf::Document, value: &Object) -> Option<Dictionary> {
    match value {
        Object::Reference(id) => doc.objects.get(id)?.as_dict().ok().cloned(),
        Object::Dictionary(dict) => Some(dict.clone()),
        _ => None,
    }
}

#[test]
fn line_and_arrow_write_standard_l_endpoints_and_update_them() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "lines.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("plain").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let line = PageBox {
        x1: 30.0,
        y1: 100.0,
        x2: 200.0,
        y2: 180.0,
    };
    let line_id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Line, 1, line)
            .with_line_endpoints((30.0, 100.0), (200.0, 180.0)),
    )?;
    let arrow_id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Line, 1, line)
            .with_line_ends(LineEnding::None, LineEnding::OpenArrow)
            .with_line_endpoints((30.0, 100.0), (200.0, 180.0)),
    )?;

    let output = dir.path().join("lines-out.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let annots = raw_annotations(&bytes)?;
    let lines: Vec<&Dictionary> = annots
        .iter()
        .filter(|a| name_of(a, b"Subtype").as_deref() == Some("Line"))
        .collect();
    assert_eq!(lines.len(), 2);
    for annot in &lines {
        let endpoints = array_of(annot, b"L").ok_or("missing /L")?;
        assert_eq!(endpoints.len(), 4);
        assert!((number_of_value(&parsed, &endpoints[0]) - 30.0).abs() < 0.01);
        assert!((number_of_value(&parsed, &endpoints[1]) - 100.0).abs() < 0.01);
        assert!((number_of_value(&parsed, &endpoints[2]) - 200.0).abs() < 0.01);
        assert!((number_of_value(&parsed, &endpoints[3]) - 180.0).abs() < 0.01);
        let ap = normal_appearance(&parsed, annot).ok_or("missing appearance")?;
        let content = String::from_utf8_lossy(&ap.content);
        assert!(content.contains(" m "), "line appearance must draw a path");
        assert!(content.contains("/Gs0 gs"), "appearance must use Gs0");
    }
    let arrow = lines
        .iter()
        .find(|a| a.get(b"LE").is_ok())
        .ok_or("missing arrow /LE")?;
    let endings = array_of(arrow, b"LE").ok_or("missing /LE array")?;
    assert_eq!(
        name_of_dict_object(&endings[1]),
        Some("OpenArrow".to_owned())
    );

    let mut reopened = Document::open(&output, None)?;
    let moved = PageBox {
        x1: 60.0,
        y1: 200.0,
        x2: 160.0,
        y2: 280.0,
    };
    reopened.retarget_annotation(line_id, moved)?;
    reopened.retarget_annotation(arrow_id, moved)?;
    let output2 = dir.path().join("lines-moved.pdf");
    reopened.save(&output2)?;
    let moved_bytes = std::fs::read(&output2)?;
    let moved_annots = raw_annotations(&moved_bytes)?;
    for annot in moved_annots
        .iter()
        .filter(|a| name_of(a, b"Subtype").as_deref() == Some("Line"))
    {
        let endpoints = array_of(annot, b"L").ok_or("missing /L after move")?;
        assert!(
            (number_of_value(&lopdf::Document::load_mem(&moved_bytes)?, &endpoints[0]) - 60.0)
                .abs()
                < 0.01
        );
    }
    Ok(())
}

// i18n-exempt: clippy allow reason, not UI copy.
#[allow(
    clippy::cast_precision_loss,
    reason = "fixture geometry uses small integers"
)]
fn number_of_value(_doc: &lopdf::Document, value: &Object) -> f64 {
    match value {
        Object::Real(v) => f64::from(*v),
        Object::Integer(v) => *v as f64,
        _ => f64::NAN,
    }
}

/// Every `/<name> gs` operand used by an appearance content stream.
fn graphics_states_used(content: &str) -> Vec<String> {
    let tokens: Vec<&str> = content.split_whitespace().collect();
    tokens
        .windows(2)
        .filter(|pair| pair[1] == "gs")
        .filter_map(|pair| pair[0].strip_prefix('/').map(str::to_owned))
        .collect()
}

// i18n-exempt: clippy allow reason, not UI copy.
#[test]
#[allow(
    clippy::cast_precision_loss,
    reason = "fixture geometry uses small integers"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one acceptance test asserts every appearance resource and its rendering"
)]
fn every_appearance_resolves_the_graphics_state_it_uses() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "resources.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("resource phrase").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    // Baseline without annotations: the rendering difference below can only
    // come from the annotations, not from the fixture text.
    let baseline = doc.render_page_at_dpi(1, 72.0)?;
    let rect = PageBox {
        x1: 20.0,
        y1: 200.0,
        x2: 140.0,
        y2: 240.0,
    };
    // Deliberately non-default so a hardcoded 1.0 cannot satisfy the alpha
    // assertions below.
    let opacity = 0.35;
    let specs = [
        AnnotationSpec::new(AnnotationType::Text, 1, rect)
            .with_contents("note")
            .with_opacity(opacity),
        AnnotationSpec::new(AnnotationType::Stamp, 1, rect)
            .with_text("Draft")
            .with_opacity(opacity),
        AnnotationSpec::new(AnnotationType::Highlight, 1, rect)
            .with_text("resource phrase")
            .with_opacity(opacity),
        AnnotationSpec::new(AnnotationType::Ink, 1, rect)
            .with_color([0.2, 0.3, 0.4])
            .with_opacity(opacity)
            .with_strokes(vec![vec![(20.0, 200.0), (60.0, 220.0), (140.0, 240.0)]]),
        AnnotationSpec::new(AnnotationType::Square, 1, rect).with_opacity(opacity),
        AnnotationSpec::new(AnnotationType::Line, 1, rect).with_opacity(opacity),
    ];
    for spec in &specs {
        doc.add_annotation(spec)?;
    }
    let output = dir.path().join("resources-out.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("NaN"), "the saved file must not contain NaN");
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let annots = raw_annotations(&bytes)?;
    assert_eq!(annots.len(), specs.len());
    for ann in &annots {
        let subtype = name_of(ann, b"Subtype").ok_or("annotation without subtype")?;
        let ap = normal_appearance(&parsed, ann).ok_or("missing appearance stream")?;
        let content = String::from_utf8_lossy(&ap.content);
        assert!(content.contains("/Gs0 gs"), "content must use Gs0");
        // The stream must actually draw something: a path or a filled/stroked
        // rectangle operator, not just the graphics-state selection.
        assert!(
            content.contains(" m") || content.contains(" re"),
            "{subtype} appearance must draw: {content}"
        );
        let resources = resolved_dict(
            &parsed,
            ap.dict.get(b"Resources").ok().ok_or("no Resources")?,
        )
        .ok_or("appearance has no resources")?;
        let states = resolved_dict(
            &parsed,
            resources.get(b"ExtGState").ok().ok_or("no ExtGState")?,
        )
        .ok_or("appearance has no ExtGState")?;
        // Every graphics-state name referenced by the stream must resolve.
        let used = graphics_states_used(&content);
        assert!(!used.is_empty(), "{subtype} must select a graphics state");
        for name in &used {
            assert!(
                states.get(name.as_bytes()).is_ok(),
                "{subtype} uses /{name}, which is missing from /ExtGState"
            );
        }
        let gs = states.get(b"Gs0").ok().ok_or("no Gs0")?;
        let gs_dict = resolved_dict(&parsed, gs).ok_or("Gs0 does not resolve")?;
        for key in [b"CA", b"ca"] {
            let alpha = number_of(&gs_dict, key).unwrap_or(f64::NAN);
            assert!(
                (alpha - opacity).abs() < 0.001,
                "{subtype} Gs0 {} must equal the requested opacity {opacity}, got {alpha}",
                String::from_utf8_lossy(key)
            );
        }
        let is_markup = matches!(subtype.as_str(), "Highlight" | "Underline" | "StrikeOut");
        let blend = name_of(&gs_dict, b"BM");
        if is_markup {
            assert_eq!(
                blend.as_deref(),
                Some("Multiply"),
                "{subtype} must blend with Multiply"
            );
        }
        if content.contains("/Im0 Do") {
            let xobjects =
                resolved_dict(&parsed, resources.get(b"XObject").ok().ok_or("no XObject")?)
                    .ok_or("missing XObject dictionary")?;
            assert!(xobjects.get(b"Im0").is_ok(), "/Im0 resource must resolve");
        }
        if content.contains("/Helv") {
            let fonts = resolved_dict(&parsed, resources.get(b"Font").ok().ok_or("no Font")?)
                .ok_or("missing Font dictionary")?;
            assert!(fonts.get(b"Helv").is_ok(), "/Helv resource must resolve");
        }
    }
    let reopened = Document::open(&output, None)?;
    let rendered = reopened.render_page_at_dpi(1, 72.0)?;
    assert_eq!(
        baseline.rgba8.len(),
        rendered.rgba8.len(),
        "the page must render at the same size"
    );
    let changed = baseline
        .rgba8
        .iter()
        .zip(rendered.rgba8.iter())
        .filter(|(before, after)| before != after)
        .count();
    assert!(
        changed > 100,
        "the annotations must change rendered pixels; only {changed} pixels differ \
         from the annotation-free baseline (fixture text alone cannot explain them)"
    );
    Ok(())
}

#[test]
fn multi_line_and_repeated_occurrences_each_get_a_quad() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let prefix = concat!(
        "BT /F1 12 Tf 1 0 0 1 40 350 Tm (alpha needle beta needle) Tj ",
        "1 0 0 1 40 320 Tm (needle on the second line) Tj ET"
    )
    .to_owned();
    let mut page = PageSpec::new("").sized(300.0, 400.0);
    page.prefix_ops = prefix;
    let input = write_in(
        dir.path(),
        "multi.pdf",
        &build_bytes(&DocSpec {
            pages: vec![page],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let spans = doc.find_text_spans(1, "needle")?;
    assert_eq!(
        spans.len(),
        3,
        "two occurrences on line one and one on line two"
    );
    assert!(
        spans[0].y1 > spans[2].y1,
        "later line must have a lower PDF y"
    );
    let rect = PageBox {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 10.0,
    };
    for (occurrence, span) in spans.iter().enumerate() {
        let id = doc.add_annotation(
            &AnnotationSpec::new(AnnotationType::Underline, 1, rect)
                .with_text("needle")
                .with_occurrence(occurrence),
        )?;
        let record = doc.annotation(id)?.ok_or("markup missing")?;
        assert_eq!(record.quad_points.len(), 4);
        assert!((record.quad_points[0].1 - span.y2).abs() < 0.01);
    }
    let output = dir.path().join("multi-out.pdf");
    doc.save(&output)?;
    let reopened = Document::open(&output, None)?;
    assert_eq!(reopened.find_text_spans(1, "needle")?.len(), 3);
    assert_eq!(
        reopened
            .annotation_inventory(&AnnotationFilter::new())?
            .len(),
        3
    );
    Ok(())
}

// i18n-exempt: clippy allow reason, not UI copy.
#[test]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "image dimensions in the test are small positive integers"
)]
fn tall_and_wide_image_stamps_declare_matching_dimensions() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "stamps.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("image page").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let rect = PageBox {
        x1: 20.0,
        y1: 200.0,
        x2: 140.0,
        y2: 240.0,
    };
    for (width, height) in [(8_u32, 400_u32), (400_u32, 8_u32)] {
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|index| {
                [
                    u8::try_from(index % 256).unwrap_or(0),
                    u8::try_from((index / 7) % 256).unwrap_or(0),
                    32_u8,
                ]
            })
            .collect();
        let rgb = image::RgbImage::from_raw(width, height, pixels).ok_or("bad image buffer")?;
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(rgb).write_to(&mut cursor, image::ImageFormat::Png)?;
        doc.add_annotation(
            &AnnotationSpec::new(AnnotationType::Stamp, 1, rect)
                .with_text("image")
                .with_image(cursor.into_inner()),
        )?;
    }
    let output = dir.path().join("stamps-out.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let mut checked = 0usize;
    for object in parsed.objects.values() {
        let Object::Stream(stream) = object else {
            continue;
        };
        if name_of(&stream.dict, b"Subtype").as_deref() != Some("Image") {
            continue;
        }
        let w = number_of(&stream.dict, b"Width").ok_or("missing image width")? as usize;
        let h = number_of(&stream.dict, b"Height").ok_or("missing image height")? as usize;
        assert!(w > 0 && h > 0);
        if stream.dict.get(b"Filter").is_err() {
            assert_eq!(
                stream.content.len(),
                w * h * 3,
                "raw RGB payload must match dimensions"
            );
        }
        assert!(w <= 2048 && h <= 2048);
        checked += 1;
    }
    assert!(checked >= 2, "two image XObjects expected");
    let reopened = Document::open(&output, None)?;
    let rendered = reopened.render_page_at_dpi(1, 72.0)?;
    assert!(rendered.rgba8.iter().any(|v| *v < 250));
    Ok(())
}

#[test]
fn patch_validation_rejects_non_finite_geometry_and_bad_colors() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "validation.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("valid").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let rect = PageBox {
        x1: 10.0,
        y1: 10.0,
        x2: 60.0,
        y2: 50.0,
    };
    let id = doc.add_annotation(&AnnotationSpec::new(AnnotationType::Line, 1, rect))?;
    let nan_rect = PageBox {
        x1: f64::NAN,
        y1: 0.0,
        x2: 10.0,
        y2: 10.0,
    };
    assert!(
        doc.update_annotation(id, &AnnotationPatch::new().with_rect(nan_rect))
            .is_err()
    );
    let inf_rect = PageBox {
        x1: 0.0,
        y1: 0.0,
        x2: f64::INFINITY,
        y2: 10.0,
    };
    assert!(
        doc.update_annotation(id, &AnnotationPatch::new().with_rect(inf_rect))
            .is_err()
    );
    let mut bad_color = AnnotationPatch::new();
    bad_color.color = Some([f64::NAN, 0.0, 0.0]);
    assert!(doc.update_annotation(id, &bad_color).is_err());
    let mut bad_fill = AnnotationPatch::new();
    bad_fill.fill = Some([2.0, 0.0, 0.0]);
    assert!(doc.update_annotation(id, &bad_fill).is_err());
    let mut bad_endpoints = AnnotationPatch::new();
    bad_endpoints.line_endpoints = Some(((0.0, 0.0), (f64::INFINITY, 1.0)));
    assert!(doc.update_annotation(id, &bad_endpoints).is_err());
    assert!(
        doc.update_annotation(id, &AnnotationPatch::new().with_opacity(f64::NAN))
            .is_err()
    );
    Ok(())
}

#[test]
fn retarget_updates_markup_and_ink_geometry() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "retarget.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("target text").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let rect = PageBox {
        x1: 20.0,
        y1: 200.0,
        x2: 140.0,
        y2: 240.0,
    };
    let markup = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Highlight, 1, rect).with_text("target text"),
    )?;
    let ink = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Ink, 1, rect).with_strokes(vec![vec![
            (20.0, 200.0),
            (60.0, 220.0),
            (140.0, 240.0),
        ]]),
    )?;
    let moved = PageBox {
        x1: 40.0,
        y1: 260.0,
        x2: 280.0,
        y2: 300.0,
    };
    doc.retarget_annotation(markup, moved)?;
    doc.retarget_annotation(ink, moved)?;
    let output = dir.path().join("retarget-out.pdf");
    doc.save(&output)?;
    let reopened = Document::open(&output, None)?;
    let markup_record = reopened.annotation(markup)?.ok_or("markup lost")?;
    let ink_record = reopened.annotation(ink)?.ok_or("ink lost")?;
    assert_eq!(markup_record.rect, moved);
    assert_eq!(ink_record.rect, moved);
    assert_eq!(markup_record.quad_points.len(), 4);
    assert!(
        markup_record
            .quad_points
            .iter()
            .all(|(x, y)| *x >= 39.0 && *y >= 259.0)
    );
    assert_eq!(ink_record.ink_points.len(), 1);
    assert_eq!(ink_record.ink_points[0].len(), 3);
    assert!(
        ink_record
            .ink_points
            .iter()
            .flatten()
            .all(|(x, y)| *x >= moved.x1 - 0.01
                && *x <= moved.x2 + 0.01
                && *y >= moved.y1 - 0.01
                && *y <= moved.y2 + 0.01)
    );
    assert!(markup_record.has_appearance && ink_record.has_appearance);
    Ok(())
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one regression walks straight drags through move, save, and reopen"
)]
fn straight_freehand_strokes_retarget_without_nan() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "straight-ink.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let horizontal = vec![(20.0, 300.0), (60.0, 300.0), (110.0, 300.0)];
    let vertical = vec![(150.0, 100.0), (150.0, 180.0), (150.0, 260.0)];
    let horizontal_id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Ink, 1, rect()).with_strokes(vec![horizontal.clone()]),
    )?;
    let vertical_id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Ink, 1, rect()).with_strokes(vec![vertical]),
    )?;
    // A drag along one axis must still store a rectangle with positive
    // dimensions, or move/resize would divide by zero later.
    for id in [horizontal_id, vertical_id] {
        let record = doc.annotation(id)?.ok_or("ink missing")?;
        assert!(
            record.rect.width() > 0.0 && record.rect.height() > 0.0,
            "ink /Rect must have positive dimensions, got {:?}",
            record.rect
        );
        assert!(
            record.rect.width().is_finite() && record.rect.height().is_finite(),
            "ink /Rect must be finite"
        );
    }
    let horizontal_record = doc.annotation(horizontal_id)?.ok_or("ink missing")?;
    for (stored, sample) in horizontal_record.ink_points[0]
        .iter()
        .zip(horizontal.iter())
    {
        assert!((stored.0 - sample.0).abs() < 0.01 && (stored.1 - sample.1).abs() < 0.01);
    }

    let moved = PageBox {
        x1: 40.0,
        y1: 60.0,
        x2: 140.0,
        y2: 160.0,
    };
    doc.retarget_annotation(horizontal_id, moved)?;
    doc.retarget_annotation(vertical_id, moved)?;

    let horizontal_record = doc.annotation(horizontal_id)?.ok_or("ink missing")?;
    assert_eq!(horizontal_record.rect, moved);
    let ys: Vec<f64> = horizontal_record.ink_points[0]
        .iter()
        .map(|(_, y)| *y)
        .collect();
    let first_y = ys
        .first()
        .copied()
        .ok_or("horizontal stroke lost its points")?;
    assert!(
        ys.iter().all(|y| y.is_finite()),
        "horizontal y must stay finite"
    );
    assert!(
        ys.iter().all(|y| (y - first_y).abs() < 1.0e-6),
        "a horizontal stroke must stay collinear after a move"
    );
    assert!(
        horizontal_record
            .ink_points
            .iter()
            .flatten()
            .all(|(x, y)| *x >= moved.x1 - 0.01
                && *x <= moved.x2 + 0.01
                && *y >= moved.y1 - 0.01
                && *y <= moved.y2 + 0.01),
        "mapped points must land inside the target rectangle"
    );

    let vertical_record = doc.annotation(vertical_id)?.ok_or("ink missing")?;
    assert_eq!(vertical_record.rect, moved);
    let xs: Vec<f64> = vertical_record.ink_points[0]
        .iter()
        .map(|(x, _)| *x)
        .collect();
    let first_x = xs
        .first()
        .copied()
        .ok_or("vertical stroke lost its points")?;
    assert!(
        xs.iter().all(|x| x.is_finite()),
        "vertical x must stay finite"
    );
    assert!(
        xs.iter().all(|x| (x - first_x).abs() < 1.0e-6),
        "a vertical stroke must stay collinear after a move"
    );

    let output = dir.path().join("straight-ink-out.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("NaN"), "the saved file must not contain NaN");
    assert!(
        !text.contains("Infinity"),
        "the saved file must not contain infinity"
    );
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let mut ink_annotations = 0;
    for annot in raw_annotations(&bytes)? {
        if name_of(&annot, b"Subtype").as_deref() != Some("Ink") {
            continue;
        }
        ink_annotations += 1;
        let rect_values = array_of(&annot, b"Rect").ok_or("ink /Rect missing")?;
        assert_eq!(rect_values.len(), 4);
        let coords: Vec<f64> = rect_values
            .iter()
            .map(|value| number_of_value(&parsed, value))
            .collect();
        assert!(
            coords.iter().all(|value| value.is_finite()),
            "/Rect must be finite"
        );
        let width = coords[2] - coords[0];
        let height = coords[3] - coords[1];
        assert!(width > 0.0 && height > 0.0, "/Rect must stay positive");
        let ink_list = array_of(&annot, b"InkList").ok_or("missing /InkList")?;
        for stroke in ink_list {
            let items = stroke.as_array().map_err(|_| "stroke is not an array")?;
            assert!(!items.is_empty(), "stroke must keep its points");
            for value in items {
                assert!(
                    number_of_value(&parsed, value).is_finite(),
                    "InkList values must be finite"
                );
            }
        }
        let ap = normal_appearance(&parsed, &annot).ok_or("missing appearance")?;
        let content = String::from_utf8_lossy(&ap.content);
        assert!(!content.contains("NaN"), "appearance must stay finite");
    }
    assert_eq!(ink_annotations, 2, "both straight strokes must be saved");

    let reopened = Document::open(&output, None)?;
    for record in reopened.annotation_inventory(&AnnotationFilter::new())? {
        assert!(record.rect.width() > 0.0 && record.rect.height() > 0.0);
        assert!(
            record
                .ink_points
                .iter()
                .flatten()
                .all(|(x, y)| x.is_finite() && y.is_finite())
        );
    }
    let rendered = reopened.render_page_at_dpi(1, 72.0)?;
    assert!(
        !rendered.rgba8.is_empty() && rendered.width_px > 0 && rendered.height_px > 0,
        "the reopened document must still render"
    );
    Ok(())
}

#[test]
fn zero_length_line_endpoints_stay_finite_through_retarget() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "point-line.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;
    let line_id = doc.add_annotation(
        &AnnotationSpec::new(AnnotationType::Line, 1, rect())
            .with_line_endpoints((60.0, 210.0), (60.0, 210.0))
            .with_line_ends(LineEnding::None, LineEnding::OpenArrow),
    )?;
    let record = doc.annotation(line_id)?.ok_or("line missing")?;
    assert_eq!(record.line_endpoints.len(), 2);
    let moved = PageBox {
        x1: 40.0,
        y1: 60.0,
        x2: 140.0,
        y2: 160.0,
    };
    doc.retarget_annotation(line_id, moved)?;
    let record = doc.annotation(line_id)?.ok_or("line missing")?;
    assert_eq!(record.rect, moved);
    assert_eq!(record.line_endpoints.len(), 2);
    let ((start_x, start_y), (end_x, end_y)) = (record.line_endpoints[0], record.line_endpoints[1]);
    assert!(start_x.is_finite() && start_y.is_finite());
    assert!(end_x.is_finite() && end_y.is_finite());
    assert!(
        (start_x - end_x).abs() < 1.0e-6 && (start_y - end_y).abs() < 1.0e-6,
        "a zero-length line must stay zero-length"
    );
    assert!(
        start_x >= moved.x1 - 0.01
            && start_x <= moved.x2 + 0.01
            && start_y >= moved.y1 - 0.01
            && start_y <= moved.y2 + 0.01,
        "endpoints must land inside the target rectangle"
    );

    let output = dir.path().join("point-line-out.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("NaN"), "the saved file must not contain NaN");
    assert!(
        !text.contains("Infinity"),
        "the saved file must not contain infinity"
    );
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let annot = raw_annotations(&bytes)?
        .into_iter()
        .find(|dict| name_of(dict, b"Subtype").as_deref() == Some("Line"))
        .ok_or("line annotation missing")?;
    let endpoints = array_of(&annot, b"L").ok_or("missing /L")?;
    assert_eq!(endpoints.len(), 4);
    for value in endpoints {
        assert!(
            number_of_value(&parsed, value).is_finite(),
            "/L must stay finite"
        );
    }
    let ap = normal_appearance(&parsed, &annot).ok_or("missing appearance")?;
    let content = String::from_utf8_lossy(&ap.content);
    assert!(!content.contains("NaN"), "appearance must stay finite");
    let reopened = Document::open(&output, None)?;
    let record = reopened.annotation(line_id)?.ok_or("line lost on save")?;
    assert!(
        record
            .line_endpoints
            .iter()
            .all(|(x, y)| x.is_finite() && y.is_finite())
    );
    Ok(())
}

/// Rectangles that are still positive in `f64` but collapse once written as
/// PDF reals (32-bit floats) must be rejected by every write path, while a
/// rectangle that survives the conversion serialises with a positive extent.
// i18n-exempt: clippy allow reason, not UI copy.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one regression covers add, update, retarget, and the saved file"
)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::float_cmp,
    reason = "the test compares f64 geometry with the f32 PDF real it becomes"
)]
fn rectangles_collapsing_at_pdf_real_precision_are_rejected() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_in(
        dir.path(),
        "precision.pdf",
        &build_bytes(&DocSpec {
            pages: vec![PageSpec::new("precision text").sized(300.0, 400.0)],
            ..DocSpec::default()
        })?,
    )?;
    let mut doc = Document::open(&input, None)?;

    // `1.0` and the next representable `f64` are distinct but both serialise
    // as the PDF real `1.0`, so the box would become zero-width on disk.
    let collapsing = PageBox {
        x1: 1.0,
        y1: 100.0,
        x2: 1.0 + f64::EPSILON,
        y2: 140.0,
    };
    assert!(
        collapsing.width() > 0.0,
        "the fixture must still be positive in f64"
    );
    assert_eq!(
        collapsing.x1 as f32, collapsing.x2 as f32,
        "the fixture must collapse at f32 precision"
    );

    // `add_annotation` refuses the rectangle and writes no object at all.
    let error = doc
        .add_annotation(&AnnotationSpec::new(AnnotationType::Square, 1, collapsing))
        .err()
        .ok_or("a collapsing rectangle must be rejected by add_annotation")?;
    assert!(
        error.to_string().contains("PDF real precision"),
        "the rejection must name the precision problem: {error}"
    );

    let id = doc.add_annotation(&AnnotationSpec::new(AnnotationType::Square, 1, rect()))?;
    assert_eq!(doc.annotation_inventory(&AnnotationFilter::new())?.len(), 1);
    let before = doc.annotation(id)?.ok_or("square missing")?.rect;

    // `update_annotation` and `retarget_annotation` share the validation and
    // leave the stored rectangle untouched.
    assert!(
        doc.update_annotation(id, &AnnotationPatch::new().with_rect(collapsing))
            .is_err()
    );
    assert!(doc.retarget_annotation(id, collapsing).is_err());
    assert_eq!(doc.annotation(id)?.ok_or("square missing")?.rect, before);

    // A tiny width at large coordinates: still positive in `f64`, but far
    // below the `f32` spacing at that magnitude.
    let far = PageBox {
        x1: 1.0e6,
        y1: 100.0,
        x2: 1.0e6 + 1.0e-6,
        y2: 140.0,
    };
    assert!(far.width() > 0.0, "the far fixture must be positive in f64");
    assert!(doc.retarget_annotation(id, far).is_err());
    let huge = PageBox {
        x1: 1.0e12,
        y1: 100.0,
        x2: 1.0e12 + 0.001,
        y2: 140.0,
    };
    assert!(
        huge.width() > 0.0,
        "the huge fixture must be positive in f64"
    );
    assert!(doc.retarget_annotation(id, huge).is_err());

    // Half an `f32` ULP collapses onto `1.0`...
    let half_ulp = PageBox {
        x1: 1.0,
        y1: 100.0,
        x2: 1.0 + f64::from(f32::EPSILON) / 2.0,
        y2: 140.0,
    };
    assert!(half_ulp.width() > 0.0, "half an ULP is positive in f64");
    assert!(doc.retarget_annotation(id, half_ulp).is_err());
    // ...while one full ULP survives and is accepted.
    let full_ulp = PageBox {
        x1: 1.0,
        y1: 100.0,
        x2: 1.0 + f64::from(f32::EPSILON),
        y2: 140.0,
    };
    doc.retarget_annotation(id, full_ulp)?;

    let output = dir.path().join("precision-out.pdf");
    doc.save(&output)?;
    let bytes = std::fs::read(&output)?;
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("NaN"), "no NaN may reach the file");
    assert!(!text.contains("Infinity"), "no infinity may reach the file");

    // The saved file holds exactly one annotation and its raw `/Rect` keeps a
    // positive extent, so a reopened reader never sees a degenerate box.
    let parsed = lopdf::Document::load_mem(&bytes)?;
    let annots = raw_annotations(&bytes)?;
    assert_eq!(
        annots.len(),
        1,
        "rejected adds must not leave objects behind"
    );
    let square = find_annot(&annots, "Square").ok_or("square missing after save")?;
    let stored = array_of(square, b"Rect").ok_or("no /Rect")?;
    let values: Vec<f64> = stored
        .iter()
        .map(|value| number_of_value(&parsed, value))
        .collect();
    assert_eq!(values.len(), 4);
    assert!(
        values.iter().all(|value| value.is_finite()),
        "non-finite /Rect value: {values:?}"
    );
    assert!(
        values[2] > values[0] && values[3] > values[1],
        "the serialised /Rect must keep a positive extent: {values:?}"
    );

    let reopened = Document::open(&output, None)?;
    let record = reopened.annotation(id)?.ok_or("square lost on save")?;
    assert!(
        record.rect.width() > 0.0 && record.rect.height() > 0.0,
        "reopened rectangle must stay positive: {:?}",
        record.rect
    );
    assert_eq!(
        reopened
            .annotation_inventory(&AnnotationFilter::new())?
            .len(),
        1
    );
    Ok(())
}
