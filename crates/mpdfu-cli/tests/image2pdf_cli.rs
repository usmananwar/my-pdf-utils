//! End-to-end CLI tests for `image2pdf` and `scan`.
//!
//! Fixtures are generated locally; the OCR-enabled case uses a real local
//! helper when one is configured (`MPDFU_TESSERACT` or `tesseract` on PATH).
//! When no helper exists the test reports a clear diagnostic instead of
//! pretending recognition happened.

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use mpdfu_engine::{Document, PdfEngine, RenderOptions};
use serde_json::Value;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_mpdfu")
}

fn run(args: &[&str]) -> Output {
    Command::new(binary())
        .args(args)
        .env_remove("MPDFU_PASSWORD")
        .output()
        .unwrap_or_else(|err| {
            eprintln!("failed to spawn the mpdfu binary: {err}");
            std::process::exit(9)
        })
}

fn write_png(path: &Path, rgba: &[u8], width: u32, height: u32) -> TestResult {
    let file = fs::File::create(path)?;
    let encoder = PngEncoder::new(file);
    encoder.write_image(rgba, width, height, ExtendedColorType::Rgba8)?;
    Ok(())
}

fn gradient_png(path: &Path) -> TestResult {
    let width = 40_u32;
    let height = 28_u32;
    let w = usize::try_from(width).unwrap_or(0);
    let h = usize::try_from(height).unwrap_or(0);
    let mut rgba = Vec::with_capacity(w.saturating_mul(h).saturating_mul(4));
    for y in 0..height {
        for x in 0..width {
            let shade = ((x * 5 + y * 3) % 200) as u8;
            rgba.extend_from_slice(&[shade, shade, shade, 255]);
        }
    }
    write_png(path, &rgba, width, height)
}

fn content(path: &Path, page: u32) -> TestResult<Vec<u8>> {
    let doc = lopdf::Document::load(path)?;
    let id = *doc.get_pages().get(&page).ok_or("missing page")?;
    Ok(doc.get_page_content(id)?)
}

