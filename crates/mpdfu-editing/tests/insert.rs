//! End-to-end tests of the Insert tools on generated fixtures.
//!
//! Every fixture is built at test time with `lopdf`/`image` in an isolated
//! temp directory - no committed binary documents and no third-party
//! content. Tests reopen outputs and assert on the actual document
//! structure (page order, content operators, annotation dictionaries),
//! never on the implementation's own report alone.

mod support;

use std::path::{Path, PathBuf};

use mpdfu_editing::insert::controller::InsertForm;
use mpdfu_editing::insert::model::{
    FlattenSettings, HeaderFooterSettings, InsertImageSettings, InsertJob, InsertLinkSettings,
    InsertOperation, InsertPagesSettings, InsertPosition, InsertTool, NoopInsertObserver,
    PageNumberSettings, WatermarkSettings,
};
use mpdfu_editing::insert::ops::execute_job_with_clock;
use mpdfu_editing::insert::text::FixedClock;
use mpdfu_engine::{Document, PdfEngine, TextPreset};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, OperationContext};
use support::{DocSpec, PageSpec, TestResult, build_document, doc_bytes, encrypt_bytes, write_in};

/// Deterministic context writing into `dir` with an optional password.
fn context(dir: &Path, password: Option<&str>) -> OperationContext {
    let mut context = OperationContext {
        out_dir: Some(dir.to_path_buf()),
        deterministic: true,
        ..OperationContext::new()
    };
    if let Some(password) = password {
        context.password = Some(Secret::from_text(password));
    }
    context
}

/// Run a job synchronously with the fixed clock and no observer.
fn run(
    job: &InsertJob,
    context: &OperationContext,
) -> mpdfu_runtime::Result<mpdfu_editing::insert::model::InsertOutcome> {
    execute_job_with_clock(
        job,
        context,
        &FixedClock::deterministic(),
        &mut NoopInsertObserver,
    )
}

/// Build a fixture with optional document title and write it into `dir`.
fn fixture(
    dir: &Path,
    name: &str,
    pages: Vec<PageSpec>,
    title: Option<&str>,
) -> TestResult<PathBuf> {
    let mut document = build_document(&DocSpec::with_pages(pages))?;
    if let Some(title) = title {
        let info = document.add_object(support::dict(&[("Title", support::str_obj(title))]));
        document.trailer.set("Info", lopdf::Object::Reference(info));
    }
    let bytes = doc_bytes(&mut document)?;
    write_in(dir, name, &bytes)
}

/// A fixture whose pages each draw one marker text.
fn marked(dir: &Path, name: &str, markers: &[&str]) -> TestResult<PathBuf> {
    let pages = markers
        .iter()
        .map(|marker| PageSpec::new().text(40.0, 700.0, marker))
        .collect();
    fixture(dir, name, pages, None)
}

/// Raw page content of an output file, read back with the parser.
fn page_content(path: &Path, page: u32) -> TestResult<String> {
    let document = lopdf::Document::load(path)?;
    let page_id = document
        .get_pages()
        .get(&page)
        .copied()
        .ok_or_else(|| format!("page {page} missing from {}", path.display()))?;
    let bytes = document.get_page_content(page_id)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Every page's content, in order.
fn all_page_contents(path: &Path) -> TestResult<Vec<String>> {
    let document = lopdf::Document::load(path)?;
    let mut out = Vec::new();
    for page in 1..=u32::try_from(document.get_pages().len()).unwrap_or(0) {
        out.push(page_content(path, page)?);
    }
    Ok(out)
}

/// Annotation subtypes of an output file via the engine inspection.
fn annotation_subtypes(path: &Path) -> TestResult<Vec<String>> {
    let engine = PdfEngine::new();
    let document = engine.open(path, None)?;
    Ok(document
        .inspect()
        .annotations
        .into_iter()
        .map(|annotation| annotation.subtype)
        .collect())
}

/// A small valid PNG written with the image decoder's writer.
fn write_png(path: &Path) -> TestResult<()> {
    let mut image = image::RgbaImage::new(4, 2);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        *pixel = image::Rgba([u8::try_from(x * 40)?, u8::try_from(y * 80)?, 200, 255]);
    }
    image.save(path)?;
    Ok(())
}

