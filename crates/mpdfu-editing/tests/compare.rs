//! Acceptance tests for visual document comparison.
//!
//! Every fixture is generated at test time (see `support`) and the planted
//! ground truth is derived from the geometry the test draws, never from the
//! detector's output: recall is measured as "each planted region is matched
//! by a detected region with `IoU` >= 0.5" and false positives are detected
//! regions that match no planted region.

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use mpdfu_editing::compare::model::{COMPARE_DPI, CompareReport, PageSide, PageStatus, PixelRect};
use mpdfu_editing::compare::{
    CompareObserver, CompareTask, NoopCompareObserver, compare_documents,
};
use mpdfu_runtime::MpdfuError;
use support::{DocSpec, PageSpec, TestResult, build_document, encrypt_bytes, write_fixture};

/// Points to rendered pixels at the comparison resolution.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "fixture geometry is positive and small"
)]
fn points_to_px(points: f64) -> f64 {
    points * COMPARE_DPI / 72.0
}

/// Ground-truth rectangle for a PDF-space rectangle on a page of
/// `page_height` points: PDF y grows up, image y grows down.
fn truth_rect(page_height: f64, x: f64, y: f64, width: f64, height: f64) -> PixelRect {
    let left = points_to_px(x).floor();
    let right = points_to_px(x + width).ceil();
    let top = points_to_px(page_height - y - height).floor();
    let bottom = points_to_px(page_height - y).ceil();
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "fixture geometry is positive and small"
    )]
    PixelRect::from_bounds(
        left as u32,
        top as u32,
        (right as u32).saturating_sub(1),
        (bottom as u32).saturating_sub(1),
    )
}

fn compare_paths(
    left: &Path,
    right: &Path,
    left_password: Option<&str>,
    right_password: Option<&str>,
) -> TestResult<CompareReport> {
    let mut observer = NoopCompareObserver;
    let outcome = compare_documents(
        &CompareTask::new(left, right),
        left_password,
        right_password,
        &mut observer,
    )?;
    // The session stays usable after the run: render both sides of page 1.
    let rendered = outcome.session.render(PageSide::Left, 1, 72.0)?;
    assert_eq!(rendered.page_number, 1);
    let rendered = outcome.session.render(PageSide::Right, 1, 72.0)?;
    assert_eq!(rendered.page_number, 1);
    assert!(outcome.session.render(PageSide::Both, 1, 72.0).is_err());
    Ok(outcome.report)
}

/// One page of the planted corpus: common content plus the three planted
/// changes (text, color block, moved shape).
fn corpus_page(text: &str, block_rgb: [u8; 3], shape_x: f64) -> PageSpec {
    PageSpec::sized(320.0, 320.0)
        .fill_rect(20.0, 20.0, 60.0, 40.0, [200, 200, 200])
        .text(40.0, 260.0, text)
        .fill_rect(40.0, 140.0, 120.0, 60.0, block_rgb)
        .fill_rect(shape_x, 40.0, 80.0, 50.0, [30, 30, 220])
}

/// Base document, changed document, and planted ground truth per page.
fn planted_corpus() -> (DocSpec, DocSpec, Vec<(u32, PixelRect)>) {
    let mut base_pages = Vec::new();
    let mut changed_pages = Vec::new();
    let mut truths: Vec<(u32, PixelRect)> = Vec::new();
    for index in 1..=12_u32 {
        base_pages.push(corpus_page("Alpha", [220, 30, 30], 40.0));
        changed_pages.push(corpus_page("Bravo", [30, 220, 30], 200.0));
        truths.push((index, truth_rect(320.0, 40.0, 258.0, 72.0, 19.0)));
        truths.push((index, truth_rect(320.0, 40.0, 140.0, 120.0, 60.0)));
        truths.push((index, truth_rect(320.0, 40.0, 40.0, 80.0, 50.0)));
        truths.push((index, truth_rect(320.0, 200.0, 40.0, 80.0, 50.0)));
    }
    (
        DocSpec::with_pages(base_pages),
        DocSpec::with_pages(changed_pages),
        truths,
    )
}

