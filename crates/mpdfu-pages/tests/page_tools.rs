//! End-to-end tests for the five page tools through the domain CLI
//! handlers, against generated fixtures in temp dirs.

mod support;

use std::path::Path;

use mpdfu_engine::{DocumentInfo, PdfEngine};
use mpdfu_pages::cli::dispatch;
use mpdfu_pages::controller::{FormInput, PagesForm};
use mpdfu_pages::ops::{ProgressObserver, execute_task};
use mpdfu_pages::options::{PageTask, SplitMode, SplitOptions, ToolOptions};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, MpdfuError, OperationContext};
use support::{
    DocSpec, PageSpec, TestResult, build_document, encrypt_bytes, write_fixture, write_in,
};

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn context() -> OperationContext {
    OperationContext::new()
}

fn run(
    verb: &str,
    args: Vec<String>,
    context: OperationContext,
) -> mpdfu_runtime::Result<CommandOutcome> {
    dispatch(&CommandInvocation::new(verb, args, context))
}

fn open(path: &Path) -> TestResult<DocumentInfo> {
    Ok(PdfEngine::new().inspect_document(path)?)
}

fn widths(path: &Path) -> TestResult<Vec<f64>> {
    Ok(open(path)?
        .pages
        .iter()
        .map(|page| page.width_points)
        .collect())
}

fn outline_titles(path: &Path) -> TestResult<Vec<String>> {
    Ok(open(path)?
        .outlines
        .iter()
        .map(|entry| entry.title.clone())
        .collect())
}

fn outline_targets(path: &Path) -> TestResult<Vec<(String, Option<u32>, u32)>> {
    Ok(open(path)?
        .outlines
        .iter()
        .map(|entry| (entry.title.clone(), entry.page_number, entry.level))
        .collect())
}

fn field_names(path: &Path) -> TestResult<Vec<String>> {
    Ok(open(path)?
        .form_fields
        .iter()
        .map(|field| field.name.clone())
        .collect())
}

fn numbered(count: usize, base: f64) -> DocSpec {
    DocSpec {
        pages: (1..=count)
            .map(|index| {
                PageSpec::new(&format!("page {index}"))
                    .sized(base + f64::from(u32::try_from(index).unwrap_or(0)), 792.0)
            })
            .collect(),
        ..DocSpec::default()
    }
}

fn error_of(result: mpdfu_runtime::Result<CommandOutcome>) -> MpdfuError {
    match result {
        Ok(_) => MpdfuError::internal("expected an error but the command succeeded"),
        Err(err) => err,
    }
}

/// Observer that cancels after `remaining` progress reports.
struct CancelAfter {
    remaining: u32,
}

impl ProgressObserver for CancelAfter {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {
        self.remaining = self.remaining.saturating_sub(1);
    }

    fn is_cancelled(&self) -> bool {
        self.remaining == 0
    }
}

// ---------------------------------------------------------------------------
// merge
// ---------------------------------------------------------------------------

#[test]
fn merge_combines_ranges_in_user_order() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(dir.path(), "a.pdf", &numbered(3, 100.0))?;
    let b = write_fixture(dir.path(), "b.pdf", &numbered(2, 200.0))?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();

    let outcome = run(
        "merge",
        argv(&[
            a_arg.as_str(),
            "--pages",
            "2-3",
            b_arg.as_str(),
            "--pages",
            "1",
        ]),
        context(),
    )?;
    assert_eq!(outcome.outputs.len(), 1);
    let output = &outcome.outputs[0];
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("a-merge.pdf")
    );
    // a2 (width 102), a3 (103), b1 (201) in exactly that order.
    assert_eq!(widths(output)?, vec![102.0, 103.0, 201.0]);

    // Repeated page numbers are imported again (documented merge
    // behaviour), not deduplicated away.
    let duplicated = run(
        "merge",
        argv(&[a_arg.as_str(), "--pages", "1,1", "--out", "dupe"]),
        context(),
    )?;
    assert_eq!(widths(&duplicated.outputs[0])?, vec![101.0, 101.0]);
    assert_eq!(
        outcome
            .data
            .as_ref()
            .map(|data| data["result"]["page_count"].clone()),
        Some(serde_json::json!(3))
    );
    Ok(())
}

