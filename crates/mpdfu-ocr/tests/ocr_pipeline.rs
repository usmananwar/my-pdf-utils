//! End-to-end OCR tests against a real local helper.
//!
//! Set `MPDFU_TESSERACT` to a local helper executable (or put `tesseract` on
//! PATH) and `TESSDATA_PREFIX` to a local tessdata directory before running.
//! Every fixture is generated in a temporary directory from text rendered by
//! the engine at 300 dpi; no third-party document or data file is used.
//!
//! Skew and rotation fixtures are built with *independent* geometry code
//! (a forward-mapping rotation and the image crate's right-angle rotations)
//! and measured with an independent projection probe, so a bug in the
//! product's own rotation math cannot hide inside its fixtures or its
//! reported numbers.

mod support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use image::{DynamicImage, GenericImageView};
use mpdfu_engine::PdfEngine;
use mpdfu_ocr::{
    LangpackStore, NoopObserver, OcrForm, OcrOptions, OcrTask, OrientationMode, PageSelection,
    ProgressObserver, execute_task, helper,
};
use mpdfu_runtime::OperationContext;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const LINES: &[&str] = &[
    "The quick brown fox jumps over the lazy dog",
    "Clean printed English words for recognition",
    "Searchable text layers align with the page image",
    "Local offline recognition needs no network access",
];

/// Words every English fixture must recognise (subset of [`LINES`]).
const EXPECTED_WORDS: &[&str] = &["quick", "fox", "dog", "searchable", "network"];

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

/// Local tessdata directory holding `eng.traineddata`, from the environment
/// or the tessdata next to the explicit helper.
fn local_tessdata() -> TestResult<PathBuf> {
    if let Some(dir) = std::env::var_os("TESSDATA_PREFIX").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let helper = local_helper()
        .ok_or("set MPDFU_TESSERACT or TESSDATA_PREFIX so the test can use local language data")?;
    let adjacent = helper
        .parent()
        .ok_or("the helper path has no parent directory")?
        .join("tessdata");
    if adjacent.join("eng.traineddata").is_file() {
        return Ok(adjacent);
    }
    Err("no local tessdata directory with eng.traineddata; set TESSDATA_PREFIX".into())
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

/// Render one page of a PDF at `dpi` so tests can inspect the real ink.
fn render_page(path: &Path, page: u32, dpi: f64) -> TestResult<DynamicImage> {
    let doc = PdfEngine::new().open(path, None)?;
    let rendered = doc.render_page_at_dpi(page, dpi)?;
    let image = image::RgbaImage::from_raw(rendered.width_px, rendered.height_px, rendered.rgba8)
        .ok_or("the rendered page had an unexpected pixel buffer")?;
    Ok(DynamicImage::ImageRgba8(image))
}

/// Text of the invisible layer: every `(word) Tj` literal in the content.
fn layer_text(content: &[u8]) -> String {
    let text = String::from_utf8_lossy(content);
    let mut out = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('(') {
            if let Some(end) = rest.find(") Tj") {
                out.push_str(&rest[..end]);
                out.push(' ');
            }
        }
    }
    out
}

/// Baseline positions `(x, y)` in PDF points of every `Tm` text matrix.
fn layer_baselines(content: &[u8]) -> Vec<(f64, f64)> {
    let text = String::from_utf8_lossy(content);
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 7 && parts[6] == "Tm" {
            if let (Ok(x), Ok(y)) = (parts[4].parse::<f64>(), parts[5].parse::<f64>()) {
                out.push((x, y));
            }
        }
    }
    out
}