#[test]
fn identical_documents_report_no_differences() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::with_pages(vec![
        PageSpec::sized(300.0, 300.0).text(40.0, 200.0, "same"),
        PageSpec::sized(300.0, 300.0).fill_rect(50.0, 50.0, 80.0, 40.0, [10, 20, 30]),
        PageSpec::sized(320.0, 280.0).text(10.0, 10.0, "third"),
    ]);
    let left = write_fixture(dir.path(), "identical-left.pdf", &spec)?;
    let right = write_fixture(dir.path(), "identical-right.pdf", &spec)?;
    let report = compare_paths(&left, &right, None, None)?;

    assert_eq!(report.page_count.left, 3);
    assert_eq!(report.page_count.right, 3);
    assert!(report.page_count.equal);
    assert!(report.page_size_entries.is_empty());
    assert_eq!(report.summary.region_count, 0);
    assert_eq!(report.summary.pages_with_regions, 0);
    assert_eq!(report.summary.one_sided_pages, 0);
    assert!(report.summary.identical);
    assert_eq!(report.pages.len(), 3);
    for page in &report.pages {
        assert_eq!(page.status, PageStatus::Compared);
        assert!(page.regions.is_empty());
        assert!(page.render_error.is_none());
    }
    Ok(())
}

#[test]
fn planted_corpus_meets_recall_and_false_positive_bounds() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let (base, changed, truths) = planted_corpus();
    let left = write_fixture(dir.path(), "corpus-base.pdf", &base)?;
    let right = write_fixture(dir.path(), "corpus-changed.pdf", &changed)?;
    let report = compare_paths(&left, &right, None, None)?;

    let detected: Vec<(u32, PixelRect)> = report
        .regions()
        .map(|region| (region.page, region.rect))
        .collect();
    assert_eq!(
        usize::try_from(report.summary.region_count).unwrap_or(usize::MAX),
        detected.len()
    );
    assert!(!detected.is_empty(), "planted differences must be found");

    // Recall: every planted region has a detected region with IoU >= 0.5.
    for (page, truth) in &truths {
        let best = detected
            .iter()
            .filter(|(candidate_page, _)| candidate_page == page)
            .map(|(_, rect)| rect.iou(*truth))
            .fold(0.0_f64, f64::max);
        assert!(
            best >= 0.5,
            "planted region on page {page} at {truth:?} was not matched (best IoU {best:.3}); detected: {detected:?}"
        );
    }

    // False positives: detected regions that match no planted region.
    let false_positives = detected
        .iter()
        .filter(|(page, rect)| {
            !truths
                .iter()
                .any(|(truth_page, truth)| truth_page == page && rect.iou(*truth) >= 0.5)
        })
        .count();
    #[allow(clippy::cast_precision_loss)]
    let rate = false_positives as f64 / detected.len() as f64;
    assert!(
        rate <= 0.10,
        "false-positive region rate {rate:.3} exceeds 10% ({false_positives} of {})",
        detected.len()
    );

    // Every compared page carries the same number of regions (3 changes,
    // one of which is a move that leaves two regions).
    assert_eq!(report.summary.pages_with_regions, 12);
    Ok(())
}

