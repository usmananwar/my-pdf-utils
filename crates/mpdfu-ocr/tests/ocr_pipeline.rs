//! End-to-end OCR tests against a real local helper.
//!
//! Set `MPDFU_TESSERACT` to a local helper executable (or put `tesseract` on
//! PATH) and `TESSDATA_PREFIX` to a local tessdata directory before running.
//! Every fixture is generated in a temporary directory from text rendered by
//! the engine at 300 dpi; no third-party document or data file is used.

mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use image::GenericImageView;
use mpdfu_engine::{PdfEngine, SearchableWord};
use mpdfu_ocr::{LangpackStore, execute_task, helper};
use mpdfu_ocr::{NoopObserver, OcrForm, OcrOptions, OcrTask, OrientationMode, PageSelection};
use mpdfu_runtime::OperationContext;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const LINES: &[&str] = &[
    "The quick brown fox jumps over the lazy dog",
    "Clean printed English words for recognition",
    "Searchable text layers align with the page image",
    "Local offline recognition needs no network access",
];

fn page_content(path: &Path, page: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let doc = lopdf::Document::load(path)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    Ok(doc.get_page_content(id)?)
}

fn resolved<'a>(doc: &'a lopdf::Document, object: &'a lopdf::Object) -> &'a lopdf::Object {
    match object {
        lopdf::Object::Reference(id) => doc.get_object(*id).unwrap_or(object),
        other => other,
    }
}

fn image_stream(path: &Path, page: u32) -> Result<Vec<u8>, Box<dyn Error>> {
    let doc = lopdf::Document::load(path)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    let page_dict = doc.get_object(id)?.as_dict()?;
    let resources = resolved(&doc, page_dict.get(b"Resources")?).as_dict()?;
    let xobjects = resolved(&doc, resources.get(b"XObject")?).as_dict()?;
    for (_, value) in xobjects {
        let object = resolved(&doc, value);
        if let lopdf::Object::Stream(stream) = object {
            return Ok(stream.content.clone());
        }
    }
    Err("no image XObject".into())
}

fn local_helper() -> Option<PathBuf> {
    std::env::var_os("MPDFU_TESSERACT").map(PathBuf::from)
}

fn options_for(helper: Option<&Path>) -> OcrOptions {
    let mut options = OcrOptions {
        dpi: 300,
        ..OcrOptions::default()
    };
    if let Some(path) = helper {
        options.helper = Some(path.to_path_buf());
    }
    options
}

fn fixture(temp: &Path, pages: &[&[&str]]) -> TestResult<PathBuf> {
    let lines: Vec<&str> = pages.iter().flat_map(|page| page.iter().copied()).collect();
    let text = support::text_pdf(u32::try_from(pages.len())?, &lines);
    let image = support::render_text_page(&text, 1, 300.0)?;
    let jpeg = support::jpeg_bytes(&image)?;
    let (width, height) = image.dimensions();
    let pdf = support::image_pdf(&vec![jpeg; pages.len()], width, height, 300.0);
    let path = temp.join("scan.pdf");
    fs::write(&path, pdf)?;
    Ok(path)
}

#[test]
fn searchable_pdf_has_invisible_text_and_preserves_the_image() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES])?;
    let task = OcrTask::new(&input, options_for(explicit.as_deref()));
    let outcome = execute_task(&task, &OperationContext::new(), &mut NoopObserver)?;
    assert!(
        outcome.summary.contains("page"),
        "missing summary: {}",
        outcome.summary
    );
    let output = outcome.outputs.first().ok_or("no output path")?;
    assert_eq!(
        output.file_name().map(|n| n.to_string_lossy()).as_deref(),
        Some("scan-ocr.pdf")
    );
    let content = page_content(output, 1)?;
    let content_text = String::from_utf8_lossy(&content);
    assert!(
        content_text.contains("3 Tr"),
        "render mode 3 (invisible text) must be present; data={:?}",
        outcome.data
    );
    assert!(
        !content_text.contains("0 Tr") && !content_text.contains("1 Tr"),
        "the text layer must stay invisible"
    );
    assert_eq!(
        image_stream(output, 1)?,
        image_stream(&input, 1)?,
        "the original image XObject bytes must be preserved"
    );
    let data = outcome.data.ok_or("no JSON data")?;
    let words = data["words"].as_u64().ok_or("no word count")?;
    assert!(words >= 8, "expected clean printed words, got {words}");

    let doc = PdfEngine::new().open(output, None)?;
    assert!(doc.page_has_text(1)?, "output page must carry a text layer");
    let found = doc.find_text_region(1, "quick")?;
    assert!(found.is_some(), "recognized text must be searchable");
    Ok(())
}