#[test]
fn merge_inserts_blank_pages_at_recorded_positions() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(dir.path(), "a.pdf", &numbered(2, 100.0))?;
    let b = write_fixture(dir.path(), "b.pdf", &numbered(1, 200.0))?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();

    let outcome = run(
        "merge",
        argv(&[
            a_arg.as_str(),
            "--blank-pages",
            "1",
            b_arg.as_str(),
            "--blank-pages",
            "2",
        ]),
        context(),
    )?;
    let output = &outcome.outputs[0];
    // a1, a2, blank, b1, blank, blank
    assert_eq!(
        widths(output)?,
        vec![101.0, 102.0, 612.0, 201.0, 612.0, 612.0]
    );
    Ok(())
}

#[test]
fn merge_outline_policies_keep_prefix_and_drop() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(
        dir.path(),
        "alpha.pdf",
        &DocSpec::with_pages(2)
            .outline("Intro", 1, 1)
            .outline("Details", 2, 2),
    )?;
    let b = write_fixture(
        dir.path(),
        "beta.pdf",
        &DocSpec::with_pages(1).outline("Summary", 1, 1),
    )?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();
    let base = vec![a_arg.as_str(), b_arg.as_str()];

    let keep = run("merge", argv(&base), context())?;
    assert_eq!(
        outline_titles(&keep.outputs[0])?,
        vec![
            "Intro".to_owned(),
            "Details".to_owned(),
            "Summary".to_owned()
        ]
    );
    assert_eq!(
        outline_targets(&keep.outputs[0])?,
        vec![
            ("Intro".to_owned(), Some(1), 1),
            ("Details".to_owned(), Some(2), 2),
            ("Summary".to_owned(), Some(3), 1)
        ]
    );

    let mut prefixed_args = base.clone();
    prefixed_args.extend(["--outlines", "prefix", "--out", "prefixed"]);
    let prefixed = run("merge", argv(&prefixed_args), context())?;
    assert_eq!(
        outline_titles(&prefixed.outputs[0])?,
        vec![
            "alpha: Intro".to_owned(),
            "alpha: Details".to_owned(),
            "beta: Summary".to_owned()
        ]
    );

    let mut dropped_args = base.clone();
    dropped_args.extend(["--outlines", "drop", "--out", "dropped"]);
    let dropped = run("merge", argv(&dropped_args), context())?;
    assert!(outline_titles(&dropped.outputs[0])?.is_empty());

    // A range excluding a bookmark's page drops that entry.
    let ranged = run(
        "merge",
        argv(&[a_arg.as_str(), "--pages", "2", "--out", "ranged"]),
        context(),
    )?;
    assert_eq!(
        outline_titles(&ranged.outputs[0])?,
        vec!["Details".to_owned()]
    );
    Ok(())
}

#[test]
fn merge_forms_rename_drop_and_fail() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(
        dir.path(),
        "a.pdf",
        &DocSpec::with_pages(1).field("name", 1),
    )?;
    let b = write_fixture(
        dir.path(),
        "b.pdf",
        &DocSpec::with_pages(1).field("name", 1),
    )?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();

    let renamed = run(
        "merge",
        argv(&[a_arg.as_str(), b_arg.as_str(), "--out", "renamed"]),
        context(),
    )?;
    let mut names = field_names(&renamed.outputs[0])?;
    names.sort();
    assert_eq!(names, vec!["name".to_owned(), "name_2".to_owned()]);

    let dropped = run(
        "merge",
        argv(&[
            a_arg.as_str(),
            b_arg.as_str(),
            "--form-collisions",
            "drop",
            "--out",
            "dropped",
        ]),
        context(),
    )?;
    let info = open(&dropped.outputs[0])?;
    assert!(info.form_fields.is_empty(), "{:?}", info.form_fields);
    assert!(!info.has_form);
    assert!(
        info.annotations
            .iter()
            .all(|annotation| annotation.subtype != "Widget"),
        "widgets must be removed: {:?}",
        info.annotations
    );

    let failed = run(
        "merge",
        argv(&[
            a_arg.as_str(),
            b_arg.as_str(),
            "--form-collisions",
            "fail",
            "--out",
            "failed",
        ]),
        context(),
    );
    let err = error_of(failed);
    assert_eq!(err.exit_code(), 5);
    assert!(err.to_string().contains("collision"), "{err}");
    assert!(!dir.path().join("failed-merge.pdf").exists());
    Ok(())
}

