//! Page-operation acceptance tests: remove/reorder/rotate/blank,
//! extract and import with round-trip preservation checks, and
//! atomic-save guarantees (input untouched, collisions refused,
//! faulted writes leave nothing behind).

mod common;

use common::{DocSpec, PageSpec, TestResult, build_bytes, write_in};
use mpdfu_engine::{Document, PageSize};
use mpdfu_runtime::atomic_io::{FaultPoint, WriteOptions};

fn widths(doc: &Document) -> Vec<f64> {
    doc.inspect().pages.iter().map(|p| p.width_points).collect()
}

#[test]
fn remove_reorder_rotate_and_blank_pages() -> TestResult<()> {
    let bytes = build_bytes(&DocSpec {
        pages: vec![
            PageSpec::new("w612").sized(612.0, 792.0),
            PageSpec::new("w500").sized(500.0, 700.0),
            PageSpec::new("w400").sized(400.0, 400.0),
            PageSpec::new("w300").sized(300.0, 300.0),
        ],
        ..DocSpec::default()
    })?;
    let mut doc = Document::open_from_bytes(&bytes, None)?;

    // Invalid calls must fail without mutating the document.
    for bad in [vec![99_u32], vec![0], vec![1, 2, 3, 4]] {
        let result = doc.remove_pages(&bad);
        assert!(result.is_err(), "remove {bad:?} must fail");
        assert_eq!(doc.page_count(), 4);
    }
    assert!(doc.reorder_pages(&[1, 1, 2, 3]).is_err());
    assert!(doc.reorder_pages(&[1, 2, 3]).is_err());
    assert_eq!(doc.page_count(), 4);

    let removed = doc.remove_pages(&[2])?;
    assert_eq!((removed.pages_before, removed.pages_after), (4, 3));
    assert_eq!(widths(&doc), vec![612.0, 400.0, 300.0]);

    let reordered = doc.reorder_pages(&[3, 1, 2])?;
    assert_eq!((reordered.pages_before, reordered.pages_after), (3, 3));
    assert_eq!(widths(&doc), vec![300.0, 612.0, 400.0]);

    doc.rotate_page(1, 90)?;
    let info = doc.inspect();
    assert_eq!(info.pages[0].rotation_degrees, 90);
    assert_eq!(
        (info.pages[0].width_points, info.pages[0].height_points),
        (300.0, 300.0)
    );
    doc.set_page_rotation(1, 0)?;
    assert_eq!(doc.inspect().pages[0].rotation_degrees, 0);
    doc.set_page_rotation(1, -90)?;
    assert_eq!(doc.inspect().pages[0].rotation_degrees, 270);
    doc.rotate_page(1, 90)?;
    assert_eq!(doc.inspect().pages[0].rotation_degrees, 0);

    let appended = doc.append_blank_pages(2, &PageSize::A4)?;
    assert_eq!((appended.pages_before, appended.pages_after), (3, 5));
    let info = doc.inspect();
    assert_eq!(
        (info.pages[3].width_points, info.pages[3].height_points),
        (595.0, 842.0)
    );
    assert_eq!(
        (info.pages[4].width_points, info.pages[4].height_points),
        (595.0, 842.0)
    );
    assert!(doc.append_blank_pages(0, &PageSize::A4).is_err());
    Ok(())
}

fn rich_three_page_bytes() -> TestResult<Vec<u8>> {
    build_bytes(&DocSpec {
        title: "Ops Fixture".to_owned(),
        pages: vec![
            PageSpec::new("alpha").sized(612.0, 792.0),
            PageSpec::new("bravo").sized(500.0, 700.0),
            PageSpec::new("charlie").sized(400.0, 400.0),
        ],
        outlines: vec![
            ("Alpha chapter".to_owned(), 1, 1),
            ("Bravo section".to_owned(), 2, 2),
            ("Charlie chapter".to_owned(), 1, 3),
        ],
        annotations: true,
        form: true,
        attachment: true,
        ..DocSpec::default()
    })
}