#[test]
fn image2pdf_text_json_help_and_exit_codes() -> TestResult {
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("photo.png");
    gradient_png(&input)?;
    let input = input.to_string_lossy().to_string();

    let help = run(&["image2pdf", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--page-size"));
    assert!(help_text.contains("--ocr"));
    assert!(help_text.contains("implemented in this build"));

    let output = run(&[
        "image2pdf",
        &input,
        "--page-size",
        "letter",
        "--fit",
        "actual",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json = run(&[
        "--json",
        "image2pdf",
        &input,
        "--margin",
        "24",
        "--overwrite",
    ]);
    assert_eq!(json.status.code(), Some(0));
    let envelope: Value = serde_json::from_slice(&json.stdout)?;
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["command"], "image2pdf");
    assert_eq!(envelope["result"]["pages"], 1);
    assert_eq!(envelope["result"]["page_size"], "a4");
    let schema = serde_json::from_str::<Value>(include_str!("../schemas/image2pdf-result.json"))?;
    assert_eq!(schema["title"], "mpdfu image2pdf result");

    let missing = run(&["image2pdf", "definitely-missing.png"]);
    assert_eq!(missing.status.code(), Some(3));

    let bad = temp.path().join("bad.png");
    fs::write(&bad, b"not a png")?;
    let bad = run(&["image2pdf", &bad.to_string_lossy()]);
    assert_eq!(bad.status.code(), Some(5));
    Ok(())
}

#[test]
fn image2pdf_honours_dry_run_overwrite_and_input_immutability() -> TestResult {
    let temp = tempfile::tempdir()?;
    let input = temp.path().join("safe.png");
    gradient_png(&input)?;
    let before = fs::read(&input)?;
    let input_str = input.to_string_lossy().to_string();
    let expected = temp.path().join("safe-image2pdf.pdf");

    let dry = run(&["image2pdf", &input_str, "--dry-run"]);
    assert_eq!(
        dry.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(!expected.exists(), "dry run must not write a PDF");
    let dry_json = run(&["--json", "image2pdf", &input_str, "--dry-run"]);
    let envelope: Value = serde_json::from_slice(&dry_json.stdout)?;
    assert_eq!(envelope["result"]["pages"], 0);
    assert!(
        envelope["result"]["warnings"]
            .as_array()
            .is_some_and(|w| !w.is_empty())
    );

    fs::write(&expected, b"existing user file")?;
    let collision = run(&["image2pdf", &input_str]);
    assert_eq!(
        collision.status.code(),
        Some(6),
        "collision stdout={} stderr={} expected_exists={}",
        String::from_utf8_lossy(&collision.stdout),
        String::from_utf8_lossy(&collision.stderr),
        expected.exists()
    );
    assert_eq!(fs::read(&expected)?, b"existing user file");
    let overwrite = run(&["image2pdf", &input_str, "--overwrite"]);
    assert_eq!(overwrite.status.code(), Some(0));
    assert_eq!(fs::read(&input)?, before, "input must never be modified");
    assert!(fs::metadata(&expected)?.len() > 100);
    Ok(())
}

#[test]
fn scan_reports_unavailable_backend_without_hanging() -> TestResult {
    let help = run(&["scan", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("--list-devices"));
    assert!(text.contains("--backend"));
    assert!(text.contains("implemented in this build"));

    let backends = run(&["--json", "scan", "--list-backends"]);
    assert_eq!(backends.status.code(), Some(0));
    let envelope: Value = serde_json::from_slice(&backends.stdout)?;
    let ids: Vec<&str> = envelope["result"]["backends"]
        .as_array()
        .ok_or("no backend array")?
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.contains(&"sane") && ids.contains(&"wia") && ids.contains(&"imagecapture"));

    // The mock backend is a test double and must never be user-selectable.
    let mock = run(&["scan", "--backend", "mock"]);
    assert_eq!(mock.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&mock.stderr).contains("tests only"));

    // Running a real backend with no hardware must fail with an actionable
    // diagnostic, never hang or fabricate a PDF.
    let output = run(&["scan", "--backend", "sane", "--timeout", "2"]);
    assert!(
        output.status.code() == Some(5) || output.status.code() == Some(3),
        "unexpected code: {:?}; stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("scanner") || message.contains("SANE"));
    Ok(())
}

fn text_pdf_bytes(lines: &[&str]) -> Vec<u8> {
    let mut objects: Vec<(u32, Vec<u8>)> = Vec::new();
    objects.push((1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()));
    let page_id = 3_u32;
    let content_id = 4_u32;
    let font_id = 5_u32;
    objects.push((
        2,
        format!("<< /Type /Pages /Kids [{page_id} 0 R] /Count 1 >>").into_bytes(),
    ));
    let mut content = String::from("BT /F1 24 Tf\n");
    for (index, line) in lines.iter().enumerate() {
        let y = 700.0 - f64::from(u32::try_from(index).unwrap_or(0)) * 40.0;
        let _ = writeln!(content, "1 0 0 1 48 {y:.2} Tm ({line}) Tj");
    }
    content.push_str("ET\n");
    objects.push((
        page_id,
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>"
        )
        .into_bytes(),
    ));
    objects.push((
        content_id,
        format!(
            "<< /Length {} >>\nstream\n{content}endstream",
            content.len()
        )
        .into_bytes(),
    ));
    objects.push((
        font_id,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ));
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (id, body) in &objects {
        offsets.push(out.len());
        let _ = writeln!(out, "{id} 0 obj");
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let size = u32::try_from(objects.len())
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    let _ = writeln!(out, "xref\n0 {size}\n0000000000 65535 f ");
    for offset in &offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }
    let _ = write!(
        out,
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    );
    out
}

fn text_image(path: &Path) -> TestResult {
    let pdf = text_pdf_bytes(&["HELLO CREATE", "SEARCHABLE OUTPUT"]);
    let document = Document::open_from_bytes(&pdf, None)?;
    let rendered = document.render_page(1, &RenderOptions::new(300.0))?;
    write_png(path, &rendered.rgba8, rendered.width_px, rendered.height_px)
}

fn local_helper() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("MPDFU_TESSERACT") {
        return Some(PathBuf::from(explicit));
    }
    // Resolve a PATH-discovered helper to an absolute file path: helper
    // validation requires --helper to name a real file, not a bare command.
    let path_var = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path_var) {
        for name in ["tesseract", "tesseract.exe"] {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[test]
fn ocr_enabled_adds_searchable_text_disabled_does_not() -> TestResult {
    let Some(helper) = local_helper() else {
        eprintln!(
            "diagnostic: no local OCR helper found; set MPDFU_TESSERACT to a local helper \
             and TESSDATA_PREFIX to local language data to run this check"
        );
        return Ok(());
    };
    let temp = tempfile::tempdir()?;
    let image = temp.path().join("text.png");
    text_image(&image)?;
    let image = image.to_string_lossy().to_string();
    let plain = temp.path().join("plain.pdf");
    let searched = temp.path().join("searched.pdf");

    let disabled = run(&[
        "image2pdf",
        &image,
        "--out",
        &plain.to_string_lossy(),
        "--fit",
        "actual",
        "--actual-dpi",
        "300",
    ]);
    assert_eq!(disabled.status.code(), Some(0));
    let enabled = Command::new(binary())
        .args([
            "image2pdf",
            &image,
            "--out",
            &searched.to_string_lossy(),
            "--fit",
            "actual",
            "--actual-dpi",
            "300",
            "--ocr",
            "--ocr-lang",
            "eng",
            "--ocr-helper",
            &helper.to_string_lossy(),
        ])
        .output()?;
    assert_eq!(
        enabled.status.code(),
        Some(0),
        "OCR failed: {}",
        String::from_utf8_lossy(&enabled.stderr)
    );

    let plain_content = content(&plain, 1)?;
    let plain_text = String::from_utf8_lossy(&plain_content);
    assert!(
        !plain_text.contains("3 Tr"),
        "disabled OCR must add no text layer"
    );
    let searched_content = content(&searched, 1)?;
    let searched_text = String::from_utf8_lossy(&searched_content);
    assert!(
        searched_text.contains("3 Tr"),
        "enabled OCR must add a text layer"
    );
    let doc = PdfEngine::new().open(&searched, None)?;
    assert!(
        doc.page_has_text(1)?,
        "searchable PDF must carry a text layer"
    );
    let found = doc.find_text_region(1, "HELLO")?;
    assert!(found.is_some(), "expected word HELLO was not searchable");
    Ok(())
}