#[test]
fn merge_preserves_first_metadata_and_never_touches_inputs() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(
        dir.path(),
        "a.pdf",
        &DocSpec::with_pages(1).titled("Alpha Title"),
    )?;
    let b = write_fixture(
        dir.path(),
        "b.pdf",
        &DocSpec::with_pages(1).titled("Beta Title"),
    )?;
    let before_a = std::fs::read(&a)?;
    let before_b = std::fs::read(&b)?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();

    let outcome = run("merge", argv(&[a_arg.as_str(), b_arg.as_str()]), context())?;
    let info = open(&outcome.outputs[0])?;
    assert_eq!(info.metadata.title.as_deref(), Some("Alpha Title"));
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("metadata"))
    );
    assert_eq!(std::fs::read(&a)?, before_a);
    assert_eq!(std::fs::read(&b)?, before_b);
    Ok(())
}

#[test]
fn merge_deterministic_mode_normalises_dates() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(dir.path(), "a.pdf", &DocSpec::with_pages(1))?;
    let a_arg = a.display().to_string();
    let mut ctx = context();
    ctx.deterministic = true;
    let outcome = run("merge", argv(&[a_arg.as_str()]), ctx)?;
    let info = open(&outcome.outputs[0])?;
    assert_eq!(
        info.metadata.creation_date.as_deref(),
        Some(mpdfu_runtime::command::DETERMINISTIC_PDF_TIMESTAMP)
    );
    assert_eq!(
        info.metadata.modification_date.as_deref(),
        Some(mpdfu_runtime::command::DETERMINISTIC_PDF_TIMESTAMP)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// split
// ---------------------------------------------------------------------------

#[test]
fn split_at_every_and_single_page_modes() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(7, 100.0))?;
    let input_arg = input.display().to_string();

    let at = run(
        "split",
        argv(&[input_arg.as_str(), "--at", "3,6"]),
        context(),
    )?;
    assert_eq!(at.outputs.len(), 3);
    assert_eq!(widths(&at.outputs[0])?, vec![101.0, 102.0]);
    assert_eq!(widths(&at.outputs[1])?, vec![103.0, 104.0, 105.0]);
    assert_eq!(widths(&at.outputs[2])?, vec![106.0, 107.0]);
    assert_eq!(
        at.outputs
            .iter()
            .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
            .collect::<Vec<_>>(),
        vec![
            "doc-split-001.pdf",
            "doc-split-002.pdf",
            "doc-split-003.pdf"
        ]
    );

    for (every, expected_parts) in [(1usize, 7usize), (3, 3), (7, 1), (100, 1)] {
        let every_arg = every.to_string();
        let stem = format!("every-{every}");
        let outcome = run(
            "split",
            argv(&[
                input_arg.as_str(),
                "--every",
                every_arg.as_str(),
                "--out",
                stem.as_str(),
            ]),
            context(),
        )?;
        assert_eq!(outcome.outputs.len(), expected_parts, "every {every}");
        let mut total = 0usize;
        for path in &outcome.outputs {
            total += open(path)?.page_count as usize;
        }
        assert_eq!(total, 7, "every {every}");
    }
    Ok(())
}

#[test]
fn split_by_target_size_reports_actual_sizes_within_documented_slack() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    // Pages with very different content sizes.
    let spec = DocSpec {
        pages: vec![
            PageSpec::new("small"),
            PageSpec::new(&"broad ".repeat(400)),
            PageSpec::new("small"),
            PageSpec::new(&"varied text ".repeat(300)),
            PageSpec::new("small"),
            PageSpec::new(&"more ".repeat(500)),
        ],
        ..DocSpec::default()
    };
    let input = write_fixture(dir.path(), "doc.pdf", &spec)?;
    let input_arg = input.display().to_string();
    let target: u64 = 1500;
    let target_arg = target.to_string();
    let outcome = run(
        "split",
        argv(&[input_arg.as_str(), "--target-size", target_arg.as_str()]),
        context(),
    )?;
    assert!(outcome.outputs.len() > 1, "size split should produce parts");
    let data = outcome.data.as_ref().ok_or("missing data")?;
    let parts = data["parts"].as_array().ok_or("missing parts")?;
    assert_eq!(parts.len(), outcome.outputs.len());
    let mut total = 0u32;
    for (part, path) in parts.iter().zip(&outcome.outputs) {
        let reported = part["size_bytes"].as_u64().ok_or("missing size")?;
        let actual = std::fs::metadata(path)?.len();
        assert_eq!(reported, actual, "reported size must be the real file size");
        let page_count = part["page_count"].as_u64().ok_or("missing count")?;
        total = total.saturating_add(u32::try_from(page_count).unwrap_or(0));
        assert!(
            actual <= target || page_count == 1,
            "part {path:?} is {actual} bytes over target {target} with {page_count} pages"
        );
    }
    assert_eq!(total, 6);
    assert!(
        data["slack"]
            .as_str()
            .is_some_and(|slack| slack.contains("smallest-page"))
    );
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("smallest-page"))
    );
    Ok(())
}