#[test]
fn reorder_round_trip_preserves_outlines_annotations_forms_and_metadata() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let bytes = rich_three_page_bytes()?;
    let mut doc = Document::open_from_bytes(&bytes, None)?;
    let summary = doc.reorder_pages(&[2, 3, 1])?;
    assert!(
        summary.warnings.iter().any(|w| w.contains("outline")),
        "rebuilt outlines must be reported: {:?}",
        summary.warnings
    );

    let out = dir.path().join("reordered.pdf");
    doc.save_as(&out, &WriteOptions::new())?;
    let reopened = Document::open(&out, None)?;
    assert_eq!(widths(&reopened), vec![500.0, 400.0, 612.0]);

    let info = reopened.inspect();
    let by_title: std::collections::BTreeMap<&str, Option<u32>> = info
        .outlines
        .iter()
        .map(|entry| (entry.title.as_str(), entry.page_number))
        .collect();
    assert_eq!(by_title.get("Alpha chapter"), Some(&Some(3)));
    assert_eq!(by_title.get("Bravo section"), Some(&Some(1)));
    assert_eq!(by_title.get("Charlie chapter"), Some(&Some(2)));

    // Page 1 (now page 3) carried the form widget plus two annotations.
    assert_eq!(info.pages[2].annotation_count, 3);
    assert_eq!(info.form_fields.len(), 1);
    assert_eq!(info.form_fields[0].name, "name");
    assert_eq!(info.embedded_files.len(), 1);
    assert_eq!(info.metadata.title.as_deref(), Some("Ops Fixture"));
    Ok(())
}

#[test]
fn removing_a_page_reports_dropped_outline_targets() -> TestResult<()> {
    let bytes = rich_three_page_bytes()?;
    let mut doc = Document::open_from_bytes(&bytes, None)?;
    let summary = doc.remove_pages(&[2])?;
    assert_eq!(summary.pages_after, 2);
    assert!(
        summary.warnings.iter().any(|w| w.contains("outline")),
        "dropped outline target must be reported: {:?}",
        summary.warnings
    );
    let info = doc.inspect();
    let titles: Vec<&str> = info.outlines.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, vec!["Alpha chapter", "Charlie chapter"]);
    assert_eq!(info.outlines[1].page_number, Some(2));
    Ok(())
}

#[test]
fn extract_pages_writes_subset_and_refuses_collision() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let bytes = rich_three_page_bytes()?;
    let src_path = write_in(dir.path(), "source.pdf", &bytes)?;
    let doc = Document::open(&src_path, None)?;

    let dest = dir.path().join("extracted.pdf");
    let summary = doc.extract_pages(&[3, 1], &dest, &WriteOptions::new())?;
    assert_eq!((summary.pages_before, summary.pages_after), (3, 2));
    let extracted = Document::open(&dest, None)?;
    assert_eq!(widths(&extracted), vec![400.0, 612.0]);
    let info = extracted.inspect();
    // Outlines to pages 3 and 1 survive (remapped); page 2's is dropped.
    let titles: Vec<&str> = info.outlines.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, vec!["Charlie chapter", "Alpha chapter"]);
    assert_eq!(info.outlines[0].page_number, Some(1));
    assert_eq!(info.outlines[1].page_number, Some(2));
    // The form lived on source page 1, now page 2 of the extract.
    assert_eq!(info.form_fields.len(), 1);
    assert_eq!(info.pages[1].annotation_count, 3);

    // Second extract to the same destination must collide cleanly.
    let dest_before = std::fs::read(&dest)?;
    let collide = doc.extract_pages(&[1], &dest, &WriteOptions::new());
    match collide {
        Ok(_) => return Err("extract over existing file unexpectedly succeeded".into()),
        Err(err) => assert_eq!(err.exit_code(), 6),
    }
    assert_eq!(std::fs::read(&dest)?, dest_before);
    // Duplicate/out-of-range selections fail before touching disk.
    assert!(
        doc.extract_pages(&[1, 1], &dir.path().join("nope.pdf"), &WriteOptions::new())
            .is_err()
    );
    assert!(!dir.path().join("nope.pdf").exists());
    Ok(())
}