#[test]
fn watermark_targets_only_the_selected_pages() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "input.pdf", &["one", "two", "three"])?;
    let out = tempfile::tempdir()?;
    let settings = WatermarkSettings {
        pages: Some("2".to_owned()),
        ..WatermarkSettings::text("DRAFT")
    };
    let job = InsertJob::new(&input, InsertOperation::Watermark(settings));
    let outcome = run(&job, &context(out.path(), None))?;
    assert_eq!(outcome.outputs.len(), 1);
    let output = &outcome.outputs[0];
    assert_eq!(
        output.file_name().and_then(std::ffi::OsStr::to_str),
        Some("input-watermark.pdf")
    );
    let page1 = page_content(output, 1)?;
    let page2 = page_content(output, 2)?;
    let page3 = page_content(output, 3)?;
    assert!(!page1.contains("DRAFT"), "page 1 must be untouched");
    assert!(
        page2.contains("(DRAFT) Tj"),
        "page 2 must carry the watermark"
    );
    assert!(!page3.contains("DRAFT"), "page 3 must be untouched");
    assert!(
        page2.contains("/MPF0"),
        "the standard font resource must exist"
    );
    Ok(())
}

#[test]
fn header_footer_expands_placeholders_per_page() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = fixture(
        dir.path(),
        "report.pdf",
        vec![PageSpec::new(), PageSpec::new(), PageSpec::new()],
        Some("Quarterly Report"),
    )?;
    let out = tempfile::tempdir()?;
    let settings = HeaderFooterSettings {
        header: Some("{filename} p{page}/{pages} {date}".to_owned()),
        footer: Some("title={title}".to_owned()),
        pages: Some("1-2".to_owned()),
        ..HeaderFooterSettings::default()
    };
    let job = InsertJob::new(&input, InsertOperation::HeaderFooter(settings));
    run(&job, &context(out.path(), None))?;
    let output = out.path().join("report-header-footer.pdf");
    let contents = all_page_contents(&output)?;
    assert!(
        contents[0].contains("report.pdf p1/3 2000-01-01"),
        "{}",
        contents[0]
    );
    assert!(
        contents[0].contains("title=Quarterly Report"),
        "{}",
        contents[0]
    );
    assert!(contents[1].contains("report.pdf p2/3 2000-01-01"));
    assert!(
        !contents[2].contains("report.pdf"),
        "range must stop after page 2"
    );
    assert!(
        !contents[2].contains("title="),
        "range must stop after page 2"
    );
    Ok(())
}

#[test]
fn page_numbers_honour_format_start_and_range() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "numbered.pdf", &["a", "b", "c"])?;
    let out = tempfile::tempdir()?;
    let settings = PageNumberSettings {
        format: "N {page} of {pages}".to_owned(),
        start: 5,
        pages: Some("2-3".to_owned()),
        position: TextPreset::BottomCenter,
        ..PageNumberSettings::default()
    };
    let job = InsertJob::new(&input, InsertOperation::PageNumbers(settings));
    run(&job, &context(out.path(), None))?;
    let output = out.path().join("numbered-page-numbers.pdf");
    let contents = all_page_contents(&output)?;
    assert!(!contents[0].contains("N 5"), "page 1 is outside the range");
    assert!(contents[1].contains("(N 6 of 7) Tj"), "{}", contents[1]);
    assert!(contents[2].contains("(N 7 of 7) Tj"), "{}", contents[2]);
    Ok(())
}

#[test]
fn insert_pages_orders_at_start_middle_and_end() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let target = marked(dir.path(), "target.pdf", &["A", "B"])?;
    let source = marked(dir.path(), "source.pdf", &["X", "Y", "Z"])?;
    let cases = [
        (InsertPosition::Start, "X", "Y", "A"),
        (InsertPosition::After { page: 1 }, "A", "X", "Y"),
        (InsertPosition::End, "A", "B", "X"),
    ];
    for (index, (position, first, second, third)) in cases.iter().enumerate() {
        let out = tempfile::tempdir()?;
        let settings = InsertPagesSettings {
            source: source.clone(),
            source_pages: Some("1-2".to_owned()),
            position: *position,
        };
        let job = InsertJob::new(&target, InsertOperation::InsertPages(settings));
        run(&job, &context(out.path(), None))?;
        let output = out.path().join("target-insert.pdf");
        let contents = all_page_contents(&output)?;
        assert_eq!(contents.len(), 4, "case {index}");
        assert!(contents[0].contains(first), "case {index}: {}", contents[0]);
        assert!(
            contents[1].contains(second),
            "case {index}: {}",
            contents[1]
        );
        assert!(contents[2].contains(third), "case {index}: {}", contents[2]);
    }
    Ok(())
}