/// Independently check the text layer against the real ink: every baseline
/// must sit within `tol_pt` of a dark pixel of the rendered page image.
/// Returns the number of checked baselines.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "pixel coordinates are clamped to the image bounds before the cast"
)]
fn assert_baselines_sit_on_ink(
    content: &[u8],
    page_image: &DynamicImage,
    dpi: f64,
    tol_pt: f64,
) -> usize {
    let baselines = layer_baselines(content);
    assert!(
        baselines.len() >= 8,
        "expected a text layer with several words, got {} baselines",
        baselines.len()
    );
    let page_height_pt = f64::from(page_image.height()) * 72.0 / dpi;
    let limit_px = tol_pt / 72.0 * dpi;
    let window = limit_px.ceil() as i64 + 4;
    let (bound_x, bound_y) = (
        i64::from(page_image.width()),
        i64::from(page_image.height()),
    );
    let mut checked = 0usize;
    for (x_pt, y_pt) in &baselines {
        let x = (x_pt / 72.0 * dpi).round() as i64;
        let y = ((page_height_pt - y_pt) / 72.0 * dpi).round() as i64;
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
            "baseline ({x_pt}, {y_pt}) pt is {nearest:.1} px from the nearest ink \
             (limit {limit_px:.1} px = {tol_pt} pt)"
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

fn data_of(outcome: &mpdfu_runtime::CommandOutcome) -> TestResult<serde_json::Value> {
    outcome
        .data
        .clone()
        .ok_or_else(|| "missing JSON data".into())
}

fn run(input: &Path, options: OcrOptions) -> mpdfu_runtime::Result<mpdfu_runtime::CommandOutcome> {
    execute_task(
        &OcrTask::new(input, options),
        &OperationContext::new(),
        &mut NoopObserver,
    )
}

/// Observer that asks for cancellation as soon as the first progress event
/// arrives, i.e. after the run has really started working.
struct CancelAfterFirstProgress {
    calls: u32,
}

impl ProgressObserver for CancelAfterFirstProgress {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {
        self.calls = self.calls.saturating_add(1);
    }

    fn is_cancelled(&self) -> bool {
        self.calls >= 1
    }
}

#[test]
fn searchable_pdf_has_invisible_text_and_preserves_the_image() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES])?;
    let outcome = run(&input, options_for(explicit.as_deref()))?;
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
    let data = data_of(&outcome)?;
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
    let outcome = run(&input, options)?;
    let output = outcome.outputs.first().ok_or("no output")?;
    let doc = PdfEngine::new().open(output, None)?;
    assert_eq!(doc.page_count(), 3);
    assert!(!doc.page_has_text(1)?, "page 1 must stay untouched");
    assert!(doc.page_has_text(2)?, "selected page must gain text");
    assert!(!doc.page_has_text(3)?, "page 3 must stay untouched");
    assert_eq!(page_content(&input, 1)?, page_content(output, 1)?);
    assert_eq!(page_content(&input, 3)?, page_content(output, 3)?);
    assert_ne!(page_content(&input, 2)?, page_content(output, 2)?);
    let data = data_of(&outcome)?;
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
    let outcome = run(&input, options_for(explicit.as_deref()))?;
    let data = data_of(&outcome)?;
    assert_eq!(data["words"], 0, "a blank page must yield no words");
    assert!(outcome.outputs.first().is_some_and(|path| path.is_file()));
    Ok(())
}

