//! Acceptance tests for the page-domain engine additions: in-memory
//! extraction, outline replacement, timestamp normalisation, and `AcroForm`
//! collision policies.

mod common;

use common::{DocSpec, PageSpec, TestResult, build_bytes};
use mpdfu_engine::{Document, FormFieldCollisionPolicy, OutlineEntry};

fn widths(doc: &Document) -> Vec<f64> {
    doc.inspect().pages.iter().map(|p| p.width_points).collect()
}

fn rich_three_page_bytes() -> TestResult<Vec<u8>> {
    build_bytes(&DocSpec {
        title: "API Fixture".to_owned(),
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
        form: true,
        ..DocSpec::default()
    })
}

#[test]
fn extract_to_document_keeps_the_source_and_retargets_outlines() -> TestResult<()> {
    let doc = Document::open_from_bytes(&rich_three_page_bytes()?, None)?;
    let (extracted, summary) = doc.extract_to_document(&[3, 1])?;
    assert_eq!((summary.pages_before, summary.pages_after), (3, 2));
    assert_eq!(widths(&extracted), vec![400.0, 612.0]);
    // The source is untouched.
    assert_eq!(doc.page_count(), 3);
    assert_eq!(widths(&doc), vec![612.0, 500.0, 400.0]);

    let info = extracted.inspect();
    let targets: Vec<(&str, Option<u32>)> = info
        .outlines
        .iter()
        .map(|entry| (entry.title.as_str(), entry.page_number))
        .collect();
    assert_eq!(
        targets,
        vec![("Charlie chapter", Some(1)), ("Alpha chapter", Some(2))]
    );

    // Rejections leave everything untouched.
    for bad in [vec![], vec![9], vec![1, 1]] {
        assert!(doc.extract_to_document(&bad).is_err(), "{bad:?}");
    }
    Ok(())
}

#[test]
fn replace_outlines_sets_entries_and_skips_missing_targets() -> TestResult<()> {
    let mut doc = Document::open_from_bytes(&rich_three_page_bytes()?, None)?;
    let summary = doc.replace_outlines(&[
        OutlineEntry {
            title: "Second".to_owned(),
            page_number: Some(2),
            level: 1,
        },
        OutlineEntry {
            title: "Ghost".to_owned(),
            page_number: Some(99),
            level: 1,
        },
        OutlineEntry {
            title: "No target".to_owned(),
            page_number: None,
            level: 1,
        },
    ])?;
    assert!(
        summary
            .warnings
            .iter()
            .any(|warning| warning.contains("2 outline")),
        "{:?}",
        summary.warnings
    );
    let info = doc.inspect();
    assert_eq!(info.outlines.len(), 1);
    assert_eq!(info.outlines[0].title, "Second");
    assert_eq!(info.outlines[0].page_number, Some(2));

    doc.replace_outlines(&[])?;
    assert!(doc.inspect().outlines.is_empty());
    Ok(())
}

#[test]
fn normalize_timestamps_overwrites_information_dates() -> TestResult<()> {
    let mut doc = Document::open_from_bytes(&rich_three_page_bytes()?, None)?;
    let before = doc.inspect().metadata;
    assert_ne!(before.creation_date.as_deref(), Some("D:20000101000000Z"));
    doc.normalize_timestamps("D:20000101000000Z")?;
    let after = doc.inspect().metadata;
    assert_eq!(after.creation_date.as_deref(), Some("D:20000101000000Z"));
    assert_eq!(
        after.modification_date.as_deref(),
        Some("D:20000101000000Z")
    );
    assert_eq!(after.title.as_deref(), Some("API Fixture"));
    Ok(())
}

#[test]
fn form_collision_policies_rename_keep_and_drop() -> TestResult<()> {
    let bytes = rich_three_page_bytes()?;
    let mut merged = Document::open_from_bytes(&bytes, None)?;
    let second = Document::open_from_bytes(&bytes, None)?;
    merged.import_pages(&second, &[1])?;

    let collisions = merged.form_field_collisions();
    assert_eq!(collisions.len(), 1, "{collisions:?}");
    assert_eq!(collisions[0].name, "name");
    assert_eq!(collisions[0].occurrences, 2);

    let report = merged.resolve_form_field_collisions(FormFieldCollisionPolicy::Rename)?;
    assert_eq!(report.renamed.len(), 1);
    assert_eq!(report.renamed[0].from, "name");
    assert_eq!(report.renamed[0].to, "name_2");
    let mut names: Vec<String> = merged
        .inspect()
        .form_fields
        .iter()
        .map(|field| field.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, vec!["name".to_owned(), "name_2".to_owned()]);
    assert!(merged.form_field_collisions().is_empty());

    // Keep leaves the duplicate names in place.
    let mut kept = Document::open_from_bytes(&bytes, None)?;
    let other = Document::open_from_bytes(&bytes, None)?;
    kept.import_pages(&other, &[1])?;
    let report = kept.resolve_form_field_collisions(FormFieldCollisionPolicy::Keep)?;
    assert!(report.renamed.is_empty());
    assert_eq!(report.collisions.len(), 1);
    assert_eq!(kept.form_field_collisions().len(), 1);

    // Drop removes the interactive form entirely.
    let mut dropped = Document::open_from_bytes(&bytes, None)?;
    let third = Document::open_from_bytes(&bytes, None)?;
    dropped.import_pages(&third, &[1])?;
    let report = dropped.resolve_form_field_collisions(FormFieldCollisionPolicy::Drop)?;
    assert!(report.dropped_fields > 0);
    let info = dropped.inspect();
    assert!(info.form_fields.is_empty());
    assert!(!info.has_form);
    assert!(
        info.annotations
            .iter()
            .all(|annotation| annotation.subtype != "Widget")
    );
    Ok(())
}
