//! End-to-end tests for the virtual-printer job pipeline: PDF and text
//! jobs through the engine, option handling, collision-safe atomic
//! output, hostile input, spool watching, and the helper binary.

#![allow(missing_docs)]

use std::error::Error;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mpdfu_conversion::printer::{
    ColorMode, Orientation, PrintJobOptions, PrintScaling, PrinterPaper, options_from_cups_argv,
    process_job_bytes, process_job_file, process_watch_dir_once,
};
use mpdfu_engine::{Document, PdfEngine, RenderOptions};

type TestResult<T> = Result<T, Box<dyn Error>>;

fn approx(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= 1.5
}

/// Build a one-page PDF by hand (correct xref) with a red rectangle and
/// a line of text, so raster paths have colour content to convert.
fn make_pdf(width: i64, height: i64, title: &str, text: &str) -> Vec<u8> {
    let y = height - 92;
    let content =
        format!("1 0 0 rg 100 100 200 80 re f 0 g BT /F1 24 Tf 100 {y} Td ({text}) Tj ET");
    let bodies: Vec<String> = vec![
        format!("<< /Title ({title}) /Producer (printer tests) >>"),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_owned(),
        format!(
            "<< /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 {width} {height}] /Resources << /Font << /F1 2 0 R >> >> >>"
        ),
        format!("<< /Type /Page /Parent 3 0 R /MediaBox [0 0 {width} {height}] /Contents 5 0 R >>"),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Catalog /Pages 3 0 R >>".to_owned(),
    ];
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref_start = out.len();
    let size = bodies.len() + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(b"trailer\n");
    out.extend_from_slice(
        format!("<< /Size {size} /Root 6 0 R /Info 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n")
            .as_bytes(),
    );
    out
}