#[test]
fn split_by_bookmarks_with_regex_filters() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::with_pages(6)
        .outline("Chapter One", 1, 1)
        .outline("Section", 2, 2)
        .outline("Chapter Two", 1, 3)
        .outline("Appendix", 1, 5);
    let input = write_fixture(dir.path(), "book.pdf", &spec)?;
    let input_arg = input.display().to_string();

    let all = run(
        "split",
        argv(&[input_arg.as_str(), "--bookmark-level", "1", "--out", "all"]),
        context(),
    )?;
    assert_eq!(all.outputs.len(), 3);
    assert_eq!(open(&all.outputs[0])?.page_count, 2);
    assert_eq!(open(&all.outputs[1])?.page_count, 2);
    assert_eq!(open(&all.outputs[2])?.page_count, 2);

    let chapters = run(
        "split",
        argv(&[
            input_arg.as_str(),
            "--bookmark-level",
            "1",
            "--bookmark-regex",
            "^Chapter",
            "--out",
            "chapters",
        ]),
        context(),
    )?;
    assert_eq!(chapters.outputs.len(), 2);
    assert_eq!(open(&chapters.outputs[0])?.page_count, 2);
    assert_eq!(open(&chapters.outputs[1])?.page_count, 4);

    // A filter that matches only the last bookmark excludes the others.
    let appendix = run(
        "split",
        argv(&[
            input_arg.as_str(),
            "--bookmark-level",
            "1",
            "--bookmark-regex",
            "^Appendix",
            "--out",
            "appendix",
        ]),
        context(),
    )?;
    assert_eq!(appendix.outputs.len(), 2);
    assert_eq!(open(&appendix.outputs[0])?.page_count, 4);
    assert_eq!(open(&appendix.outputs[1])?.page_count, 2);

    let none = run(
        "split",
        argv(&[
            input_arg.as_str(),
            "--bookmark-level",
            "1",
            "--bookmark-regex",
            "no such chapter",
        ]),
        context(),
    );
    assert_eq!(error_of(none).exit_code(), 2);

    let invalid = run(
        "split",
        argv(&[
            input_arg.as_str(),
            "--bookmark-level",
            "1",
            "--bookmark-regex",
            "(",
        ]),
        context(),
    );
    let err = error_of(invalid);
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("invalid"), "{err}");
    Ok(())
}

// ---------------------------------------------------------------------------
// extract
// ---------------------------------------------------------------------------

#[test]
fn extract_single_output_preserves_requested_order() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(5, 100.0))?;
    let input_arg = input.display().to_string();
    let outcome = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "4,1-2"]),
        context(),
    )?;
    assert_eq!(outcome.outputs.len(), 1);
    assert_eq!(widths(&outcome.outputs[0])?, vec![104.0, 101.0, 102.0]);
    Ok(())
}

#[test]
fn extract_separate_outputs_one_per_continuous_series() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(11, 100.0))?;
    let input_arg = input.display().to_string();
    let outcome = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "1-3,7,9-11", "--separate"]),
        context(),
    )?;
    assert_eq!(outcome.outputs.len(), 3);
    assert_eq!(widths(&outcome.outputs[0])?, vec![101.0, 102.0, 103.0]);
    assert_eq!(widths(&outcome.outputs[1])?, vec![107.0]);
    assert_eq!(widths(&outcome.outputs[2])?, vec![109.0, 110.0, 111.0]);
    assert_eq!(
        outcome
            .outputs
            .iter()
            .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
            .collect::<Vec<_>>(),
        vec![
            "doc-extract-001.pdf",
            "doc-extract-002.pdf",
            "doc-extract-003.pdf"
        ]
    );
    Ok(())
}

