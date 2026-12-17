//! Compression acceptance tests on generated image-bearing PDFs.
//!
//! Fixtures are built locally: a large, noisy JPEG image `XObject` plus real
//! text and an outline. Ground truth comes from the fixture geometry and
//! from the bytes actually written; size deltas are never fabricated.

#[path = "support/mod.rs"]
mod support;

use std::path::PathBuf;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbImage};
use lopdf::{Dictionary, Document as LopdfDocument, Object, ObjectId, Stream};
use mpdfu_editing::{CompressJob, CompressObserver, NoopCompressObserver, execute_compress};
use mpdfu_engine::{
    CompressionProfile, Document, PdfEngine, compress_document, compression_quality_score,
};
use mpdfu_runtime::OperationContext;
use mpdfu_runtime::atomic_io::{FaultPlan, FaultPoint};
use support::{DocSpec, encrypt_bytes};

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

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

fn noisy_jpeg(size: u32) -> TestResult<Vec<u8>> {
    let mut image = RgbImage::new(size, size);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let value = ((x.wrapping_mul(31) ^ y.wrapping_mul(17)) % 251) as u8;
        *pixel = image::Rgb([value, value.wrapping_mul(3), 255 - value]);
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 96).encode_image(&DynamicImage::ImageRgb8(image))?;
    Ok(jpeg)
}

/// Two pages: page 1 has a large image and body text, page 2 is text only.
#[allow(
    clippy::too_many_lines,
    reason = "linear PDF object graph assembly; each object has distinct fields"
)]
fn build_fixture(with_image: bool) -> TestResult<Vec<u8>> {
    let mut doc = LopdfDocument::with_version("1.7");
    let font_id = doc.add_object(dict(&[
        ("Type", name("Font")),
        ("Subtype", name("Type1")),
        ("BaseFont", name("Courier")),
    ]));
    let mut resources = vec![(
        "Font",
        Object::Dictionary(dict(&[("F1", Object::Reference(font_id))])),
    )];
    if with_image {
        let jpeg = noisy_jpeg(1600)?;
        let image_id = doc.add_object(Object::Stream(Stream::new(
            dict(&[
                ("Type", name("XObject")),
                ("Subtype", name("Image")),
                ("Width", Object::Integer(1600)),
                ("Height", Object::Integer(1600)),
                ("ColorSpace", name("DeviceRGB")),
                ("BitsPerComponent", Object::Integer(8)),
                ("Filter", name("DCTDecode")),
            ]),
            jpeg,
        )));
        resources.push((
            "XObject",
            Object::Dictionary(dict(&[("Im1", Object::Reference(image_id))])),
        ));
    }
    let resources_id = doc.add_object(dict(&resources));
    let mut page_ids = Vec::new();
    for (index, image_op) in [
        ("BODY TEXT ALPHA 12345", with_image),
        ("BODY TEXT BETA 67890", false),
    ] {
        let mut ops = format!("BT /F1 18 Tf 72 700 Td ({index}) Tj ET\n");
        if image_op {
            ops.push_str("q 400 0 0 400 100 200 cm /Im1 Do Q\n");
        }
        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            ops.into_bytes(),
        )));
        let page_id = doc.new_object_id();
        doc.objects.insert(page_id, Object::Null);
        doc.objects.insert(
            page_id,
            Object::Dictionary(dict(&[
                ("Type", name("Page")),
                ("Parent", Object::Reference(resources_id)),
                ("Contents", Object::Reference(content_id)),
                ("Resources", Object::Reference(resources_id)),
                (
                    "MediaBox",
                    Object::Array(vec![
                        Object::Integer(0),
                        Object::Integer(0),
                        Object::Integer(612),
                        Object::Integer(792),
                    ]),
                ),
            ])),
        );
        page_ids.push(page_id);
    }
    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name("Pages")),
            (
                "Kids",
                Object::Array(page_ids.iter().map(|id| Object::Reference(*id)).collect()),
            ),
            ("Count", Object::Integer(2)),
            ("Resources", Object::Reference(resources_id)),
            (
                "MediaBox",
                Object::Array(vec![
                    Object::Integer(0),
                    Object::Integer(0),
                    Object::Integer(612),
                    Object::Integer(792),
                ]),
            ),
        ])),
    );
    // The page's Parent must be the pages node, not the resources dictionary.
    for page_id in &page_ids {
        if let Some(Object::Dictionary(page)) = doc.objects.get_mut(page_id) {
            page.set(b"Parent", Object::Reference(pages_id));
        }
    }
    let outline_root = doc.add_object(dict(&[
        ("Type", name("Outlines")),
        ("Count", Object::Integer(1)),
    ]));
    let outline_item = doc.add_object(dict(&[
        ("Title", lopdf::Object::string_literal("Chapter One")),
        ("Parent", Object::Reference(outline_root)),
        (
            "Dest",
            Object::Array(vec![Object::Reference(page_ids[0]), name("Fit")]),
        ),
    ]));
    if let Some(Object::Dictionary(root)) = doc.objects.get_mut(&outline_root) {
        root.set(b"First", Object::Reference(outline_item));
        root.set(b"Last", Object::Reference(outline_item));
    }
    let catalog_id = doc.add_object(dict(&[
        ("Type", name("Catalog")),
        ("Pages", Object::Reference(pages_id)),
        ("Outlines", Object::Reference(outline_root)),
    ]));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