/// Build a valid multi-page PDF whose pages have the given sizes.
fn make_pdf_with_sizes(sizes: &[(i64, i64)]) -> Vec<u8> {
    let font_id = 2_u32;
    let pages_id = 3_u32;
    let first_page_id = 4_u32;
    let mut bodies: Vec<String> = vec![
        "<< /Title (Mixed Sizes) /Producer (printer tests) >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_owned(),
    ];
    let mut page_ids: Vec<u32> = Vec::new();
    let mut page_bodies: Vec<String> = Vec::new();
    let mut content_bodies: Vec<String> = Vec::new();
    for (index, (width, height)) in sizes.iter().enumerate() {
        let page_obj = first_page_id + 2 * u32::try_from(index).unwrap_or(0);
        let content_id = page_obj + 1;
        page_ids.push(page_obj);
        let content = format!(
            "0 g BT /F1 18 Tf 50 {} Td (Page {}) Tj ET",
            height - 60,
            index + 1
        );
        page_bodies.push(format!(
            "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {width} {height}] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        content_bodies.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    bodies.push(format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        page_ids.len()
    ));
    for (page, content) in page_bodies.into_iter().zip(content_bodies) {
        bodies.push(page);
        bodies.push(content);
    }
    let catalog_id = first_page_id + 2 * u32::try_from(sizes.len()).unwrap_or(0);
    bodies.push(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>"));
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref_start = out.len();
    let size = bodies.len() + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(b"trailer\n");
    out.extend_from_slice(
        format!(
            "<< /Size {size} /Root {catalog_id} 0 R /Info 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

fn inspect(path: &Path) -> TestResult<mpdfu_engine::DocumentInfo> {
    let engine = PdfEngine::new();
    Ok(engine.inspect_document(path)?)
}

fn rendered_pixels(path: &Path) -> TestResult<Vec<u8>> {
    let doc = Document::open(path, None)?;
    let rendered = doc.render_page(1, &RenderOptions::new(72.0))?;
    Ok(rendered.rgba8)
}

fn has_red_pixel(pixels: &[u8]) -> bool {
    pixels
        .chunks_exact(4)
        .any(|px| px[0] > 150 && px[1] < 100 && px[2] < 100)
}

fn all_gray_and_has_dark(pixels: &[u8]) -> bool {
    let gray = pixels
        .chunks_exact(4)
        .all(|px| px[0] == px[1] && px[1] == px[2]);
    let dark = pixels.chunks_exact(4).any(|px| px[0] < 100);
    gray && dark
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn pdf_files(dir: &Path) -> TestResult<Vec<PathBuf>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "pdf") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn options_with(title: &str) -> PrintJobOptions {
    PrintJobOptions {
        title: Some(title.to_owned()),
        ..PrintJobOptions::default()
    }
}

#[test]
fn pdf_job_is_preserved_when_options_match() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let job = make_pdf(612, 792, "Source Title", "Hello Printer");
    let outcome = process_job_bytes(&job, &options_with("Report"), &out)?;
    assert_eq!(outcome.format.as_str(), "pdf");
    assert_eq!(outcome.pages, 1);
    assert!(
        outcome.warnings.is_empty(),
        "preserve path warns: {:?}",
        outcome.warnings
    );
    assert_eq!(outcome.outputs.len(), 1);
    assert_eq!(
        outcome.outputs[0].file_name().and_then(|n| n.to_str()),
        Some("Report.pdf")
    );
    let info = inspect(&outcome.outputs[0])?;
    assert_eq!(info.page_count, 1);
    assert!(approx(info.pages[0].width_points, 612.0));
    assert!(approx(info.pages[0].height_points, 792.0));
    // The preserved copy keeps the source document metadata.
    assert_eq!(info.metadata.title.as_deref(), Some("Source Title"));
    Ok(())
}

#[test]
fn mixed_page_sizes_are_preserved_without_requested_geometry() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let job = make_pdf_with_sizes(&[(612, 792), (200, 300)]);
    let outcome = process_job_bytes(&job, &options_with("Mixed"), &out)?;
    assert!(
        outcome.warnings.is_empty(),
        "preserve path warns: {:?}",
        outcome.warnings
    );
    let info = inspect(&outcome.outputs[0])?;
    assert_eq!(info.page_count, 2);
    assert!(approx(info.pages[0].width_points, 612.0));
    assert!(approx(info.pages[0].height_points, 792.0));
    assert!(approx(info.pages[1].width_points, 200.0));
    assert!(approx(info.pages[1].height_points, 300.0));
    Ok(())
}

#[test]
fn pdf_job_rasterises_for_a4_landscape_grayscale_scaling() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let job = make_pdf(612, 792, "Colour Source", "Hello Printer");
    let options = PrintJobOptions {
        paper: Some(PrinterPaper::A4),
        orientation: Some(Orientation::Landscape),
        scaling: PrintScaling::Percent(50.0),
        color: ColorMode::Grayscale,
        title: Some("Gray Job".to_owned()),
        ..PrintJobOptions::default()
    };
    let outcome = process_job_bytes(&job, &options, &out)?;
    assert_eq!(outcome.pages, 1);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("rasterised")),
        "expected a rasterisation warning: {:?}",
        outcome.warnings
    );
    let info = inspect(&outcome.outputs[0])?;
    assert!(
        approx(info.pages[0].width_points, 842.0),
        "width {}",
        info.pages[0].width_points
    );
    assert!(
        approx(info.pages[0].height_points, 595.0),
        "height {}",
        info.pages[0].height_points
    );
    let pixels = rendered_pixels(&outcome.outputs[0])?;
    assert!(
        all_gray_and_has_dark(&pixels),
        "expected grayscale pixels with dark content"
    );
    Ok(())
}

#[test]
fn pdf_job_color_is_kept_when_only_paper_changes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let job = make_pdf(612, 792, "Colour Source", "Hello Printer");
    let options = PrintJobOptions {
        paper: Some(PrinterPaper::A4),
        title: Some("Colour Job".to_owned()),
        ..PrintJobOptions::default()
    };
    let outcome = process_job_bytes(&job, &options, &out)?;
    let info = inspect(&outcome.outputs[0])?;
    assert!(approx(info.pages[0].width_points, 595.0));
    assert!(approx(info.pages[0].height_points, 842.0));
    let pixels = rendered_pixels(&outcome.outputs[0])?;
    assert!(
        has_red_pixel(&pixels),
        "expected the red rectangle to stay red"
    );
    Ok(())
}

#[test]
fn pdf_job_fit_to_page_scales_onto_the_sheet() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let job = make_pdf(612, 792, "Fit Source", "Hello Printer");
    let options = PrintJobOptions {
        paper: Some(PrinterPaper::A4),
        scaling: PrintScaling::FitToPage,
        title: Some("Fit Job".to_owned()),
        ..PrintJobOptions::default()
    };
    let outcome = process_job_bytes(&job, &options, &out)?;
    let info = inspect(&outcome.outputs[0])?;
    assert!(approx(info.pages[0].width_points, 595.0));
    assert!(approx(info.pages[0].height_points, 842.0));
    assert!(has_red_pixel(&rendered_pixels(&outcome.outputs[0])?));
    Ok(())
}