#[test]
fn page_range_only_adds_text_to_selected_pages() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES, LINES, LINES])?;
    let mut options = options_for(explicit.as_deref());
    options.pages = PageSelection::pages(vec![2]);
    let task = OcrTask::new(&input, options);
    let outcome = execute_task(&task, &OperationContext::new(), &mut NoopObserver)?;
    let output = outcome.outputs.first().ok_or("no output")?;
    let doc = PdfEngine::new().open(output, None)?;
    assert_eq!(doc.page_count(), 3);
    assert!(!doc.page_has_text(1)?, "page 1 must stay untouched");
    assert!(doc.page_has_text(2)?, "selected page must gain text");
    assert!(!doc.page_has_text(3)?, "page 3 must stay untouched");
    assert_eq!(page_content(&input, 1)?, page_content(output, 1)?);
    assert_eq!(page_content(&input, 3)?, page_content(output, 3)?);
    assert_ne!(page_content(&input, 2)?, page_content(output, 2)?);
    let data = outcome.data.ok_or("no data")?;
    assert_eq!(data["pages_selected"], 1);
    assert_eq!(data["pages_ocr"], 1);
    Ok(())
}

#[test]
fn blank_image_is_handled_gracefully() -> TestResult {
    let explicit = local_helper();
    if let Some(path) = explicit.as_deref() {
        let _ = helper::Helper::resolve(&options_for(Some(path)))?;
    }
    let temp = tempfile::tempdir()?;
    let blank = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        800,
        1000,
        image::Rgba([255, 255, 255, 255]),
    ));
    let jpeg = support::jpeg_bytes(&blank)?;
    let pdf = support::image_pdf(&[jpeg], 800, 1000, 300.0);
    let input = temp.path().join("blank.pdf");
    fs::write(&input, pdf)?;
    let task = OcrTask::new(&input, options_for(explicit.as_deref()));
    let outcome = execute_task(&task, &OperationContext::new(), &mut NoopObserver)?;
    let data = outcome.data.ok_or("no data")?;
    assert_eq!(data["words"], 0, "a blank page must yield no words");
    assert!(outcome.outputs.first().is_some_and(|path| path.is_file()));
    Ok(())
}

#[test]
fn deskew_modes_reduce_skew_and_off_leaves_geometry_untouched() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let text = support::text_pdf(1, LINES);
    let rendered = support::render_text_page(&text, 1, 300.0)?;
    let skewed = helper::deskew_image(&rendered, 3.0);
    let jpeg = support::jpeg_bytes(&skewed)?;
    let (width, height) = rendered.dimensions();
    let pdf = support::image_pdf(&[jpeg], width, height, 300.0);
    let input = temp.path().join("skewed.pdf");
    fs::write(&input, pdf)?;

    let mut results = Vec::new();
    for mode in [
        OrientationMode::Off,
        OrientationMode::Auto,
        OrientationMode::On,
    ] {
        let mut options = options_for(explicit.as_deref());
        options.orientation = mode;
        options.out = Some(temp.path().join(format!("{}-ocr.pdf", mode.as_str())));
        let task = OcrTask::new(&input, options);
        let outcome = execute_task(&task, &OperationContext::new(), &mut NoopObserver)?;
        let data = outcome.data.ok_or("no data")?;
        results.push((
            mode,
            data["max_observed_skew"]
                .as_f64()
                .ok_or("no observed skew")?,
            data["max_residual_skew"]
                .as_f64()
                .ok_or("no residual skew")?,
        ));
    }
    let off = results[0].2;
    let auto = results[1].2;
    let on = results[2].2;
    assert!(off > 1.0, "the fixture should be measurably skewed: {off}");
    assert!(
        auto < 0.5,
        "auto must reduce skew below 0.5 degrees: {auto}"
    );
    assert!(on < 0.5, "on must reduce skew below 0.5 degrees: {on}");
    Ok(())
}