/// The fixture is skewed with an independent forward rotation in both
/// directions, measured with an independent projection probe, and the
/// recognised words plus the text-layer-to-ink alignment are asserted for
/// every mode.
#[test]
fn deskew_modes_reduce_skew_and_off_leaves_geometry_untouched() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let text = support::text_pdf(1, LINES);
    let upright = support::render_text_page(&text, 1, 300.0)?;
    let (width, height) = upright.dimensions();
    for fixture_degrees in [3.0, -3.0] {
        let label = if fixture_degrees > 0.0 { "cw3" } else { "ccw3" };
        // Independent fixture: rotate the clean page by a known angle.
        let skewed = support::rotate_image(&upright, fixture_degrees);
        let fixture_angle = support::independent_skew(&skewed);
        assert!(
            (fixture_angle + fixture_degrees).abs() <= 0.6,
            "the independent probe must see the {fixture_degrees} degree fixture, got {fixture_angle}"
        );
        let jpeg = support::jpeg_bytes(&skewed)?;
        let pdf = support::image_pdf(&[jpeg], width, height, 300.0);
        let input = temp.path().join(format!("skew-{label}.pdf"));
        fs::write(&input, pdf)?;
        let input_before = fs::read(&input)?;
        // The page embeds exactly this image (JPEG-encoded), so the ink
        // positions the alignment check needs are the fixture's own.
        let page_image = &skewed;

        let mut reports = Vec::new();
        for mode in [
            OrientationMode::Off,
            OrientationMode::Auto,
            OrientationMode::On,
        ] {
            let mut options = options_for(explicit.as_deref());
            options.orientation = mode;
            options.out = Some(temp.path().join(format!("{label}-{}.pdf", mode.as_str())));
            let outcome = run(&input, options)?;
            let output = outcome.outputs.first().ok_or("no output")?.clone();
            let content = page_content(&output, 1)?;
            assert_expected_words(&content, &format!("{label}/{mode:?}"));
            let aligned = assert_baselines_sit_on_ink(&content, &page_image, 300.0, 5.0);
            let data = data_of(&outcome)?;
            let observed = data["max_observed_skew"]
                .as_f64()
                .ok_or("no observed skew")?;
            let residual = data["max_residual_skew"]
                .as_f64()
                .ok_or("no residual skew")?;
            reports.push((mode, observed, residual, aligned, output));
        }
        assert_eq!(
            fs::read(&input)?,
            input_before,
            "the input must never change"
        );

        let (off_mode, off_observed, off_residual, off_aligned, off_output) = &reports[0];
        assert_eq!(*off_mode, OrientationMode::Off);
        // The summary reports the largest *absolute* skew, so compare
        // against the independent probe's magnitude...
        assert!(
            (*off_observed - fixture_angle.abs()).abs() <= 0.5,
            "off must report the real skew magnitude (independent probe {fixture_angle}), got {off_observed}"
        );
        // ...and the signed correction must agree with the probe as well.
        let signed_correction = helper::estimate_image_skew(&page_image);
        assert!(
            (signed_correction - fixture_angle).abs() <= 0.5,
            "the signed correction must match the independent probe: product {signed_correction}, probe {fixture_angle}"
        );
        assert!(
            (*off_residual).abs() > 1.0,
            "off applies no correction: {off_residual}"
        );
        assert!(*off_aligned >= 8, "off baselines must sit on the ink");
        assert_eq!(
            image_stream(off_output, 1)?,
            image_stream(&input, 1)?,
            "off must keep the original image bytes"
        );
        for (mode, observed, residual, aligned, _) in &reports[1..] {
            assert!(
                residual.abs() < 0.5,
                "{label}/{mode:?} must reduce the skew below 0.5 degrees, got {residual}"
            );
            assert!(
                *aligned >= 8,
                "{label}/{mode:?} baselines must sit on the ink"
            );
            // Independent confirmation: the correction the run reported
            // really straightens the fixture for a separate probe (the
            // probe works on a down-scaled copy of the same image).
            let probe = skewed.resize(
                400,
                400 * height / width,
                image::imageops::FilterType::Nearest,
            );
            let corrected = helper::deskew_image(&probe, signed_correction);
            let independent = support::independent_skew(&corrected);
            assert!(
                independent.abs() < 0.5,
                "{label}/{mode:?}: correction {observed} leaves {independent} degrees for the independent probe"
            );
        }
    }
    Ok(())
}

