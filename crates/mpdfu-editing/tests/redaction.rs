//! Deep-scan redaction tests with generated sentinel fixtures.
//!
//! Every fixture is built locally with `lopdf`. A unique sentinel string is
//! planted inside the targeted rectangle (body text), in hidden structures
//! (OCG name, annotation contents, image stream, attachment, Info key, XMP
//! metadata, and an orphaned object standing in for a previous-revision
//! remnant), plus on a second page that must stay untouched. After
//! redaction the output is scanned as raw bytes, as parsed objects, as
//! decompressed streams, and as extracted literal text; the targeted
//! sentinel must be absent from every view.

use std::fmt::Write as _;

use lopdf::{Dictionary, Document as LopdfDocument, Object, Stream};
use mpdfu_editing::{NoopRedactObserver, RedactJob, execute_redact};
use mpdfu_engine::{
    Document, PdfEngine, RedactionRect, RedactionSpec, redact_document as engine_redact,
};
use mpdfu_runtime::OperationContext;
use mpdfu_runtime::atomic_io::{FaultPlan, FaultPoint};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Text on page 1 outside the redaction rectangle: must stay searchable.
const VISIBLE_OUTSIDE: &str = "VISIBLE-OUTSIDE-KEEP-91";

fn dict(entries: &[(&str, Object)]) -> Dictionary {
    let mut result = Dictionary::new();
    for (key, value) in entries {
        result.set(*key, value.clone());
    }
    result
}

fn name(text: &str) -> Object {
    Object::Name(text.as_bytes().to_vec())
}

fn string(text: &str) -> Object {
    Object::string_literal(text)
}

fn array(items: Vec<Object>) -> Object {
    Object::Array(items)
}

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
}