#[test]
fn extract_preserves_outlines_and_form_fields() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::with_pages(3)
        .outline("First", 1, 1)
        .outline("Third", 1, 3)
        .field("name", 2);
    let input = write_fixture(dir.path(), "doc.pdf", &spec)?;
    let input_arg = input.display().to_string();
    let outcome = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "2-3"]),
        context(),
    )?;
    let info = open(&outcome.outputs[0])?;
    assert_eq!(info.page_count, 2);
    assert_eq!(field_names(&outcome.outputs[0])?, vec!["name".to_owned()]);
    // The outline entry for page 3 is retargeted at new page 2; page 1 is gone.
    assert_eq!(
        outline_targets(&outcome.outputs[0])?,
        vec![("Third".to_owned(), Some(2), 1)]
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// rotate
// ---------------------------------------------------------------------------

#[test]
fn rotate_selected_and_all_pages_across_documents() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(
        dir.path(),
        "a.pdf",
        &DocSpec {
            pages: vec![PageSpec::new("a1"), PageSpec::new("a2").rotated(90)],
            ..DocSpec::default()
        },
    )?;
    let b = write_fixture(dir.path(), "b.pdf", &DocSpec::with_pages(1))?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();

    // Absolute: select page 1 of a; b has all pages rotated absolutely.
    let outcome = run(
        "rotate",
        argv(&[
            a_arg.as_str(),
            "--pages",
            "1",
            b_arg.as_str(),
            "--angle",
            "180",
        ]),
        context(),
    )?;
    assert_eq!(outcome.outputs.len(), 2);
    let a_info = open(&outcome.outputs[0])?;
    assert_eq!(a_info.pages[0].rotation_degrees, 180);
    assert_eq!(
        a_info.pages[1].rotation_degrees, 90,
        "unselected page unchanged"
    );
    let b_info = open(&outcome.outputs[1])?;
    assert_eq!(b_info.pages[0].rotation_degrees, 180);

    // Delta adds to the current value.
    let delta = run(
        "rotate",
        argv(&[a_arg.as_str(), "--angle", "90", "--mode", "delta"]),
        context(),
    );
    // The first rotate already wrote a-rotate.pdf: without --overwrite this is a collision.
    assert_eq!(error_of(delta).exit_code(), 6);

    let mut ctx = context();
    ctx.overwrite = true;
    let delta = run(
        "rotate",
        argv(&[a_arg.as_str(), "--angle", "90", "--mode", "delta"]),
        ctx,
    )?;
    // The delta run reads the original input again: 0 + 90 and 90 + 90.
    let a_info = open(&delta.outputs[0])?;
    assert_eq!(a_info.pages[0].rotation_degrees, 90);
    assert_eq!(a_info.pages[1].rotation_degrees, 180);
    Ok(())
}