fn compressed_bytes(source: &[u8], profile: CompressionProfile) -> TestResult<(Vec<u8>, usize)> {
    let mut doc = Document::open_from_bytes(source, None)?;
    let summary = compress_document(&mut doc, &profile)?;
    Ok((doc.to_bytes()?, summary.objects_removed))
}

fn contains_text(bytes: &[u8], needle: &str) -> TestResult<bool> {
    let doc = LopdfDocument::load_mem(bytes)?;
    for object in doc.objects.values() {
        if let Ok(stream) = object.as_stream() {
            let plain = stream
                .get_plain_content()
                .unwrap_or_else(|_| stream.content.clone());
            if plain
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[test]
fn profiles_reduce_image_size_and_preserve_text_and_outlines() -> TestResult<()> {
    let source = build_fixture(true)?;
    let source_len = source.len();
    for profile in [
        CompressionProfile::Screen,
        CompressionProfile::Ebook,
        CompressionProfile::Printer,
        CompressionProfile::custom(200, 70)?,
    ] {
        let (output, _) = compressed_bytes(&source, profile)?;
        if profile.is_lossless() {
            assert!(
                output.len() <= source_len + 4096,
                "printer must be near-lossless in size: {} -> {}",
                source_len,
                output.len()
            );
        } else {
            assert!(
                output.len() < source_len,
                "{profile:?} did not reduce size: {} -> {}",
                source_len,
                output.len()
            );
        }
        assert!(contains_text(&output, "BODY TEXT ALPHA")?);
        assert!(contains_text(&output, "BODY TEXT BETA")?);
        assert!(output.windows(11).any(|window| window == b"Chapter One"));
        let reopened = Document::open_from_bytes(&output, None)?;
        assert_eq!(reopened.page_count(), 2);
        assert!(!reopened.inspect().outlines.is_empty());
    }
    Ok(())
}

#[test]
fn ebook_text_page_quality_meets_the_four_of_five_rubric() -> TestResult<()> {
    let source = build_fixture(true)?;
    let before = Document::open_from_bytes(&source, None)?;
    let original = before.render_page_at_dpi(1, 150.0)?;
    let (output, _) = compressed_bytes(&source, CompressionProfile::Ebook)?;
    let after = Document::open_from_bytes(&output, None)?;
    let candidate = after.render_page_at_dpi(1, 150.0)?;
    let score = compression_quality_score(&original, &candidate);
    assert!(
        score >= 4.0,
        "ebook quality score {score} is below the 4/5 threshold"
    );
    Ok(())
}

#[test]
fn vector_only_documents_report_an_honest_delta() -> TestResult<()> {
    let source = build_fixture(false)?;
    let (output, _) = compressed_bytes(&source, CompressionProfile::Screen)?;
    let doc = LopdfDocument::load_mem(&source)?;
    let image_count = doc
        .objects
        .values()
        .filter(|object| {
            object
                .as_stream()
                .ok()
                .and_then(|stream| stream.dict.get(b"Subtype").ok())
                .and_then(|subtype| subtype.as_name().ok())
                == Some(b"Image".as_slice())
        })
        .count();
    assert_eq!(image_count, 0);
    assert!(
        output.len() <= source.len() + 512,
        "vector-only delta must be honest, not fabricated"
    );
    assert!(contains_text(&output, "BODY TEXT ALPHA")?);
    Ok(())
}

struct Cancelling;

impl CompressObserver for Cancelling {
    fn progress(&mut self, _done: u32, _total: u32) {}

    fn is_cancelled(&self) -> bool {
        true
    }
}

#[test]
#[allow(
    clippy::cast_precision_loss,
    reason = "byte counts far below 2^53 convert exactly to f64"
)]
fn job_safety_cancellation_dry_run_and_determinism() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("source.pdf");
    let source = build_fixture(true)?;
    std::fs::write(&input, &source)?;
    let mut job = CompressJob::new(input.clone(), CompressionProfile::Screen);
    let context = OperationContext::new();
    let outcome = execute_compress(&job, &context, &mut Cancelling);
    assert_eq!(outcome.err().map(|err| err.exit_code()), Some(8));
    assert_eq!(
        std::fs::read_dir(dir.path())?
            .filter_map(Result::ok)
            .count(),
        1
    );
    assert_eq!(std::fs::read(&input)?, source);

    let result = execute_compress(&job, &context, &mut NoopCompressObserver)?;
    let written = std::fs::read(&result.output)?;
    assert_eq!(usize::try_from(result.output_bytes)?, written.len());
    assert!((result.ratio - written.len() as f64 / source.len() as f64).abs() < 0.02);
    assert_eq!(std::fs::read(&input)?, source);

    let mut dry = context.clone();
    dry.dry_run = true;
    job.output = Some(dir.path().join("planned.pdf"));
    let planned = execute_compress(&job, &dry, &mut NoopCompressObserver)?;
    assert!(planned.planned);
    assert!(!dir.path().join("planned.pdf").exists());

    let mut deterministic = context.clone();
    deterministic.deterministic = true;
    let mut first = CompressJob::new(input.clone(), CompressionProfile::Printer);
    first.output = Some(dir.path().join("first.pdf"));
    let mut second = CompressJob::new(input.clone(), CompressionProfile::Printer);
    second.output = Some(dir.path().join("second.pdf"));
    execute_compress(&first, &deterministic, &mut NoopCompressObserver)?;
    execute_compress(&second, &deterministic, &mut NoopCompressObserver)?;
    assert_eq!(
        std::fs::read(dir.path().join("first.pdf"))?,
        std::fs::read(dir.path().join("second.pdf"))?
    );
    Ok(())
}