/// Build a two-page PDF where page 1 holds every hidden sentinel and
/// page 2 is a plain, untouched page carrying the `outside` token.
#[allow(
    clippy::too_many_lines,
    reason = "linear PDF object graph assembly; each object has distinct fields"
)]
fn build_fixture(inside: &str, outside: &str) -> TestResult<Vec<u8>> {
    let mut doc = LopdfDocument::with_version("1.7");
    let font_id = doc.add_object(dict(&[
        ("Type", name("Font")),
        ("Subtype", name("Type1")),
        ("BaseFont", name("Courier")),
    ]));

    // Image stream on page 1 whose *uncompressed bytes* contain the token.
    let mut image_bytes = vec![255_u8; 2 * 2 * 3];
    for (index, byte) in image_bytes.iter_mut().enumerate() {
        *byte = inside.as_bytes()[index % inside.len()];
    }
    let image_id = doc.add_object(Object::Stream(Stream::new(
        dict(&[
            ("Type", name("XObject")),
            ("Subtype", name("Image")),
            ("Width", Object::Integer(2)),
            ("Height", Object::Integer(2)),
            ("ColorSpace", name("DeviceRGB")),
            ("BitsPerComponent", Object::Integer(8)),
        ]),
        image_bytes,
    )));

    // Hidden optional-content group whose name carries the token.
    let ocg_id = doc.add_object(dict(&[("Type", name("OCG")), ("Name", string(inside))]));
    let ocproperties_id = doc.add_object(dict(&[
        ("OCGs", array(vec![Object::Reference(ocg_id)])),
        (
            "D",
            Object::Dictionary(dict(&[("Hidden", array(vec![Object::Reference(ocg_id)]))])),
        ),
    ]));

    let mut page1_ops = format!("BT /F1 18 Tf 100 700 Td ({}) Tj ET\n", escaped(inside));
    page1_ops.push_str("/OC /Rm0 BDC\n");
    let _ = writeln!(
        page1_ops,
        "BT /F1 12 Tf 100 650 Td ({}) Tj ET",
        escaped(inside)
    );
    page1_ops.push_str("EMC\n");
    let _ = writeln!(
        page1_ops,
        "BT /F1 14 Tf 100 300 Td ({VISIBLE_OUTSIDE}) Tj ET"
    );
    page1_ops.push_str("q 100 0 0 100 100 100 cm /Im1 Do Q\n");
    let page1_content = doc.add_object(Object::Stream(Stream::new(
        Dictionary::new(),
        page1_ops.into_bytes(),
    )));
    let annots_id = doc.add_object(dict(&[
        ("Type", name("Annot")),
        ("Subtype", name("Text")),
        (
            "Rect",
            array(vec![
                Object::Integer(120),
                Object::Integer(600),
                Object::Integer(160),
                Object::Integer(640),
            ]),
        ),
        ("Contents", string(inside)),
    ]));
    let page2_content = doc.add_object(Object::Stream(Stream::new(
        Dictionary::new(),
        format!("BT /F1 18 Tf 100 700 Td ({}) Tj ET\n", escaped(outside)).into_bytes(),
    )));

    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    let resources_id = doc.add_object(dict(&[
        (
            "Font",
            Object::Dictionary(dict(&[("F1", Object::Reference(font_id))])),
        ),
        (
            "XObject",
            Object::Dictionary(dict(&[("Im1", Object::Reference(image_id))])),
        ),
        (
            "Properties",
            Object::Dictionary(dict(&[("Rm0", Object::Reference(ocg_id))])),
        ),
    ]));
    // The untouched page has its own resource dictionary: the token-bearing
    // image and hidden layer belong only to the redacted page.
    let plain_resources_id = doc.add_object(dict(&[(
        "Font",
        Object::Dictionary(dict(&[("F1", Object::Reference(font_id))])),
    )]));
    let mut page_ids = Vec::new();
    for (content_id, with_annot) in [(page1_content, true), (page2_content, false)] {
        let page_resources = if with_annot {
            resources_id
        } else {
            plain_resources_id
        };
        let one_page_id = doc.new_object_id();
        doc.objects.insert(one_page_id, Object::Null);
        let mut entries = vec![
            ("Type", name("Page")),
            ("Parent", Object::Reference(pages_id)),
            ("Contents", Object::Reference(content_id)),
            ("Resources", Object::Reference(page_resources)),
            (
                "MediaBox",
                array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(612),
                    Object::Integer(792),
                ]),
            ),
        ];
        if with_annot {
            entries.push(("Annots", array(vec![Object::Reference(annots_id)])));
        }
        doc.objects
            .insert(one_page_id, Object::Dictionary(dict(&entries)));
        page_ids.push(one_page_id);
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name("Pages")),
            (
                "Kids",
                array(page_ids.iter().map(|id| Object::Reference(*id)).collect()),
            ),
            ("Count", Object::Integer(2)),
        ])),
    );

    // XMP metadata with the token, attached to the catalog.
    let xmp_id = doc.add_object(Object::Stream(Stream::new(
        dict(&[("Type", name("Metadata")), ("Subtype", name("XML"))]),
        format!("<x:xmpmeta><r:li>{inside}</r:li></x:xmpmeta>").into_bytes(),
    )));
    // Attachment payload with the token.
    let attachment_stream = doc.add_object(Object::Stream(Stream::new(
        dict(&[(
            "Params",
            Object::Dictionary(dict(&[("Size", Object::Integer(24))])),
        )]),
        format!("attachment payload {inside}").into_bytes(),
    )));
    let filespec = doc.add_object(dict(&[
        ("Type", name("Filespec")),
        ("F", string("secret.txt")),
        (
            "EF",
            Object::Dictionary(dict(&[("F", Object::Reference(attachment_stream))])),
        ),
    ]));
    let names = doc.add_object(dict(&[(
        "EmbeddedFiles",
        Object::Dictionary(dict(&[(
            "Names",
            array(vec![string("secret.txt"), Object::Reference(filespec)]),
        )])),
    )]));
    // Orphaned object: stands in for a remnant of a previous incremental
    // revision. Fresh serialisation must discard it.
    let _orphan = doc.add_object(dict(&[("PreviousRevision", string(inside))]));

    let catalog_id = doc.add_object(dict(&[
        ("Type", name("Catalog")),
        ("Pages", Object::Reference(pages_id)),
        ("Metadata", Object::Reference(xmp_id)),
        ("Names", Object::Reference(names)),
        ("OCProperties", Object::Reference(ocproperties_id)),
    ]));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    let info_id = doc.add_object(dict(&[
        ("Title", string("Fixture")),
        ("CustomSecret", string(inside)),
    ]));
    doc.trailer.set("Info", Object::Reference(info_id));

    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

/// Observer that always cancels, for cancellation tests.
struct Cancelling;

impl mpdfu_editing::RedactObserver for Cancelling {
    fn progress(&mut self, _done: u32, _total: u32) {}

    fn is_cancelled(&self) -> bool {
        true
    }
}