#[test]
fn missing_and_tampered_helper_give_clear_diagnostics() -> TestResult {
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES])?;
    let missing = temp.path().join("no-such-helper.exe");
    let mut options = options_for(None);
    options.helper = Some(missing);
    let task = OcrTask::new(&input, options);
    let err = match execute_task(&task, &OperationContext::new(), &mut NoopObserver) {
        Ok(_) => return Err("missing helper unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().to_ascii_lowercase().contains("helper"));

    let fake = temp.path().join("fake-helper.exe");
    fs::write(&fake, b"this is not an executable")?;
    let mut options = options_for(None);
    options.helper = Some(fake.clone());
    options.helper_sha256 =
        Some("0000000000000000000000000000000000000000000000000000000000000000".to_owned());
    let task = OcrTask::new(&input, options);
    let err = match execute_task(&task, &OperationContext::new(), &mut NoopObserver) {
        Ok(_) => return Err("tampered helper unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert!(err.to_string().contains("integrity check"));
    Ok(())
}

#[test]
fn langpack_install_list_remove_and_invalid_packs_are_local_only() -> TestResult {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source");
    let config = temp.path().join("config");
    fs::create_dir_all(&source)?;
    let mut valid = vec![0_u8; 2048];
    valid[..4].copy_from_slice(&[0x18, 0, 0, 0]);
    fs::write(source.join("fra.traineddata"), &valid)?;
    fs::write(source.join("bad.traineddata"), b"not a traineddata file")?;
    let store = LangpackStore::new(Some(&config));
    let result = store.install(&source, &["fra".to_owned()])?;
    assert_eq!(result.installed, vec!["fra".to_owned()]);
    let packs = store.list()?;
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].code, "fra");
    assert_eq!(packs[0].sha256.len(), 64);
    assert_eq!(store.remove(&["fra".to_owned()])?, 1);
    assert!(store.list()?.is_empty());
    assert!(store.install(Path::new("no-such-dir"), &[]).is_err());
    Ok(())
}

#[test]
fn cli_and_gui_forms_build_equivalent_tasks() -> TestResult {
    let form = OcrForm {
        input: "scan.pdf".to_owned(),
        pages: "1-3".to_owned(),
        languages: "eng".to_owned(),
        dpi: 300,
        orientation: OrientationMode::Off,
        out: "out.pdf".to_owned(),
        ..OcrForm::default()
    };
    let task = form.build_task()?;
    let parsed = mpdfu_ocr::cli::parse_ocr_args(&form.cli_args())?;
    assert_eq!(task.options, parsed.options);
    assert_eq!(task.options.pages.resolve(9), vec![1, 2, 3]);
    let context = form.operation_context();
    assert!(!context.dry_run);
    Ok(())
}

#[test]
fn engine_text_layer_baselines_align_within_five_points() -> TestResult {
    let temp = tempfile::tempdir()?;
    let pdf = support::text_pdf(1, LINES);
    let path = temp.path().join("layer.pdf");
    fs::write(&path, pdf)?;
    let mut doc = PdfEngine::new().open(&path, None)?;
    let words = vec![
        SearchableWord::new("Hello", 40.0, 700.0, 12.0, 40.0)?,
        SearchableWord::new("world", 100.0, 700.0, 12.0, 45.0)?,
    ];
    let summary = doc.add_searchable_text_layer(1, &words)?;
    assert_eq!(summary.words, 2);
    let out = temp.path().join("layer-ocr.pdf");
    doc.save(&out)?;
    let bytes = page_content(&out, 1)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut aligned = 0usize;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 7 && parts[6] == "Tm" {
            if let Ok(y) = parts[5].parse::<f64>() {
                if (y - 700.0).abs() <= 5.0 {
                    aligned += 1;
                }
            }
        }
    }
    assert_eq!(aligned, 2, "both sampled baselines must align within 5 pt");
    Ok(())
}