#[test]
fn page_count_mismatch_is_exact_and_one_sided_pages_are_flagged() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let short = DocSpec::with_pages((1..=3).map(|_| PageSpec::sized(200.0, 200.0)).collect());
    let long = DocSpec::with_pages((1..=5).map(|_| PageSpec::sized(200.0, 200.0)).collect());
    let short_path = write_fixture(dir.path(), "three.pdf", &short)?;
    let long_path = write_fixture(dir.path(), "five.pdf", &long)?;

    let report = compare_paths(&short_path, &long_path, None, None)?;
    assert_eq!(report.page_count.left, 3);
    assert_eq!(report.page_count.right, 5);
    assert!(!report.page_count.equal);
    assert_eq!(report.summary.aligned_pages, 3);
    assert_eq!(report.summary.one_sided_pages, 2);
    assert_eq!(report.pages.len(), 5);
    assert_eq!(report.pages[3].status, PageStatus::OnlyRight);
    assert_eq!(report.pages[4].status, PageStatus::OnlyRight);
    assert!(report.pages[3].left.is_none());
    assert!(report.pages[3].right.is_some());
    // One-sided pages are explicit size entries as well.
    assert_eq!(report.page_size_entries.len(), 2);
    assert!(!report.summary.identical);

    // Reversed order reports the same difference with the sides swapped.
    let reversed = compare_paths(&long_path, &short_path, None, None)?;
    assert_eq!(reversed.page_count.left, 5);
    assert_eq!(reversed.page_count.right, 3);
    assert_eq!(reversed.pages[3].status, PageStatus::OnlyLeft);
    Ok(())
}

#[test]
fn page_size_mismatch_is_reported_exactly_in_points() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let letter = DocSpec::with_pages(vec![
        PageSpec::sized(612.0, 792.0).text(40.0, 200.0, "one"),
        PageSpec::sized(612.0, 792.0).text(40.0, 200.0, "two"),
    ]);
    let mixed = DocSpec::with_pages(vec![
        PageSpec::sized(612.0, 792.0).text(40.0, 200.0, "one"),
        PageSpec::sized(595.0, 842.0).text(40.0, 200.0, "two"),
    ]);
    let left = write_fixture(dir.path(), "letter.pdf", &letter)?;
    let right = write_fixture(dir.path(), "mixed.pdf", &mixed)?;
    let report = compare_paths(&left, &right, None, None)?;

    assert!(report.page_count.equal);
    assert_eq!(report.page_size_entries.len(), 1);
    let entry = &report.page_size_entries[0];
    assert_eq!(entry.page, 2);
    assert!(entry.mismatch);
    assert_eq!(entry.left.map(|size| size.width_points), Some(612.0));
    assert_eq!(entry.right.map(|size| size.width_points), Some(595.0));
    assert_eq!(entry.right.map(|size| size.height_points), Some(842.0));
    assert!(report.pages[1].size_mismatch);
    // Size-only changes report no misleading pixel regions.
    assert!(report.pages[1].regions.is_empty());
    assert_eq!(report.summary.size_mismatch_pages, 1);
    assert!(!report.summary.identical);
    Ok(())
}

#[test]
fn noise_and_antialiasing_style_changes_below_thresholds_are_ignored() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let clean = DocSpec::with_pages(vec![
        PageSpec::sized(300.0, 300.0).text(40.0, 200.0, "base"),
    ]);
    // Sub-threshold gray (15/255 away from white), a small dot, a short thin
    // line, and a 12x12 block: all below the documented thresholds.
    let noisy = DocSpec::with_pages(vec![
        PageSpec::sized(300.0, 300.0)
            .text(40.0, 200.0, "base")
            .fill_rect(100.0, 100.0, 60.0, 40.0, [240, 240, 240])
            .fill_rect(150.0, 150.0, 3.0, 3.0, [0, 0, 0])
            .fill_rect(50.0, 250.0, 80.0, 0.4, [0, 0, 0])
            // 6 pt at 150 dpi is ~13 px: below the 20 px minimum region side.
            .fill_rect(200.0, 200.0, 6.0, 6.0, [0, 0, 0]),
    ]);
    let left = write_fixture(dir.path(), "clean.pdf", &clean)?;
    let right = write_fixture(dir.path(), "noisy.pdf", &noisy)?;
    let report = compare_paths(&left, &right, None, None)?;
    assert_eq!(report.summary.region_count, 0, "report: {report:?}");
    Ok(())
}