#[test]
fn insert_image_adds_an_xobject_on_selected_pages() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "photo-input.pdf", &["a", "b"])?;
    let png = dir.path().join("pixel.png");
    write_png(&png)?;
    let out = tempfile::tempdir()?;
    let settings = InsertImageSettings {
        image: png,
        pages: Some("2".to_owned()),
        width: Some(100.0),
        ..InsertImageSettings::default()
    };
    let job = InsertJob::new(&input, InsertOperation::InsertImage(settings));
    run(&job, &context(out.path(), None))?;
    let output = out.path().join("photo-input-insert.pdf");
    let page1 = page_content(&output, 1)?;
    let page2 = page_content(&output, 2)?;
    assert!(!page1.contains("MPIm0"), "page 1 must not get the image");
    assert!(page2.contains("/MPIm0 Do"), "page 2 must draw the image");
    assert!(page2.contains("100 0 0"), "width must be honoured");
    Ok(())
}

#[test]
fn inserted_links_are_clickable_and_flatten_removes_them() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "links.pdf", &["click me"])?;
    let settings = InsertLinkSettings {
        url: "https://example.com/docs".to_owned(),
        region: Some(mpdfu_engine::PageBox {
            x1: 20.0,
            y1: 690.0,
            x2: 120.0,
            y2: 720.0,
        }),
        ..InsertLinkSettings::default()
    };
    let out = tempfile::tempdir()?;
    let job = InsertJob::new(&input, InsertOperation::InsertLink(settings.clone()));
    run(&job, &context(out.path(), None))?;
    let output = out.path().join("links-insert.pdf");
    assert_eq!(annotation_subtypes(&output)?, vec!["Link".to_owned()]);
    let reopened = PdfEngine::new().open(&output, None)?;
    assert!(
        reopened
            .inspect()
            .annotations
            .iter()
            .all(|annotation| annotation.subtype == "Link")
    );
    // The link dictionary carries the URI action.
    let raw = lopdf::Document::load(&output)?;
    let has_uri = raw.objects.values().any(|object| match object {
        lopdf::Object::Dictionary(dict) => dict
            .get(b"A")
            .ok()
            .and_then(|action| action.as_dict().ok())
            .is_some_and(|action| action.get(b"URI").is_ok()),
        _ => false,
    });
    assert!(has_uri, "the link must carry a URI action");

    let out_flat = tempfile::tempdir()?;
    let flattened = InsertJob::new(
        &input,
        InsertOperation::InsertLink(InsertLinkSettings {
            flatten: true,
            ..settings
        }),
    );
    run(&flattened, &context(out_flat.path(), None))?;
    let flat_output = out_flat.path().join("links-insert.pdf");
    assert!(
        annotation_subtypes(&flat_output)?.is_empty(),
        "flattened links must leave no annotations"
    );
    assert!(
        page_content(&flat_output, 1)?.contains(" Do"),
        "the border appearance must be baked into the content"
    );
    Ok(())
}

#[test]
fn standalone_flatten_bakes_links_and_keeps_forms_working() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "to-flatten.pdf", &["target"])?;
    let linked = tempfile::tempdir()?;
    let link_job = InsertJob::new(
        &input,
        InsertOperation::InsertLink(InsertLinkSettings {
            url: "https://example.com".to_owned(),
            region: Some(mpdfu_engine::PageBox {
                x1: 10.0,
                y1: 700.0,
                x2: 100.0,
                y2: 720.0,
            }),
            ..InsertLinkSettings::default()
        }),
    );
    run(&link_job, &context(linked.path(), None))?;
    let linked_output = linked.path().join("to-flatten-insert.pdf");
    assert_eq!(annotation_subtypes(&linked_output)?.len(), 1);

    let out = tempfile::tempdir()?;
    let flatten_job = InsertJob::new(
        &linked_output,
        InsertOperation::Flatten(FlattenSettings::all()),
    );
    run(&flatten_job, &context(out.path(), None))?;
    let output = out.path().join("to-flatten-insert-flatten.pdf");
    assert!(annotation_subtypes(&output)?.is_empty());
    assert!(page_content(&output, 1)?.contains(" Do"));
    Ok(())
}