#[test]
fn rotate_supports_all_four_angles() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &DocSpec::with_pages(1))?;
    let input_arg = input.display().to_string();
    for angle in [0_i32, 90, 180, 270] {
        let out_dir = dir.path().join(format!("angle-{angle}"));
        std::fs::create_dir_all(&out_dir)?;
        let mut ctx = context();
        ctx.out_dir = Some(out_dir);
        let angle_arg = angle.to_string();
        let outcome = run(
            "rotate",
            argv(&[input_arg.as_str(), "--angle", angle_arg.as_str()]),
            ctx,
        )?;
        assert_eq!(
            open(&outcome.outputs[0])?.pages[0].rotation_degrees,
            angle,
            "absolute rotation"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// mix
// ---------------------------------------------------------------------------

#[test]
fn mix_interleaves_two_and_three_sources_naturally_and_reversed() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(dir.path(), "a.pdf", &numbered(3, 100.0))?;
    let b = write_fixture(dir.path(), "b.pdf", &numbered(2, 200.0))?;
    let c = write_fixture(dir.path(), "c.pdf", &numbered(1, 300.0))?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();
    let c_arg = c.display().to_string();

    let natural = run("mix", argv(&[a_arg.as_str(), b_arg.as_str()]), context())?;
    assert_eq!(
        widths(&natural.outputs[0])?,
        vec![101.0, 201.0, 102.0, 202.0, 103.0]
    );

    let reverse = run(
        "mix",
        argv(&[a_arg.as_str(), b_arg.as_str(), "--reverse", "--out", "rev"]),
        context(),
    )?;
    assert_eq!(
        widths(&reverse.outputs[0])?,
        vec![103.0, 202.0, 102.0, 201.0, 101.0]
    );

    let three = run(
        "mix",
        argv(&[
            a_arg.as_str(),
            b_arg.as_str(),
            c_arg.as_str(),
            "--out",
            "three",
        ]),
        context(),
    )?;
    assert_eq!(
        widths(&three.outputs[0])?,
        vec![101.0, 201.0, 301.0, 102.0, 202.0, 103.0]
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// controller/CLI equivalence
// ---------------------------------------------------------------------------

#[test]
fn gui_controller_and_cli_produce_equivalent_documents() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(
        dir.path(),
        "doc.pdf",
        &DocSpec::with_pages(4)
            .outline("Intro", 1, 1)
            .outline("Middle", 1, 3)
            .field("name", 2),
    )?;
    let input_arg = input.display().to_string();
    let cli_dir = dir.path().join("cli");
    let gui_dir = dir.path().join("gui");
    std::fs::create_dir_all(&cli_dir)?;
    std::fs::create_dir_all(&gui_dir)?;

    let mut ctx = context();
    ctx.out_dir = Some(cli_dir);
    let cli_outcome = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "2-3", "--out", "same"]),
        ctx,
    )?;

    let form = PagesForm {
        tool: mpdfu_pages::PageTool::Extract,
        inputs: vec![FormInput {
            path: input_arg,
            pages: String::new(),
        }],
        extract_pages: "2-3".to_owned(),
        output_stem: "same".to_owned(),
        out_dir: gui_dir.display().to_string(),
        ..PagesForm::default()
    };
    let mut observer = mpdfu_pages::NoopObserver;
    let gui_outcome = form.run(&mut observer)?;

    assert_eq!(cli_outcome.outputs.len(), 1);
    assert_eq!(gui_outcome.outputs.len(), 1);
    assert_eq!(
        cli_outcome.outputs[0].file_name(),
        gui_outcome.outputs[0].file_name()
    );
    // Same domain code and options: byte-for-byte equal documents.
    assert_eq!(
        std::fs::read(&cli_outcome.outputs[0])?,
        std::fs::read(&gui_outcome.outputs[0])?
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// global flags, collisions, passwords, dry-run, cancellation, faults
// ---------------------------------------------------------------------------

#[test]
fn collisions_out_dir_overwrite_and_deterministic_names() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(2, 100.0))?;
    let input_arg = input.display().to_string();

    let first = run("merge", argv(&[input_arg.as_str()]), context())?;
    assert_eq!(
        first.outputs[0].file_name().and_then(|name| name.to_str()),
        Some("doc-merge.pdf")
    );
    let collision = run("merge", argv(&[input_arg.as_str()]), context());
    assert_eq!(error_of(collision).exit_code(), 6);

    let mut ctx = context();
    ctx.overwrite = true;
    let replaced = run("merge", argv(&[input_arg.as_str()]), ctx)?;
    assert_eq!(replaced.outputs[0], first.outputs[0]);

    let out_dir = dir.path().join("outputs");
    std::fs::create_dir_all(&out_dir)?;
    let mut ctx = context();
    ctx.out_dir = Some(out_dir.clone());
    let relocated = run("merge", argv(&[input_arg.as_str(), "--out", "custom"]), ctx)?;
    assert_eq!(relocated.outputs[0], out_dir.join("custom-merge.pdf"));
    assert!(relocated.outputs[0].is_file());
    Ok(())
}

#[test]
fn encrypted_inputs_use_the_password_from_the_context() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut doc = build_document(&DocSpec::with_pages(2))?;
    let bytes = encrypt_bytes(&mut doc, "owner-pass", "user-pass")?;
    let input = write_in(dir.path(), "locked.pdf", &bytes)?;
    let input_arg = input.display().to_string();

    let missing = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "1"]),
        context(),
    );
    assert_eq!(error_of(missing).exit_code(), 4);

    let mut wrong = context();
    wrong.password = Some(Secret::from_text("wrong-pass"));
    let incorrect = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "1"]),
        wrong,
    );
    assert_eq!(error_of(incorrect).exit_code(), 4);

    let mut good = context();
    good.password = Some(Secret::from_text("user-pass"));
    let outcome = run("extract", argv(&[input_arg.as_str(), "--pages", "1"]), good)?;
    assert_eq!(open(&outcome.outputs[0])?.page_count, 1);
    Ok(())
}