fn count_needle(haystack: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

fn object_occurrences(object: &Object, needle: &[u8]) -> usize {
    match object {
        Object::String(bytes, _) | Object::Name(bytes) => count_needle(bytes, needle),
        Object::Array(items) => items
            .iter()
            .map(|item| object_occurrences(item, needle))
            .sum(),
        Object::Dictionary(dict) => dict
            .iter()
            .map(|(_, value)| object_occurrences(value, needle))
            .sum(),
        Object::Stream(stream) => {
            let mut count = stream
                .dict
                .iter()
                .map(|(_, value)| object_occurrences(value, needle))
                .sum::<usize>();
            let plain = stream
                .get_plain_content()
                .unwrap_or_else(|_| stream.content.clone());
            count += count_needle(&plain, needle);
            count
        }
        _ => 0,
    }
}

fn scan_output(bytes: &[u8], inside: &str, outside: &str) -> TestResult<(usize, usize, usize)> {
    let doc = LopdfDocument::load_mem(bytes)?;
    let raw = count_needle(bytes, inside.as_bytes());
    let objects: usize = doc
        .objects
        .values()
        .map(|object| object_occurrences(object, inside.as_bytes()))
        .sum();
    let trailer: usize = doc
        .trailer
        .iter()
        .map(|(_, value)| object_occurrences(value, inside.as_bytes()))
        .sum();
    let outside_raw = count_needle(bytes, outside.as_bytes());
    Ok((raw + objects + trailer, objects + trailer, outside_raw))
}

fn page_content_bytes(bytes: &[u8], page_number: u32) -> TestResult<Vec<u8>> {
    let doc = LopdfDocument::load_mem(bytes)?;
    let page_id = doc
        .get_pages()
        .get(&page_number)
        .copied()
        .ok_or("page out of range")?;
    let page = doc
        .objects
        .get(&page_id)
        .and_then(|object| object.as_dict().ok())
        .ok_or("page dictionary missing")?;
    let ids: Vec<lopdf::ObjectId> = match page.get(b"Contents")? {
        Object::Reference(id) => vec![*id],
        Object::Array(items) => items
            .iter()
            .filter_map(|item| item.as_reference().ok())
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for id in ids {
        if let Some(stream) = doc
            .objects
            .get(&id)
            .and_then(|object| object.as_stream().ok())
        {
            out.extend_from_slice(
                &stream
                    .get_plain_content()
                    .unwrap_or_else(|_| stream.content.clone()),
            );
        }
    }
    Ok(out)
}

fn redact_bytes(bytes: &[u8], rect: RedactionRect) -> TestResult<Vec<u8>> {
    let mut doc = Document::open_from_bytes(bytes, None)?;
    let summary = engine_redact(&mut doc, &RedactionSpec::new(vec![rect]))?;
    assert_eq!(summary.pages_redacted, vec![1]);
    doc.to_bytes().map_err(Into::into)
}

#[test]
fn deep_scan_finds_zero_targeted_sentinels_in_every_structure() -> TestResult<()> {
    let inside = "SENTINEL-INSIDE-7F3A9C2E";
    let outside = "SENTINEL-OUTSIDE-KEEP-4B1D";
    let fixture = build_fixture(inside, outside)?;
    let (before_raw, _, _) = scan_output(&fixture, inside, outside)?;
    assert!(before_raw > 0, "the fixture must contain the sentinel");

    let output = redact_bytes(&fixture, RedactionRect::new(1, 80.0, 660.0, 460.0, 100.0)?)?;
    let (total, parsed, outside_count) = scan_output(&output, inside, outside)?;
    assert_eq!(
        total, 0,
        "sentinel leaked in raw/objects/streams (parsed {parsed})"
    );
    assert_eq!(
        parsed, 0,
        "sentinel leaked in parsed objects or decompressed streams"
    );
    assert!(
        outside_count > 0,
        "the unredacted page must keep its own text"
    );
    let page1 = page_content_bytes(&output, 1)?;
    assert!(
        count_needle(&page1, VISIBLE_OUTSIDE.as_bytes()) > 0,
        "text outside the rectangle on the redacted page must stay searchable"
    );
    assert!(
        count_needle(&page1, b"Tj") > 0,
        "the redacted page must retain real text-showing operators"
    );
    assert_eq!(
        count_needle(&page1, inside.as_bytes()),
        0,
        "targeted content must not reappear in the text layer"
    );
    Ok(())
}

#[test]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel coordinates are clamped to the rendered page and are non-negative"
)]
fn redaction_reopens_with_valid_geometry_and_opaque_boxes() -> TestResult<()> {
    let inside = "SENTINEL-VISUAL-9A2C";
    let outside = "SENTINEL-KEEP-1D4E";
    let fixture = build_fixture(inside, outside)?;
    let mut doc = Document::open_from_bytes(&fixture, None)?;
    assert_eq!(doc.page_count(), 2);
    let rect = RedactionRect::new(1, 80.0, 660.0, 460.0, 100.0)?;
    let summary = engine_redact(&mut doc, &RedactionSpec::new(vec![rect]))?;
    assert!(summary.annotations_removed >= 1);
    assert!(summary.attachments_removed >= 1);
    assert!(summary.metadata_entries_removed >= 1);
    assert_eq!(doc.page_count(), 2);
    let info_before = doc.inspect();
    assert_eq!(info_before.page_count, 2);
    let width = info_before.pages[0].width_points;
    let height = info_before.pages[0].height_points;

    let rendered = doc.render_page_at_dpi(1, 150.0)?;
    let scale_x = f64::from(rendered.width_px) / width;
    let scale_y = f64::from(rendered.height_px) / height;
    let x = ((100.0 * scale_x).round().max(0.0)) as usize;
    let y = (((height - 720.0) * scale_y).round().max(0.0)) as usize;
    let index = (y * rendered.width_px as usize + x) * 4;
    assert_eq!(
        &rendered.rgba8[index..index + 3],
        &[0, 0, 0],
        "redaction area must be opaque black"
    );

    // A text extraction proxy: the literal token is gone from page 1's
    // content stream, while the untouched page keeps its literal text.
    let bytes = doc.to_bytes()?;
    let reparsed = LopdfDocument::load_mem(&bytes)?;
    let mut page_text = Vec::new();
    for object in reparsed.objects.values() {
        if let Ok(stream) = object.as_stream() {
            let plain = stream
                .get_plain_content()
                .unwrap_or_else(|_| stream.content.clone());
            page_text.extend_from_slice(&plain);
        }
    }
    assert_eq!(count_needle(&page_text, inside.as_bytes()), 0);
    assert!(count_needle(&page_text, outside.as_bytes()) > 0);
    Ok(())
}