/// 90°/270° inputs: `auto`/`on` detect the quarter turn, recognise the real
/// words, and place the text layer on the original (rotated) ink; `off`
/// leaves the geometry byte-identical and writes no sideways layer.
#[test]
fn quarter_turn_inputs_recover_orientation_and_recognise_words() -> TestResult {
    let explicit = local_helper();
    let tessdata = local_tessdata()?;
    assert!(
        tessdata.join("osd.traineddata").is_file(),
        "orientation data (osd.traineddata) is required in {}",
        tessdata.display()
    );
    let temp = tempfile::tempdir()?;
    let text = support::text_pdf(1, LINES);
    let upright = support::render_text_page(&text, 1, 300.0)?;
    // The image crate's `rotate90` turns the page clockwise, so the
    // correction the helper must apply is the opposite quarter turn.
    for (label, rotated, expected) in [
        ("cw90", upright.rotate90(), 270_i64),
        ("ccw90", upright.rotate270(), 90_i64),
    ] {
        let jpeg = support::jpeg_bytes(&rotated)?;
        let (width, height) = rotated.dimensions();
        let pdf = support::image_pdf(&[jpeg], width, height, 300.0);
        let input = temp.path().join(format!("rotated-{label}.pdf"));
        fs::write(&input, pdf)?;
        let input_before = fs::read(&input)?;
        let page_image = render_page(&input, 1, 300.0)?;

        // `off`: geometry untouched, and no unreadable sideways layer.
        let mut options = options_for(explicit.as_deref());
        options.orientation = OrientationMode::Off;
        options.out = Some(temp.path().join(format!("rot-{label}-off.pdf")));
        let outcome = run(&input, options)?;
        let output = outcome.outputs.first().ok_or("no output")?;
        assert_eq!(
            image_stream(output, 1)?,
            image_stream(&input, 1)?,
            "{label}/off must keep the image bytes"
        );
        let doc = PdfEngine::new().open(output, None)?;
        assert!(
            !doc.page_has_text(1)?,
            "{label}/off must not write a sideways text layer"
        );
        let data = data_of(&outcome)?;
        assert_eq!(data["max_rotation_applied"].as_i64(), Some(0));

        for mode in [OrientationMode::Auto, OrientationMode::On] {
            let mut options = options_for(explicit.as_deref());
            options.orientation = mode;
            options.out = Some(
                temp.path()
                    .join(format!("rot-{label}-{}.pdf", mode.as_str())),
            );
            let outcome = run(&input, options)?;
            let data = data_of(&outcome)?;
            assert_eq!(
                data["max_rotation_applied"].as_i64(),
                Some(expected),
                "{label}/{mode:?}: the quarter turn must be corrected"
            );
            let output = outcome.outputs.first().ok_or("no output")?;
            let content = page_content(output, 1)?;
            assert_expected_words(&content, &format!("{label}/{mode:?}"));
            assert_baselines_sit_on_ink(&content, &page_image, 300.0, 5.0);
            assert_eq!(
                image_stream(output, 1)?,
                image_stream(&input, 1)?,
                "{label}/{mode:?} must keep the image bytes"
            );
        }
        assert_eq!(
            fs::read(&input)?,
            input_before,
            "the input must never change"
        );
    }
    Ok(())
}