#[test]
fn text_job_wraps_paginates_and_keeps_content() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let long_line = "printer-".repeat(60);
    let text = format!("short line\n{long_line}\nlast line\n");
    let options = PrintJobOptions {
        paper: Some(PrinterPaper::Custom {
            width_points: 200.0,
            height_points: 200.0,
        }),
        title: Some("Notes".to_owned()),
        ..PrintJobOptions::default()
    };
    let outcome = process_job_bytes(text.as_bytes(), &options, &out)?;
    assert_eq!(outcome.format.as_str(), "text");
    assert!(
        outcome.pages >= 2,
        "expected pagination, got {} page(s)",
        outcome.pages
    );
    let info = inspect(&outcome.outputs[0])?;
    assert_eq!(info.page_count, outcome.pages);
    assert!(approx(info.pages[0].width_points, 200.0));
    let bytes = std::fs::read(&outcome.outputs[0])?;
    assert!(contains_bytes(&bytes, b"short line"));
    assert!(contains_bytes(&bytes, b"last line"));
    Ok(())
}

#[test]
fn collisions_and_copies_never_overwrite() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out)?;
    let sentinel = out.join("Report.pdf");
    std::fs::write(&sentinel, b"keep me")?;
    let options = PrintJobOptions {
        copies: 2,
        title: Some("Report".to_owned()),
        ..PrintJobOptions::default()
    };
    let outcome = process_job_bytes(b"hello copies\n", &options, &out)?;
    assert_eq!(outcome.outputs.len(), 2);
    assert_eq!(std::fs::read(&sentinel)?, b"keep me");
    let names: Vec<String> = outcome
        .outputs
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        names,
        vec!["Report-2.pdf".to_owned(), "Report-3.pdf".to_owned()]
    );
    for output in &outcome.outputs {
        assert_eq!(inspect(output)?.page_count, 1);
    }
    Ok(())
}

#[test]
fn output_write_failure_leaves_no_partial_pdf() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    // A file where the output directory should be makes every write fail.
    let out = dir.path().join("blocked");
    std::fs::write(&out, b"not a directory")?;
    let result = process_job_bytes(b"hello\n", &options_with("Blocked"), &out);
    assert!(result.is_err());
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 9, "{err}");
    }
    assert_eq!(std::fs::read(&out)?, b"not a directory");
    let entries: Vec<_> = std::fs::read_dir(dir.path())?.collect::<Result<Vec<_>, _>>()?;
    assert_eq!(entries.len(), 1, "a temp or partial file was left behind");
    Ok(())
}

#[test]
fn unsupported_and_corrupt_jobs_leave_no_pdf() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let cases: Vec<(&[u8], &str)> = vec![
        (b"%!PS-Adobe-3.0\n%%Title: demo\nshowpage\n", "postscript"),
        (&[0_u8, 0xff, 0xfe, 0x01, 0x02], "binary"),
        (b"", "empty"),
        (b"%PDF-1.7 garbage trailing", "malformed pdf"),
        (b"%!PS-Adobe-3.0", "postscript"),
    ];
    for (job, label) in cases {
        let (job, _label) = (job, label);
        let result = process_job_bytes(job, &options_with("Bad Job"), &out);
        assert!(result.is_err(), "job {label} must fail");
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 5, "job {label}: {err}");
        }
        assert!(
            pdf_files(&out)?.is_empty(),
            "job {label} left output behind"
        );
    }
    Ok(())
}

#[test]
fn invalid_options_fail_with_usage_and_no_output() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let bad_copies = PrintJobOptions {
        copies: 0,
        title: Some("Bad".to_owned()),
        ..PrintJobOptions::default()
    };
    let result = process_job_bytes(b"hello\n", &bad_copies, &out);
    assert!(result.is_err());
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 2);
    }
    let bad_scale = PrintJobOptions {
        scaling: PrintScaling::Percent(999.0),
        title: Some("Bad".to_owned()),
        ..PrintJobOptions::default()
    };
    let result = process_job_bytes(b"hello\n", &bad_scale, &out);
    assert!(result.is_err());
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 2);
    }
    assert!(pdf_files(&out)?.is_empty());
    Ok(())
}

#[test]
fn malicious_title_and_text_stay_data() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let hostile_title = "../../evil $(touch pwned) `id`";
    let hostile_text = "literal $(touch pwned) ; rm -rf /\nsecond line\n";
    let outcome = process_job_bytes(hostile_text.as_bytes(), &options_with(hostile_title), &out)?;
    assert_eq!(outcome.outputs.len(), 1);
    let output = &outcome.outputs[0];
    assert_eq!(output.parent(), Some(out.as_path()));
    let name = output
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert!(!name.contains('/'), "name {name} contains a separator");
    assert!(!name.contains('\\'), "name {name} contains a separator");
    assert!(!dir.path().join("pwned").exists());
    assert!(!out.join("pwned").exists());
    // The hostile text is literal page content, not executed.
    let bytes = std::fs::read(output)?;
    assert!(contains_bytes(&bytes, b"literal"));
    Ok(())
}