#[test]
fn whiteout_hook_uses_the_same_pipeline() -> TestResult<()> {
    let inside = "SENTINEL-WHITEOUT-33C1";
    let outside = "SENTINEL-KEEP-77A2";
    let fixture = build_fixture(inside, outside)?;
    let mut doc = Document::open_from_bytes(&fixture, None)?;
    let summary = mpdfu_engine::apply_permanent_whiteout(
        &mut doc,
        1,
        mpdfu_engine::PageBox {
            x1: 80.0,
            y1: 660.0,
            x2: 540.0,
            y2: 760.0,
        },
    )?;
    assert_eq!(summary.pages_redacted, vec![1]);
    let bytes = doc.to_bytes()?;
    let (total, _, _) = scan_output(&bytes, inside, outside)?;
    assert_eq!(total, 0);
    Ok(())
}

#[test]
fn job_layers_enforce_confirmation_cancellation_and_output_safety() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let inside = "SENTINEL-JOB-5E6B";
    let outside = "SENTINEL-KEEP-8F02";
    let fixture = build_fixture(inside, outside)?;
    let input = dir.path().join("contract.pdf");
    std::fs::write(&input, &fixture)?;
    let before = std::fs::read(&input)?;
    let rect = RedactionRect::new(1, 80.0, 660.0, 460.0, 100.0)?;
    let mut job = RedactJob::new(input.clone(), vec![rect]);
    let context = OperationContext::new();
    assert!(
        job.validate(&context).is_err(),
        "missing confirmation must be refused"
    );
    job.confirmed = true;
    job.validate(&context)?;

    let outcome = execute_redact(&job, &context, &mut Cancelling);
    assert!(outcome.is_err());
    assert_eq!(outcome.err().map(|err| err.exit_code()), Some(8));
    assert_eq!(
        std::fs::read(&input)?,
        before,
        "cancelled run must not touch input"
    );
    assert!(!dir.path().join("contract-redact.pdf").exists());
    assert_eq!(
        std::fs::read_dir(dir.path())?
            .filter_map(Result::ok)
            .count(),
        1,
        "no temp or partial output may remain"
    );

    let result = execute_redact(&job, &context, &mut NoopRedactObserver)?;
    assert!(!result.planned);
    let written = std::fs::read(&result.output)?;
    let (total, _, _) = scan_output(&written, inside, outside)?;
    assert_eq!(total, 0);
    assert_eq!(std::fs::read(&input)?, before);

    let mut dry = context.clone();
    dry.dry_run = true;
    job.confirmed = false;
    job.output = Some(dir.path().join("planned.pdf"));
    let planned = execute_redact(&job, &dry, &mut NoopRedactObserver)?;
    assert!(planned.planned);
    assert_eq!(
        std::fs::read_dir(dir.path())?
            .filter_map(Result::ok)
            .count(),
        2,
        "dry run must not create an additional file"
    );
    Ok(())
}