#[test]
fn missing_and_tampered_helper_give_clear_diagnostics() -> TestResult {
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES])?;
    let input_before = fs::read(&input)?;
    let missing = temp.path().join("no-such-helper.exe");
    let mut options = options_for(None);
    options.helper = Some(missing);
    let err = match run(&input, options) {
        Ok(_) => return Err("missing helper unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().to_ascii_lowercase().contains("helper"));
    assert!(
        !temp.path().join("scan-ocr.pdf").exists(),
        "a failed run writes no output"
    );

    let fake = temp.path().join("fake-helper.exe");
    fs::write(&fake, b"this is not an executable")?;
    let mut options = options_for(None);
    options.helper = Some(fake.clone());
    options.helper_sha256 =
        Some("0000000000000000000000000000000000000000000000000000000000000000".to_owned());
    options.out = Some(temp.path().join("tampered-ocr.pdf"));
    let err = match run(&input, options) {
        Ok(_) => return Err("tampered helper unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert!(err.to_string().contains("integrity check"));
    assert!(!temp.path().join("tampered-ocr.pdf").exists());
    assert_eq!(
        fs::read(&input)?,
        input_before,
        "the input must never change"
    );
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

/// End-to-end language-pack flow: a missing pack fails with an actionable
/// error (never a silent English fallback), and after a local install the
/// same request succeeds offline and the staged data is cleaned up.
#[test]
fn installed_language_pack_is_used_and_missing_pack_fails_clearly() -> TestResult {
    let explicit = local_helper();
    let tessdata = local_tessdata()?;
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("config");
    let source = temp.path().join("source");
    fs::create_dir_all(&source)?;
    // Tests must not ship language data: reuse the local English model
    // under the requested code so the helper genuinely loads that code.
    fs::copy(
        tessdata.join("eng.traineddata"),
        source.join("fra.traineddata"),
    )?;
    let input = fixture(temp.path(), &[LINES])?;
    let input_before = fs::read(&input)?;

    // 1) Missing pack: clear usage error, nothing written.
    let mut options = options_for(explicit.as_deref());
    options.languages = vec!["fra".to_owned()];
    options.config_dir = Some(config.clone());
    options.out = Some(temp.path().join("missing-ocr.pdf"));
    let err = match run(&input, options) {
        Ok(_) => return Err("a missing language pack must fail".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 2, "missing pack is a usage error: {err}");
    let message = err.to_string();
    assert!(
        message.contains("fra") && message.contains("langpack install"),
        "the error must name the language and the fix: {message}"
    );
    assert!(
        !temp.path().join("missing-ocr.pdf").exists(),
        "a failed run writes nothing"
    );
    assert_eq!(
        fs::read(&input)?,
        input_before,
        "the input must never change"
    );

    // 2) Install from a local directory, then the same request succeeds.
    let store = LangpackStore::new(Some(&config));
    let installed = store.install(&source, &["fra".to_owned()])?;
    assert_eq!(installed.installed, vec!["fra".to_owned()]);
    let mut options = options_for(explicit.as_deref());
    options.languages = vec!["fra".to_owned()];
    options.config_dir = Some(config.clone());
    options.out = Some(temp.path().join("fra-ocr.pdf"));
    let outcome = run(&input, options)?;
    let output = outcome.outputs.first().ok_or("no output")?;
    let data = data_of(&outcome)?;
    let words = data["words"].as_u64().ok_or("no word count")?;
    assert!(
        words >= 8,
        "the installed pack must recognise words: {data}"
    );
    let doc = PdfEngine::new().open(output, None)?;
    assert!(
        doc.find_text_region(1, "quick")?.is_some(),
        "recognised text must be searchable"
    );
    // The merged staging directory is removed when the run ends. Only this
    // test stages language data, so the check cannot race other tests.
    let leftovers: Vec<PathBuf> = fs::read_dir(mpdfu_runtime::config::temp_dir())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("mpdfu-ocr-langdata-"))
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "staged language data must be cleaned up: {leftovers:?}"
    );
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

/// An explicit `--lang` replaces the English default in both frontends, so
/// non-English runs are identical for the CLI and the GUI.
#[test]
fn non_default_languages_are_equivalent_between_cli_and_gui() -> TestResult {
    for languages in ["fra", "eng,fra", "deu,fra"] {
        let form = OcrForm {
            input: "scan.pdf".to_owned(),
            languages: languages.to_owned(),
            ..OcrForm::default()
        };
        let task = form.build_task()?;
        assert_eq!(
            task.options.languages,
            languages.split(',').map(str::to_owned).collect::<Vec<_>>(),
            "the GUI must use exactly the requested codes"
        );
        let parsed = mpdfu_ocr::cli::parse_ocr_args(&form.cli_args())?;
        assert_eq!(
            task.options, parsed.options,
            "CLI and GUI must agree for '{languages}'"
        );
    }
    // No `--lang` at all keeps the English default.
    let default_task = mpdfu_ocr::cli::parse_ocr_args(&["scan.pdf".to_owned()])?;
    assert_eq!(default_task.options.languages, vec!["eng".to_owned()]);
    // An explicit English request is not doubled either.
    let explicit = mpdfu_ocr::cli::parse_ocr_args(&[
        "scan.pdf".to_owned(),
        "--lang".to_owned(),
        "eng".to_owned(),
    ])?;
    assert_eq!(explicit.options.languages, vec!["eng".to_owned()]);
    Ok(())
}

/// Image inputs must produce a `.pdf` output (dry-run naming for several
/// formats plus one real PNG run).
#[test]
fn image_inputs_are_written_as_pdf_outputs() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    for name in ["photo.png", "scan.jpg", "page.tiff"] {
        fs::write(temp.path().join(name), b"fixture")?;
        let mut context = OperationContext::new();
        context.dry_run = true;
        let outcome = execute_task(
            &OcrTask::new(temp.path().join(name), OcrOptions::default()),
            &context,
            &mut NoopObserver,
        )?;
        let output = outcome.outputs.first().ok_or("no planned output")?;
        let expected = format!(
            "{}-ocr.pdf",
            Path::new(name)
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("stem")?
        );
        assert_eq!(
            output.file_name().and_then(|name| name.to_str()),
            Some(expected.as_str()),
            "image input {name} must plan a PDF output"
        );
    }

    // A real PNG run writes PDF bytes under the -ocr.pdf name.
    let text = support::text_pdf(1, LINES);
    let rendered = support::render_text_page(&text, 1, 300.0)?;
    let photo = temp.path().join("photo.png");
    rendered.save(&photo)?;
    let outcome = run(&photo, options_for(explicit.as_deref()))?;
    let output = outcome.outputs.first().ok_or("no output")?;
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("photo-ocr.pdf")
    );
    let bytes = fs::read(output)?;
    assert!(bytes.starts_with(b"%PDF"), "the output must be a PDF");
    Ok(())
}

/// The baseline claim, checked against the real ink instead of the value
/// the test itself wrote: every recognised baseline must sit within 5 pt of
/// a dark pixel of the rendered input page.
#[test]
fn text_layer_baselines_match_rendered_ink_within_five_points() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES])?;
    let outcome = run(&input, options_for(explicit.as_deref()))?;
    let output = outcome.outputs.first().ok_or("no output")?;
    let content = page_content(output, 1)?;
    let page_image = render_page(&input, 1, 300.0)?;
    let checked = assert_baselines_sit_on_ink(&content, &page_image, 300.0, 5.0);
    assert!(
        checked >= 8,
        "expected the recognised lines to be checked, got {checked}"
    );
    Ok(())
}