#[test]
fn image_change_is_detected() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let red_image: Vec<u8> = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
    let blue_image: Vec<u8> = vec![0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0];
    let base = DocSpec::with_pages(vec![
        PageSpec::sized(300.0, 300.0).image(80.0, 80.0, 120.0, 120.0),
    ])
    .with_image_pixels(red_image);
    let changed = DocSpec::with_pages(vec![
        PageSpec::sized(300.0, 300.0).image(80.0, 80.0, 120.0, 120.0),
    ])
    .with_image_pixels(blue_image);
    let left = write_fixture(dir.path(), "image-base.pdf", &base)?;
    let right = write_fixture(dir.path(), "image-changed.pdf", &changed)?;
    let report = compare_paths(&left, &right, None, None)?;
    assert_eq!(report.summary.region_count, 1);
    let truth = truth_rect(300.0, 80.0, 80.0, 120.0, 120.0);
    let region = &report.pages[0].regions[0];
    assert!(
        region.rect.iou(truth) >= 0.5,
        "image region {:?} vs truth {truth:?}",
        region.rect
    );
    Ok(())
}

#[test]
fn encrypted_inputs_open_with_passwords_and_fail_without() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::with_pages(vec![
        PageSpec::sized(220.0, 220.0).text(20.0, 180.0, "secret"),
        PageSpec::sized(220.0, 220.0).fill_rect(30.0, 30.0, 60.0, 60.0, [1, 2, 3]),
    ]);
    let plain = write_fixture(dir.path(), "plain.pdf", &spec)?;
    let mut doc = build_document(&spec)?;
    let encrypted = encrypt_bytes(&mut doc, "owner-secret", "user-secret")?;
    let encrypted_path = support::write_in(dir.path(), "encrypted.pdf", &encrypted)?;

    // Correct user password on either side.
    let report = compare_paths(&plain, &encrypted_path, None, Some("user-secret"))?;
    assert!(report.summary.identical);
    let report = compare_paths(&encrypted_path, &plain, Some("user-secret"), None)?;
    assert!(report.summary.identical);
    // Owner password works too.
    let report = compare_paths(&encrypted_path, &plain, Some("owner-secret"), None)?;
    assert!(report.summary.identical);

    // Missing and wrong passwords are the runtime password error (exit 4).
    for password in [None, Some("wrong")] {
        let result = compare_documents(
            &CompareTask::new(&encrypted_path, &plain),
            password,
            None,
            &mut NoopCompareObserver,
        );
        match result {
            Ok(_) => return Err("encrypted input opened without a password".into()),
            Err(error) => {
                assert_eq!(error.exit_code(), 4, "password error expected: {error}");
                assert!(matches!(error, MpdfuError::Password { .. }));
            }
        }
    }
    Ok(())
}

/// Observer that records progress and can cancel after a number of calls.
struct RecordingObserver {
    done: Vec<u32>,
    total: u32,
    cancel_after: Option<usize>,
}

impl RecordingObserver {
    fn new(cancel_after: Option<usize>) -> Self {
        Self {
            done: Vec::new(),
            total: 0,
            cancel_after,
        }
    }
}

impl CompareObserver for RecordingObserver {
    fn progress(&mut self, done: u32, total: u32, _message: &str) {
        self.done.push(done);
        self.total = total;
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_after
            .is_some_and(|limit| self.done.len() >= limit)
    }
}

#[test]
fn progress_is_reported_per_page_and_reaches_the_total() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::with_pages(
        (1..=8)
            .map(|index| PageSpec::sized(160.0, 120.0).text(10.0, 90.0, &format!("p{index}")))
            .collect(),
    );
    let left = write_fixture(dir.path(), "progress-left.pdf", &spec)?;
    let right = write_fixture(dir.path(), "progress-right.pdf", &spec)?;
    let mut observer = RecordingObserver::new(None);
    let outcome = compare_documents(&CompareTask::new(&left, &right), None, None, &mut observer)?;
    assert_eq!(observer.total, 8);
    assert_eq!(observer.done, (1..=8).collect::<Vec<u32>>());
    assert!(outcome.report.summary.identical);
    Ok(())
}