#[test]
fn job_file_uses_file_stem_as_title() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let job_path = dir.path().join("Quarterly Report.txt");
    std::fs::write(&job_path, b"quarterly text\n")?;
    let out = dir.path().join("out");
    let outcome = process_job_file(&job_path, &PrintJobOptions::default(), &out)?;
    assert_eq!(
        outcome.outputs[0].file_name().and_then(|n| n.to_str()),
        Some("Quarterly Report.pdf")
    );
    let missing = dir.path().join("missing-job.pdf");
    let result = process_job_file(&missing, &PrintJobOptions::default(), &out);
    assert!(result.is_err());
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 3);
    }
    Ok(())
}

#[test]
fn watch_dir_processes_good_jobs_and_keeps_bad_ones() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spool = dir.path().join("spool");
    let out = dir.path().join("out");
    std::fs::create_dir_all(&spool)?;
    std::fs::write(spool.join("current.pdf"), b"spooled text job\n")?;
    let pass = process_watch_dir_once(&spool, &PrintJobOptions::default(), &out)?;
    assert_eq!(pass.processed.len(), 1);
    assert!(pass.failures.is_empty());
    assert_eq!(
        pass.processed[0].outputs[0]
            .file_name()
            .and_then(|n| n.to_str()),
        Some("print-job.pdf")
    );
    assert!(
        !spool.join("current.pdf").exists(),
        "spool file must be consumed"
    );

    std::fs::write(spool.join("bad.pdf"), b"%!PS-Adobe-3.0\n")?;
    let pass = process_watch_dir_once(&spool, &PrintJobOptions::default(), &out)?;
    assert!(pass.processed.is_empty());
    assert_eq!(pass.failures.len(), 1);
    assert!(
        spool.join("bad.pdf").exists(),
        "failed spool file stays for inspection"
    );
    assert_eq!(pdf_files(&out)?.len(), 1);
    Ok(())
}