#[test]
fn a_batch_of_ten_documents_gets_identical_settings() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut inputs = Vec::new();
    for index in 0..10 {
        inputs.push(marked(
            dir.path(),
            &format!("batch-{index}.pdf"),
            &["batch page"],
        )?);
    }
    let out = tempfile::tempdir()?;
    let job = InsertJob::batch(
        inputs,
        InsertOperation::Watermark(WatermarkSettings::text("BATCH")),
    );
    let outcome = run(&job, &context(out.path(), None))?;
    assert_eq!(outcome.outputs.len(), 10);
    for output in &outcome.outputs {
        assert!(output.is_file(), "{} must exist", output.display());
        assert!(page_content(output, 1)?.contains("(BATCH) Tj"));
    }
    Ok(())
}

#[test]
fn outputs_are_deterministic_and_collisions_are_refused() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "deterministic.pdf", &["page"])?;
    let out = tempfile::tempdir()?;
    let job = InsertJob::new(
        &input,
        InsertOperation::Watermark(WatermarkSettings::text("SAME")),
    );
    let context = context(out.path(), None);
    run(&job, &context)?;
    let output = out.path().join("deterministic-watermark.pdf");
    let first = std::fs::read(&output)?;
    // Second run without overwrite refuses to replace the output.
    let err = run(&job, &context)
        .err()
        .ok_or("collision must be refused")?;
    assert_eq!(err.exit_code(), 6);
    assert_eq!(
        std::fs::read(&output)?,
        first,
        "refused run changes nothing"
    );
    // With overwrite the bytes are identical (deterministic output).
    let overwriting = OperationContext {
        overwrite: true,
        ..context
    };
    run(&job, &overwriting)?;
    assert_eq!(std::fs::read(&output)?, first);
    Ok(())
}

#[test]
fn dry_run_writes_nothing_and_inputs_are_never_modified() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "safe.pdf", &["page"])?;
    let input_bytes = std::fs::read(&input)?;
    let out = tempfile::tempdir()?;
    let job = InsertJob::new(
        &input,
        InsertOperation::HeaderFooter(HeaderFooterSettings::footer("{page}/{pages}")),
    );
    let dry = OperationContext {
        dry_run: true,
        ..context(out.path(), None)
    };
    let outcome = run(&job, &dry)?;
    assert!(outcome.planned);
    assert_eq!(outcome.outputs.len(), 1);
    assert!(!outcome.outputs[0].exists(), "dry run writes nothing");
    assert_eq!(std::fs::read(&input)?, input_bytes, "input untouched");

    run(&job, &context(out.path(), None))?;
    assert!(out.path().join("safe-header-footer.pdf").is_file());
    assert_eq!(std::fs::read(&input)?, input_bytes, "input untouched");
    Ok(())
}

#[test]
fn encrypted_inputs_need_the_password_and_save_unencrypted_with_a_warning() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut document = build_document(&DocSpec::with_pages(vec![PageSpec::new()]))?;
    let bytes = encrypt_bytes(&mut document, "owner-secret", "user-secret")?;
    let input = write_in(dir.path(), "protected.pdf", &bytes)?;

    let out = tempfile::tempdir()?;
    let job = InsertJob::new(
        &input,
        InsertOperation::Watermark(WatermarkSettings::text("LOCKED")),
    );
    let refused = run(&job, &context(out.path(), None))
        .err()
        .ok_or("password required")?;
    assert_eq!(refused.exit_code(), 4);
    let wrong = run(&job, &context(out.path(), Some("wrong-password")))
        .err()
        .ok_or("wrong password")?;
    assert_eq!(wrong.exit_code(), 4);

    let outcome = run(&job, &context(out.path(), Some("user-secret")))?;
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("not encrypted")),
        "the unencrypted-save warning must be reported: {:?}",
        outcome.warnings
    );
    let output = &outcome.outputs[0];
    let reopened = PdfEngine::new().open(output, None)?;
    assert!(!reopened.inspect().encryption.encrypted);
    Ok(())
}