#[test]
fn encrypted_input_opens_with_the_job_password() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::default();
    let mut document = support::build_document(&spec)?;
    let encrypted = encrypt_bytes(&mut document, "owner-secret", "user-secret")?;
    let input = dir.path().join("protected.pdf");
    std::fs::write(&input, &encrypted)?;
    let engine = PdfEngine::new();
    assert!(
        engine.open(&input, None).is_err(),
        "encrypted input must need a password"
    );
    let mut job = CompressJob::new(input.clone(), CompressionProfile::Printer);
    job.password = Some("user-secret".to_owned());
    let context = OperationContext::new();
    let outcome = execute_compress(&job, &context, &mut NoopCompressObserver)?;
    let reopened = Document::open(&outcome.output, None)?;
    assert_eq!(reopened.page_count(), 1);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("not encrypted"))
    );
    Ok(())
}

#[test]
fn custom_bounds_are_enforced() {
    assert!(CompressionProfile::custom(23, 70).is_err());
    assert!(CompressionProfile::custom(1201, 70).is_err());
    assert!(CompressionProfile::custom(200, 9).is_err());
    assert!(CompressionProfile::custom(200, 101).is_err());
    assert!(CompressionProfile::custom(24, 10).is_ok());
}

#[test]
fn missing_input_is_an_input_error() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let missing: PathBuf = dir.path().join("missing.pdf");
    let job = CompressJob::new(missing, CompressionProfile::Screen);
    let outcome = execute_compress(&job, &OperationContext::new(), &mut NoopCompressObserver);
    assert_eq!(outcome.err().map(|err| err.exit_code()), Some(3));
    Ok(())
}