#[test]
fn invalid_rectangles_are_rejected_before_writing() -> TestResult<()> {
    let engine = PdfEngine::new();
    let dir = tempfile::tempdir()?;
    let inside = "SENTINEL-INVALID-91AA";
    let outside = "SENTINEL-KEEP-0C3B";
    let fixture = build_fixture(inside, outside)?;
    let path = dir.path().join("invalid.pdf");
    std::fs::write(&path, &fixture)?;
    let document = engine.open(&path, None)?;
    let bad: Vec<RedactionRect> = [
        RedactionRect::new(0, 1.0, 1.0, 2.0, 2.0),
        RedactionRect::new(1, 1.0, 1.0, 0.0, 2.0),
        RedactionRect::new(1, 600.0, 700.0, 100.0, 100.0),
        RedactionRect::new(3, 1.0, 1.0, 2.0, 2.0),
    ]
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(bad.len(), 2);
    let spec = RedactionSpec::new(bad);
    assert!(spec.validate(&document).is_err());
    assert!(RedactionSpec::new(Vec::new()).validate(&document).is_err());
    assert!(
        RedactionSpec::new(vec![RedactionRect::new(1, 1.0, 1.0, 2.0, 2.0)?])
            .with_dpi(5.0)
            .validate(&document)
            .is_err()
    );
    Ok(())
}

#[test]
fn scanner_finds_sentinels_in_the_parsed_stream_view() -> TestResult<()> {
    // Guards against a tautological scanner: the fixture carries sentinels
    // in ordinary page text, which must be found in decompressed streams.
    let inside = "SENTINEL-SCANNER-6B7C";
    let outside = "SENTINEL-KEEP-2D8F";
    let fixture = build_fixture(inside, outside)?;
    let (raw, parsed, _) = scan_output(&fixture, inside, outside)?;
    assert!(raw > 0, "raw fixture scan must see the sentinel");
    assert!(parsed > 0, "parsed stream scan must see the sentinel");
    Ok(())
}

/// One-page fixture with an explicit rotation and non-zero `CropBox` origin.
fn rotated_fixture(rotation: i32, inside: &str, outside: &str) -> TestResult<Vec<u8>> {
    let mut doc = LopdfDocument::with_version("1.7");
    let font_id = doc.add_object(dict(&[
        ("Type", name("Font")),
        ("Subtype", name("Type1")),
        ("BaseFont", name("Courier")),
    ]));
    let ops = format!(
        "1 0 0 rg 140 140 260 30 re f\n0 g\nBT /F1 18 Tf 150 150 Td ({}) Tj ET\nBT /F1 18 Tf 150 250 Td ({}) Tj ET\n",
        escaped(inside),
        escaped(outside)
    );
    let content_id = doc.add_object(Object::Stream(Stream::new(
        Dictionary::new(),
        ops.into_bytes(),
    )));
    let resources_id = doc.add_object(dict(&[(
        "Font",
        Object::Dictionary(dict(&[("F1", Object::Reference(font_id))])),
    )]));
    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    let one_page_id = doc.new_object_id();
    doc.objects.insert(one_page_id, Object::Null);
    doc.objects.insert(
        one_page_id,
        Object::Dictionary(dict(&[
            ("Type", name("Page")),
            ("Parent", Object::Reference(pages_id)),
            (
                "MediaBox",
                array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(500),
                    Object::Integer(500),
                ]),
            ),
            (
                "CropBox",
                array(vec![
                    Object::Integer(100),
                    Object::Integer(100),
                    Object::Integer(400),
                    Object::Integer(400),
                ]),
            ),
            ("Rotate", Object::Integer(i64::from(rotation))),
            ("Contents", Object::Reference(content_id)),
            ("Resources", Object::Reference(resources_id)),
        ])),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name("Pages")),
            ("Kids", array(vec![Object::Reference(one_page_id)])),
            ("Count", Object::Integer(1)),
        ])),
    );
    let catalog_id = doc.add_object(dict(&[
        ("Type", name("Catalog")),
        ("Pages", Object::Reference(pages_id)),
    ]));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