#[test]
fn dry_run_plans_every_tool_and_writes_nothing() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let a = write_fixture(dir.path(), "a.pdf", &numbered(2, 100.0))?;
    let b = write_fixture(dir.path(), "b.pdf", &numbered(2, 200.0))?;
    let a_arg = a.display().to_string();
    let b_arg = b.display().to_string();
    let mut ctx = context();
    ctx.dry_run = true;

    let cases: Vec<(&str, Vec<String>)> = vec![
        ("merge", argv(&[a_arg.as_str(), b_arg.as_str()])),
        ("split", argv(&[a_arg.as_str(), "--every", "1"])),
        ("extract", argv(&[a_arg.as_str(), "--pages", "1-2"])),
        ("rotate", argv(&[a_arg.as_str(), "--angle", "90"])),
        ("mix", argv(&[a_arg.as_str(), b_arg.as_str()])),
    ];
    for (verb, args) in cases {
        let outcome = run(verb, args, ctx.clone())?;
        assert!(!outcome.outputs.is_empty(), "{verb}");
        for output in &outcome.outputs {
            assert!(!output.exists(), "{verb} wrote {output:?} in dry-run mode");
        }
        let data = outcome.data.ok_or("missing data")?;
        assert_eq!(data["dry_run"], true, "{verb}");
    }
    Ok(())
}

#[test]
fn cancellation_rolls_back_created_parts() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(4, 100.0))?;

    let task = PageTask::new(
        vec![mpdfu_pages::options::InputSpec::new(&input)],
        ToolOptions::Split(SplitOptions {
            output_stem: Some("cancel".to_owned()),
            mode: SplitMode::Every { pages: 1 },
        }),
    );
    let mut observer = CancelAfter { remaining: 1 };
    let result = execute_task(&task, &context(), &mut observer);
    let err = match result {
        Ok(_) => MpdfuError::internal("expected cancellation"),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 8);
    assert!(!dir.path().join("cancel-split-001.pdf").exists());
    assert!(!dir.path().join("cancel-split-002.pdf").exists());
    // Only the input remains: no partial outputs or temp files.
    let entries = std::fs::read_dir(dir.path())?.count();
    assert_eq!(entries, 1, "cancellation must leave no leftovers");
    Ok(())
}

#[test]
fn write_failure_rolls_back_earlier_parts() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(3, 100.0))?;
    let mut ctx = context();
    ctx.overwrite = true;

    // Plan first, then make part 2's target a directory so its write fails.
    let task = PageTask::new(
        vec![mpdfu_pages::options::InputSpec::new(&input)],
        ToolOptions::Split(SplitOptions {
            output_stem: Some("fault".to_owned()),
            mode: SplitMode::Every { pages: 1 },
        }),
    );
    let plan = mpdfu_pages::plan_task(&task, &ctx)?;
    assert_eq!(plan.parts.len(), 3);
    std::fs::create_dir_all(&plan.parts[1].output)?;
    let mut observer = mpdfu_pages::NoopObserver;
    let result = execute_task(&task, &ctx, &mut observer);
    assert!(result.is_err(), "write over a directory must fail");
    assert!(
        !plan.parts[0].output.exists(),
        "part 1 must be rolled back after part 2 fails"
    );
    // Input plus the blocking directory: no partial part or temp leftover.
    let entries = std::fs::read_dir(dir.path())?.count();
    assert_eq!(entries, 2, "failed run must leave no leftovers");
    Ok(())
}

#[test]
fn json_style_data_and_exit_codes_are_structured() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "doc.pdf", &numbered(3, 100.0))?;
    let input_arg = input.display().to_string();

    let outcome = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "1-2"]),
        context(),
    )?;
    let data = outcome.data.ok_or("missing data")?;
    assert_eq!(data["tool"], "extract");
    assert_eq!(data["parts"][0]["page_count"], serde_json::json!(2));
    assert!(
        data["parts"][0]["size_bytes"]
            .as_u64()
            .is_some_and(|size| size > 0)
    );

    let bad_range = run(
        "extract",
        argv(&[input_arg.as_str(), "--pages", "9"]),
        context(),
    );
    assert_eq!(error_of(bad_range).exit_code(), 2);
    let missing = run(
        "extract",
        argv(&["does-not-exist.pdf", "--pages", "1"]),
        context(),
    );
    assert_eq!(error_of(missing).exit_code(), 3);
    Ok(())
}