#[test]
fn cups_argv_maps_to_options() -> TestResult<()> {
    // CUPS calls a backend as: job-id user title copies options [file].
    let args: Vec<String> = [
        "42",
        "alice",
        "My Document",
        "3",
        "media=A4 ColorModel=Gray orientation-requested=4",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let (options, source) = options_from_cups_argv(&args)?;
    assert_eq!(options.copies, 3);
    assert_eq!(options.paper, Some(PrinterPaper::A4));
    assert_eq!(options.color, ColorMode::Grayscale);
    assert_eq!(options.orientation, Some(Orientation::Landscape));
    assert_eq!(options.title.as_deref(), Some("My Document"));
    assert_eq!(options.user.as_deref(), Some("alice"));
    assert_eq!(options.job_id.as_deref(), Some("42"));
    assert!(source.is_none());

    let with_file: Vec<String> = args
        .iter()
        .cloned()
        .chain(std::iter::once("/tmp/job.pdf".to_owned()))
        .collect();
    let (_options, source) = options_from_cups_argv(&with_file)?;
    assert_eq!(source, Some(PathBuf::from("/tmp/job.pdf")));

    let short = options_from_cups_argv(&args[..3]);
    assert!(short.is_err());
    if let Err(err) = short {
        assert_eq!(err.exit_code(), 2);
    }
    let mut bad_copies = args.clone();
    bad_copies[3] = "many".to_owned();
    let result = options_from_cups_argv(&bad_copies);
    assert!(result.is_err());
    if let Err(err) = result {
        assert_eq!(err.exit_code(), 2);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helper binary contract
// ---------------------------------------------------------------------------

struct CliRun {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_printer(args: &[&str], stdin_bytes: Option<&[u8]>) -> TestResult<CliRun> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mpdfu-printer"));
    command
        .args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    if let Some(bytes) = stdin_bytes {
        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(bytes)?;
        }
    }
    let output = child.wait_with_output()?;
    Ok(CliRun {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

#[test]
fn binary_help_and_version_exit_zero() -> TestResult<()> {
    let help = run_printer(&["--help"], None)?;
    assert_eq!(help.code, 0, "stderr: {}", help.stderr);
    assert!(help.stdout.contains("Usage:"));
    let version = run_printer(&["--version"], None)?;
    assert_eq!(version.code, 0);
    assert!(version.stdout.contains("mpdfu-printer"));
    Ok(())
}

#[test]
fn binary_usage_and_missing_input_exit_codes() -> TestResult<()> {
    let unknown = run_printer(&["--frobnicate"], None)?;
    assert_eq!(unknown.code, 2, "stderr: {}", unknown.stderr);
    let missing = run_printer(&["/definitely/not/here.pdf"], None)?;
    assert_eq!(missing.code, 3, "stderr: {}", missing.stderr);
    let no_values = run_printer(&["--paper"], None)?;
    assert_eq!(no_values.code, 2, "stderr: {}", no_values.stderr);
    let once_without_watch = run_printer(&["--once"], None)?;
    assert_eq!(
        once_without_watch.code, 2,
        "stderr: {}",
        once_without_watch.stderr
    );
    Ok(())
}

#[test]
fn binary_watch_once_processes_a_stable_spool_file() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spool = dir.path().join("spool");
    let out = dir.path().join("out");
    std::fs::create_dir_all(&spool)?;
    std::fs::write(spool.join("current.pdf"), b"watched text job\n")?;
    let run = run_printer(
        &[
            "--watch-dir",
            spool.to_str().unwrap_or_default(),
            "--out-dir",
            out.to_str().unwrap_or_default(),
            "--once",
            "--stable-polls",
            "1",
        ],
        None,
    )?;
    assert_eq!(run.code, 0, "stdout: {} stderr: {}", run.stdout, run.stderr);
    assert!(
        !spool.join("current.pdf").exists(),
        "spool file must be consumed"
    );
    assert!(out.join("print-job.pdf").exists());
    Ok(())
}

#[test]
fn binary_text_job_from_stdin() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let run = run_printer(
        &[
            "--out-dir",
            out.to_str().unwrap_or_default(),
            "--title",
            "Cli Job",
            "--paper",
            "A4",
            "--orientation",
            "landscape",
            "-",
        ],
        Some(b"hello from the cli helper\n"),
    )?;
    assert_eq!(run.code, 0, "stdout: {} stderr: {}", run.stdout, run.stderr);
    let output_path = out.join("Cli Job.pdf");
    assert!(output_path.exists());
    let info = inspect(&output_path)?;
    assert!(approx(info.pages[0].width_points, 842.0));
    assert!(approx(info.pages[0].height_points, 595.0));
    Ok(())
}

#[test]
fn binary_rejects_postscript_from_stdin() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out)?;
    let run = run_printer(
        &["--out-dir", out.to_str().unwrap_or_default(), "-"],
        Some(b"%!PS-Adobe-3.0\nshowpage\n"),
    )?;
    assert_eq!(run.code, 5, "stdout: {} stderr: {}", run.stdout, run.stderr);
    assert!(run.stderr.contains("PostScript"));
    assert!(pdf_files(&out)?.is_empty());
    Ok(())
}

#[test]
fn binary_cups_backend_reads_stdin_job() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("out");
    let run = run_printer(
        &[
            "--out-dir",
            out.to_str().unwrap_or_default(),
            "--cups-backend",
            "7",
            "alice",
            "CUPS Title",
            "1",
            "media=A4 ColorModel=Gray",
        ],
        Some(b"cups backend text\n"),
    )?;
    assert_eq!(run.code, 0, "stdout: {} stderr: {}", run.stdout, run.stderr);
    assert!(out.join("CUPS Title.pdf").exists());
    let short = run_printer(&["--cups-backend", "only-one"], None)?;
    assert_eq!(short.code, 2, "stderr: {}", short.stderr);
    Ok(())
}

#[test]
fn binary_file_job_and_options_string() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let job = make_pdf(612, 792, "File Source", "Hello Printer");
    let job_path = dir.path().join("incoming.pdf");
    std::fs::write(&job_path, &job)?;
    let out = dir.path().join("out");
    let run = run_printer(
        &[
            "--out-dir",
            out.to_str().unwrap_or_default(),
            "--options",
            "media=A4 orientation=portrait ColorModel=Color",
            job_path.to_str().unwrap_or_default(),
        ],
        None,
    )?;
    assert_eq!(run.code, 0, "stdout: {} stderr: {}", run.stdout, run.stderr);
    // Title falls back to the job file stem.
    let info = inspect(&out.join("incoming.pdf"))?;
    assert!(approx(info.pages[0].width_points, 595.0));
    assert!(approx(info.pages[0].height_points, 842.0));
    Ok(())
}