#[test]
fn cancellation_before_a_document_writes_nothing() -> TestResult<()> {
    use mpdfu_editing::insert::model::InsertObserver;

    struct Cancelling;
    impl InsertObserver for Cancelling {
        fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
        fn is_cancelled(&self) -> bool {
            true
        }
    }

    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "cancel.pdf", &["page"])?;
    let out = tempfile::tempdir()?;
    let job = InsertJob::new(
        &input,
        InsertOperation::Watermark(WatermarkSettings::text("X")),
    );
    let context = context(out.path(), None);
    let err = execute_job_with_clock(
        &job,
        &context,
        &FixedClock::deterministic(),
        &mut Cancelling,
    )
    .err()
    .ok_or("must cancel")?;
    assert_eq!(err.exit_code(), 8);
    assert!(
        std::fs::read_dir(out.path())?.next().is_none(),
        "a cancelled run must leave no output"
    );
    Ok(())
}

#[test]
fn invalid_settings_are_usage_errors() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "usage.pdf", &["page"])?;
    let out = tempfile::tempdir()?;
    let context = context(out.path(), None);
    let cases = [
        InsertOperation::Watermark(WatermarkSettings::default()),
        InsertOperation::Watermark(WatermarkSettings {
            text: Some("both".to_owned()),
            image: Some(PathBuf::from("image.png")),
            ..WatermarkSettings::default()
        }),
        InsertOperation::Watermark(WatermarkSettings {
            opacity: 2.0,
            ..WatermarkSettings::text("bad opacity")
        }),
        InsertOperation::HeaderFooter(HeaderFooterSettings::default()),
        InsertOperation::PageNumbers(PageNumberSettings {
            start: 0,
            ..PageNumberSettings::default()
        }),
        InsertOperation::InsertLink(InsertLinkSettings {
            url: "javascript:alert(1)".to_owned(),
            region: Some(mpdfu_engine::PageBox {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
            }),
            ..InsertLinkSettings::default()
        }),
    ];
    for operation in cases {
        let job = InsertJob::new(&input, operation);
        let err = run(&job, &context).err().ok_or("must be rejected")?;
        assert_eq!(err.exit_code(), 2, "{err}");
    }
    // Out-of-range page selection is a usage error too.
    let job = InsertJob::new(
        &input,
        InsertOperation::Watermark(WatermarkSettings {
            pages: Some("9".to_owned()),
            ..WatermarkSettings::text("range")
        }),
    );
    assert_eq!(run(&job, &context).err().ok_or("must fail")?.exit_code(), 2);
    Ok(())
}

#[test]
fn gui_form_and_cli_dispatch_produce_equivalent_documents() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = marked(dir.path(), "equivalent.pdf", &["a", "b", "c"])?;

    // GUI path: the form builds the job and runs the shared executor.
    let gui_out = tempfile::tempdir()?;
    let form = InsertForm {
        tool: InsertTool::Watermark,
        inputs: input.display().to_string(),
        watermark_text: "SAME".to_owned(),
        watermark_position: TextPreset::TopRight,
        watermark_opacity: 0.5,
        ..InsertForm::default()
    };
    let gui_job = form.job()?;
    let gui_context = context(gui_out.path(), None);
    run(&gui_job, &gui_context)?;
    let gui_output = gui_out.path().join("equivalent-watermark.pdf");

    // CLI path: dispatch the same settings through the verb handler.
    let cli_out = tempfile::tempdir()?;
    let invocation = CommandInvocation::new(
        "watermark",
        vec![
            input.display().to_string(),
            "--text".to_owned(),
            "SAME".to_owned(),
            "--position".to_owned(),
            "top-right".to_owned(),
            "--opacity".to_owned(),
            "0.5".to_owned(),
        ],
        context(cli_out.path(), None),
    );
    mpdfu_editing::cli::dispatch(&invocation)?;
    let cli_output = cli_out.path().join("equivalent-watermark.pdf");

    let gui_bytes = std::fs::read(&gui_output)?;
    let cli_bytes = std::fs::read(&cli_output)?;
    assert_eq!(
        gui_bytes, cli_bytes,
        "GUI and CLI must produce identical deterministic bytes"
    );
    // Both reopen to the same structure.
    let gui_doc = Document::open_from_bytes(&gui_bytes, None)?;
    let cli_doc = Document::open_from_bytes(&cli_bytes, None)?;
    assert_eq!(gui_doc.inspect(), cli_doc.inspect());
    Ok(())
}