/// Cancellation after real work: typed error, no output file, input intact.
#[test]
fn cancelled_ocr_leaves_no_output_and_keeps_the_input() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES, LINES])?;
    let input_before = fs::read(&input)?;
    let mut options = options_for(explicit.as_deref());
    options.out = Some(temp.path().join("cancelled-ocr.pdf"));
    let mut observer = CancelAfterFirstProgress { calls: 0 };
    let err = match execute_task(
        &OcrTask::new(&input, options),
        &OperationContext::new(),
        &mut observer,
    ) {
        Ok(_) => return Err("a cancelled run must not succeed".into()),
        Err(err) => err,
    };
    assert!(observer.calls >= 1, "the run must have started");
    assert_eq!(err.exit_code(), 8, "cancellation maps to exit 8: {err}");
    assert!(
        !temp.path().join("cancelled-ocr.pdf").exists(),
        "a cancelled run writes no output"
    );
    assert_eq!(
        fs::read(&input)?,
        input_before,
        "the input must be untouched"
    );
    Ok(())
}

/// Fault injection after the work is done: an unwritable output target must
/// fail with a typed error and leave neither partial output nor a changed
/// input behind.
#[test]
fn output_fault_writes_nothing_and_leaves_the_input_intact() -> TestResult {
    let explicit = local_helper();
    let temp = tempfile::tempdir()?;
    let input = fixture(temp.path(), &[LINES])?;
    let input_before = fs::read(&input)?;
    let blocked = temp.path().join("blocked-output.pdf");
    fs::create_dir_all(&blocked)?;
    let mut options = options_for(explicit.as_deref());
    options.out = Some(blocked.clone());
    let mut context = OperationContext::new();
    // Pass the collision check on purpose so the failure happens when the
    // finished document is written, not before the work starts.
    context.overwrite = true;
    let err = match execute_task(&OcrTask::new(&input, options), &context, &mut NoopObserver) {
        Ok(_) => return Err("an unwritable output must fail".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 9, "an I/O failure maps to exit 9: {err}");
    assert!(
        fs::read_dir(&blocked)?.next().is_none(),
        "no partial file may be left behind"
    );
    assert_eq!(
        fs::read(&input)?,
        input_before,
        "the input must be untouched"
    );
    Ok(())
}