fn find_image(doc: &LopdfDocument) -> Option<(Dictionary, Vec<u8>)> {
    for object in doc.objects.values() {
        if let Ok(stream) = object.as_stream() {
            let is_image = stream
                .dict
                .get(b"Subtype")
                .and_then(|value| value.as_name())
                .ok()
                == Some(b"Image".as_slice());
            if is_image {
                return Some((stream.dict.clone(), stream.content.clone()));
            }
        }
    }
    None
}

fn image_fixture(
    color_space: Object,
    filter: Option<&str>,
    pixels: Vec<u8>,
    smask: Option<ObjectId>,
) -> TestResult<Vec<u8>> {
    let mut doc = LopdfDocument::with_version("1.7");
    image_fixture_bytes(&mut doc, color_space, filter, pixels, smask)
}

#[allow(
    clippy::too_many_lines,
    reason = "linear PDF object graph assembly; each object has distinct fields"
)]
fn image_fixture_bytes(
    doc: &mut LopdfDocument,
    color_space: Object,
    filter: Option<&str>,
    pixels: Vec<u8>,
    smask: Option<ObjectId>,
) -> TestResult<Vec<u8>> {
    let font_id = doc.add_object(dict(&[
        ("Type", name("Font")),
        ("Subtype", name("Type1")),
        ("BaseFont", name("Courier")),
    ]));
    let width = 400_i64;
    let height = 400_i64;
    let mut image_entries = vec![
        ("Type", name("XObject")),
        ("Subtype", name("Image")),
        ("Width", Object::Integer(width)),
        ("Height", Object::Integer(height)),
        ("ColorSpace", color_space),
        ("BitsPerComponent", Object::Integer(8)),
    ];
    if let Some(filter) = filter {
        image_entries.push(("Filter", name(filter)));
    }
    if let Some(mask) = smask {
        image_entries.push(("SMask", Object::Reference(mask)));
    }
    let image_id = doc.add_object(Object::Stream(Stream::new(dict(&image_entries), pixels)));
    let resources_id = doc.add_object(dict(&[
        (
            "Font",
            Object::Dictionary(dict(&[("F1", Object::Reference(font_id))])),
        ),
        (
            "XObject",
            Object::Dictionary(dict(&[("Im1", Object::Reference(image_id))])),
        ),
    ]));
    let content_id = doc.add_object(Object::Stream(Stream::new(
        Dictionary::new(),
        b"q 300 0 0 300 100 200 cm /Im1 Do Q\n".to_vec(),
    )));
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
                    Object::Integer(612),
                    Object::Integer(792),
                ]),
            ),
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

fn array(items: Vec<Object>) -> Object {
    Object::Array(items)
}

#[test]
fn iccbased_four_component_image_is_skipped_without_corruption() -> TestResult<()> {
    // The profile object must belong to the same fixture document as the
    // image, so build that graph directly here.
    let mut fixture = LopdfDocument::with_version("1.7");
    let profile_id = fixture.add_object(Object::Stream(Stream::new(
        dict(&[("N", Object::Integer(4))]),
        vec![0_u8; 64],
    )));
    let pixels = vec![7_u8; 400 * 400 * 4];
    let bytes = image_fixture_bytes(
        &mut fixture,
        array(vec![name("ICCBased"), Object::Reference(profile_id)]),
        Some("FlateDecode"),
        pixels.clone(),
        None,
    )?;

    let mut document = Document::open_from_bytes(&bytes, None)?;
    let summary = compress_document(&mut document, &CompressionProfile::Screen)?;
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("unsupported codec or colour space"))
    );
    assert_eq!(summary.images_skipped, 1);
    let output = document.to_bytes()?;
    let parsed = LopdfDocument::load_mem(&output)?;
    let (image_dict, content) = find_image(&parsed).ok_or("image disappeared")?;
    assert_eq!(image_dict.get(b"Width")?.as_i64()?, 400);
    assert_eq!(image_dict.get(b"Height")?.as_i64()?, 400);
    assert_eq!(
        content.len(),
        pixels.len(),
        "unsupported image bytes must be untouched"
    );
    Ok(())
}