#[test]
fn import_pages_copies_content_annotations_forms_and_outlines() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let dest_bytes = build_bytes(&DocSpec {
        pages: vec![PageSpec::new("dest page")],
        ..DocSpec::default()
    })?;
    let mut dest = Document::open_from_bytes(&dest_bytes, None)?;

    let src_bytes = build_bytes(&DocSpec {
        pages: vec![
            PageSpec::new("image page").sized(500.0, 700.0).with_image(),
            PageSpec::new("text page").sized(400.0, 400.0),
        ],
        outlines: vec![("Imported chapter".to_owned(), 1, 1)],
        annotations: true,
        form: true,
        ..DocSpec::default()
    })?;
    let source = Document::open_from_bytes(&src_bytes, None)?;

    let bad = dest.import_pages(&source, &[9]);
    assert!(bad.is_err());
    assert_eq!(dest.page_count(), 1);

    let summary = dest.import_pages(&source, &[1, 2])?;
    assert_eq!((summary.pages_before, summary.pages_after), (1, 3));
    assert_eq!(widths(&dest), vec![612.0, 500.0, 400.0]);

    let info = dest.inspect();
    assert_eq!(
        info.pages[1].annotation_count, 3,
        "annotations copied with the page"
    );
    assert_eq!(info.form_fields.len(), 1);
    assert_eq!(info.form_fields[0].name, "name");
    assert_eq!(info.outlines.len(), 1);
    assert_eq!(info.outlines[0].title, "Imported chapter");
    assert_eq!(info.outlines[0].page_number, Some(2));

    let rendered = dest.render_page_at_dpi(2, 72.0)?;
    let has_red = rendered
        .rgba8
        .chunks_exact(4)
        .any(|px| px[0] > 200 && px[1] < 80 && px[2] < 80);
    assert!(has_red, "imported image must render");

    // Round-trip through save/reopen keeps the imported structure.
    let out = dir.path().join("merged.pdf");
    dest.save_as(&out, &WriteOptions::new())?;
    let reopened = Document::open(&out, None)?;
    assert_eq!(widths(&reopened), vec![612.0, 500.0, 400.0]);
    assert_eq!(reopened.inspect().form_fields.len(), 1);
    Ok(())
}

#[test]
fn atomic_save_collision_faults_and_input_integrity() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let bytes = build_bytes(&DocSpec {
        pages: vec![PageSpec::new("atomic page")],
        ..DocSpec::default()
    })?;
    let input = write_in(dir.path(), "input.pdf", &bytes)?;
    let input_before = std::fs::read(&input)?;

    let mut doc = Document::open(&input, None)?;
    doc.append_blank_pages(1, &PageSize::LETTER)?;

    // Saving onto the input path without overwrite must collide.
    let onto_input = doc.save_as(&input, &WriteOptions::new());
    match onto_input {
        Ok(_) => return Err("save onto input unexpectedly succeeded".into()),
        Err(err) => assert_eq!(err.exit_code(), 6),
    }
    assert_eq!(
        std::fs::read(&input)?,
        input_before,
        "input must be byte-identical"
    );

    // Fault-injected write: no output file, no staging leftovers.
    let faulted_path = dir.path().join("faulted.pdf");
    let faulted = doc.save_as(
        &faulted_path,
        &WriteOptions::new().with_fault(FaultPoint::DiskFull),
    );
    assert!(faulted.is_err());
    assert!(!faulted_path.exists());
    let mut leftovers: Vec<String> = std::fs::read_dir(dir.path())?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::result::Result<_, _>>()?;
    leftovers.sort();
    assert_eq!(leftovers, vec!["input.pdf".to_owned()]);

    // Normal save to a fresh path reopens with the edited page count.
    let out = dir.path().join("out.pdf");
    doc.save_as(&out, &WriteOptions::new())?;
    let reopened = Document::open(&out, None)?;
    assert_eq!(reopened.page_count(), 2);
    assert_eq!(std::fs::read(&input)?, input_before);

    // Explicit overwrite of the input path is allowed and atomic.
    doc.save_as(&input, &WriteOptions::new().overwrite())?;
    let overwritten = Document::open(&input, None)?;
    assert_eq!(overwritten.page_count(), 2);
    Ok(())
}