#[test]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel coordinates are clamped to the rendered page"
)]
fn absolute_rect_and_all_rotations_land_the_box_without_displacement() -> TestResult<()> {
    for rotation in [0, 90, 180, 270] {
        let inside = format!("ROT-{rotation}-INSIDE-X");
        let outside = format!("ROT-{rotation}-OUTSIDE-KEEP");
        let fixture = rotated_fixture(rotation, &inside, &outside)?;
        // Absolute user-space rectangle: valid despite a non-zero CropBox.
        let rect = RedactionRect::new(1, 140.0, 140.0, 260.0, 30.0)?;
        let output = redact_bytes(&fixture, rect)?;
        let content = page_content_bytes(&output, 1)?;
        assert_eq!(
            count_needle(&content, inside.as_bytes()),
            0,
            "rot {rotation}"
        );
        assert!(
            count_needle(&content, outside.as_bytes()) > 0,
            "rot {rotation} must keep outside text searchable"
        );

        let document = Document::open_from_bytes(&output, None)?;
        assert_eq!(document.page_count(), 1);
        let info = document.inspect();
        assert_eq!(info.pages[0].rotation_degrees, rotation);
        let rendered = document.render_page_at_dpi(1, 150.0)?;
        // Independent expected display coordinates for the rect centre
        // (270,155) in absolute user space, crop-local (170,55).
        let (dx, dy) = match rotation {
            90 => (55.0, 300.0 - 170.0),
            180 => (300.0 - 170.0, 300.0 - 55.0),
            270 => (300.0 - 55.0, 170.0),
            _ => (170.0, 55.0),
        };
        let px = (dx * f64::from(rendered.width_px) / 300.0) as usize;
        let py = ((300.0 - dy) * f64::from(rendered.height_px) / 300.0) as usize;
        let index = (py * rendered.width_px as usize + px) * 4;
        assert_eq!(
            &rendered.rgba8[index..index + 3],
            &[0, 0, 0],
            "rot {rotation}: black box landed at the wrong displayed location"
        );
    }
    Ok(())
}

#[test]
fn forced_write_failure_leaves_no_output_or_temp() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("fault.pdf");
    std::fs::write(&input, build_fixture("FAULT-INSIDE", "FAULT-KEEP")?)?;
    let before = std::fs::read(&input)?;
    for fault in [
        FaultPoint::PermissionDenied,
        FaultPoint::DiskFull,
        FaultPoint::FailBeforePersist,
        FaultPoint::RenameFailure,
    ] {
        let mut job = RedactJob::new(
            input.clone(),
            vec![RedactionRect::new(1, 80.0, 660.0, 460.0, 100.0)?],
        );
        job.confirmed = true;
        job.output = Some(dir.path().join("fault-redact.pdf"));
        job.faults = FaultPlan::with(fault);
        let outcome = execute_redact(&job, &OperationContext::new(), &mut NoopRedactObserver);
        assert!(outcome.is_err(), "fault {fault:?} must fail the write");
        assert!(!dir.path().join("fault-redact.pdf").exists());
        assert_eq!(
            std::fs::read_dir(dir.path())?
                .filter_map(Result::ok)
                .count(),
            1
        );
        assert_eq!(std::fs::read(&input)?, before);
    }
    Ok(())
}

#[test]
fn rect_outside_media_box_is_rejected() -> TestResult<()> {
    let fixture = rotated_fixture(0, "A-INSIDE", "B-OUTSIDE")?;
    let document = Document::open_from_bytes(&fixture, None)?;
    assert!(
        RedactionSpec::new(vec![RedactionRect::new(1, 10.0, 10.0, 600.0, 600.0)?])
            .validate(&document)
            .is_err(),
        "rectangles beyond the MediaBox must be rejected"
    );
    assert!(
        RedactionSpec::new(vec![RedactionRect::new(1, 140.0, 140.0, 260.0, 30.0)?])
            .validate(&document)
            .is_ok()
    );
    Ok(())
}