#[test]
fn cmyk_image_is_skipped_without_corruption() -> TestResult<()> {
    let bytes = image_fixture(
        name("DeviceCMYK"),
        Some("FlateDecode"),
        vec![9_u8; 400 * 400 * 4],
        None,
    )?;
    let mut document = Document::open_from_bytes(&bytes, None)?;
    let summary = compress_document(&mut document, &CompressionProfile::Ebook)?;
    assert_eq!(summary.images_skipped, 1);
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("unsupported codec or colour space"))
    );
    let output = document.to_bytes()?;
    let parsed = LopdfDocument::load_mem(&output)?;
    let (image_dict, content) = find_image(&parsed).ok_or("image disappeared")?;
    assert_eq!(image_dict.get(b"ColorSpace")?.as_name()?, b"DeviceCMYK");
    assert_eq!(content.len(), 400 * 400 * 4);
    Ok(())
}

#[test]
fn soft_masked_image_is_skipped_and_reported() -> TestResult<()> {
    let bytes = image_fixture(
        name("DeviceRGB"),
        Some("DCTDecode"),
        noisy_jpeg(400)?,
        Some((9, 0)),
    )?;
    let mut document = Document::open_from_bytes(&bytes, None)?;
    let summary = compress_document(&mut document, &CompressionProfile::Screen)?;
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("soft mask"))
    );
    let output = document.to_bytes()?;
    let parsed = LopdfDocument::load_mem(&output)?;
    let (image_dict, content) = find_image(&parsed).ok_or("image disappeared")?;
    assert!(
        image_dict.get(b"SMask").is_ok(),
        "soft mask must be preserved"
    );
    assert!(!content.is_empty());
    Ok(())
}

#[test]
fn forced_write_failure_leaves_no_output_or_temp() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("fault.pdf");
    std::fs::write(&input, build_fixture(false)?)?;
    let before = std::fs::read(&input)?;
    for fault in [
        FaultPoint::PermissionDenied,
        FaultPoint::DiskFull,
        FaultPoint::FailBeforePersist,
        FaultPoint::RenameFailure,
    ] {
        let mut job = CompressJob::new(input.clone(), CompressionProfile::Printer);
        job.output = Some(dir.path().join("fault-compress.pdf"));
        job.faults = FaultPlan::with(fault);
        let outcome = execute_compress(&job, &OperationContext::new(), &mut NoopCompressObserver);
        assert!(outcome.is_err(), "fault {fault:?} must fail the write");
        assert!(!dir.path().join("fault-compress.pdf").exists());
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
fn filterless_raw_rgb_image_is_reencoded() -> TestResult<()> {
    let bytes = image_fixture(name("DeviceRGB"), None, vec![120_u8; 400 * 400 * 3], None)?;
    let mut document = Document::open_from_bytes(&bytes, None)?;
    let summary = compress_document(&mut document, &CompressionProfile::Screen)?;
    assert!(
        !summary
            .warnings
            .iter()
            .any(|warning| warning.contains("unsupported codec"))
    );
    assert!(summary.images_reencoded + summary.images_downsampled > 0);
    let output = document.to_bytes()?;
    let parsed = LopdfDocument::load_mem(&output)?;
    let (image_dict, _) = find_image(&parsed).ok_or("image disappeared")?;
    assert_eq!(image_dict.get(b"Filter")?.as_name()?, b"DCTDecode");
    Ok(())
}