#[test]
fn cancellation_stops_the_run_with_the_cancelled_error() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let spec = DocSpec::with_pages(
        (1..=8)
            .map(|index| PageSpec::sized(160.0, 120.0).text(10.0, 90.0, &format!("p{index}")))
            .collect(),
    );
    let left = write_fixture(dir.path(), "cancel-left.pdf", &spec)?;
    let right = write_fixture(dir.path(), "cancel-right.pdf", &spec)?;
    let mut observer = RecordingObserver::new(Some(3));
    let result = compare_documents(&CompareTask::new(&left, &right), None, None, &mut observer);
    match result {
        Ok(_) => return Err("cancelled run returned a result".into()),
        Err(error) => {
            assert_eq!(error.exit_code(), 8);
            assert!(matches!(error, MpdfuError::Cancelled { .. }));
        }
    }
    assert_eq!(observer.done, vec![1, 2, 3]);
    Ok(())
}

#[test]
fn multi_page_comparison_is_bounded_and_quick() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let pages = |count: u32| -> Vec<PageSpec> {
        (1..=count)
            .map(|index| PageSpec::sized(100.0, 80.0).text(8.0, 60.0, &format!("{index}")))
            .collect()
    };
    let left = write_fixture(
        dir.path(),
        "many-left.pdf",
        &DocSpec::with_pages(pages(120)),
    )?;
    let right = write_fixture(
        dir.path(),
        "many-right.pdf",
        &DocSpec::with_pages(pages(120)),
    )?;
    let started = Instant::now();
    let mut observer = RecordingObserver::new(None);
    let outcome = compare_documents(&CompareTask::new(&left, &right), None, None, &mut observer)?;
    let elapsed = started.elapsed();
    assert_eq!(observer.done.len(), 120);
    assert!(outcome.report.summary.identical);
    assert!(
        elapsed < Duration::from_secs(60),
        "120-page comparison took {elapsed:?}"
    );
    Ok(())
}

#[test]
fn inputs_are_left_untouched() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let left = write_fixture(
        dir.path(),
        "untouched-left.pdf",
        &DocSpec::with_pages(vec![PageSpec::sized(200.0, 200.0)]),
    )?;
    let right = write_fixture(
        dir.path(),
        "untouched-right.pdf",
        &DocSpec::with_pages(vec![PageSpec::sized(200.0, 200.0)]),
    )?;
    let before_left = std::fs::read(&left)?;
    let before_right = std::fs::read(&right)?;
    let _ = compare_paths(&left, &right, None, None)?;
    assert_eq!(std::fs::read(&left)?, before_left);
    assert_eq!(std::fs::read(&right)?, before_right);
    Ok(())
}

#[test]
fn exported_reports_are_parseable() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let base = DocSpec::with_pages(vec![PageSpec::sized(240.0, 240.0).text(20.0, 200.0, "a")]);
    let changed = DocSpec::with_pages(vec![
        PageSpec::sized(240.0, 240.0).text(20.0, 200.0, "b"),
        PageSpec::sized(240.0, 240.0),
    ]);
    let left = write_fixture(dir.path(), "export-left.pdf", &base)?;
    let right = write_fixture(dir.path(), "export-right.pdf", &changed)?;
    let report = compare_paths(&left, &right, None, None)?;

    let json = report.to_json()?;
    let parsed: CompareReport = serde_json::from_str(&json)?;
    assert_eq!(parsed, report);
    let json_path = dir.path().join("report.json");
    std::fs::write(&json_path, json.as_bytes())?;
    assert!(std::fs::read_to_string(&json_path)?.starts_with('{'));

    let csv = report.to_csv();
    let lines: Vec<&str> = csv.lines().collect();
    assert!(lines.len() >= 2);
    assert_eq!(lines[0], mpdfu_editing::compare::export::CSV_HEADER);
    assert!(lines.iter().any(|line| line.starts_with("page_count,")));
    assert!(lines.iter().any(|line| line.starts_with("region,")));
    Ok(())
}
