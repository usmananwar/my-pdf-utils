//! Opening and inspection acceptance tests: versions, page geometry,
//! outlines, annotations, forms, attachments, metadata, linearized and
//! incremental inputs, and serde round-trips of the plain-data model.

mod common;

use std::path::Path;

use common::{
    DocSpec, PageSpec, TestResult, build_bytes, build_document, doc_bytes_modern,
    incremental_bytes, linearized_bytes, write_in,
};
use mpdfu_engine::PdfEngine;

fn rich_spec() -> DocSpec {
    DocSpec {
        version: "1.7".to_owned(),
        title: "Rich Fixture".to_owned(),
        pages: vec![
            PageSpec::new("First page").sized(612.0, 792.0),
            PageSpec::new("Second page")
                .sized(500.0, 700.0)
                .rotated(90)
                .cropped([0.0, 0.0, 250.0, 700.0]),
            PageSpec::new("Third page").sized(400.0, 400.0).with_image(),
        ],
        outlines: vec![
            ("Chapter 1".to_owned(), 1, 1),
            ("Section 1.1".to_owned(), 2, 2),
            ("Chapter 2".to_owned(), 1, 3),
        ],
        annotations: true,
        form: true,
        attachment: true,
        tagged: true,
        signature: true,
    }
}

#[test]
fn rich_fixture_inspection_matches_ground_truth() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let bytes = build_bytes(&rich_spec())?;
    let path = write_in(dir.path(), "rich.pdf", &bytes)?;
    let engine = PdfEngine::new();

    let info = engine.inspect_document(&path)?;
    assert_eq!(info.page_count, 3);
    assert_eq!(info.pdf_version, "1.7");
    assert!(!info.linearized);
    assert!(info.tagged);
    assert!(!info.encryption.encrypted);
    assert_eq!(info.pages.len(), 3);

    let first = &info.pages[0];
    assert_eq!(
        first.media_box.map(|b| (b.width(), b.height())),
        Some((612.0, 792.0))
    );
    assert_eq!((first.width_points, first.height_points), (612.0, 792.0));
    assert_eq!(first.rotation_degrees, 0);
    assert_eq!(first.annotation_count, 3, "text + link + form widget");

    let second = &info.pages[1];
    assert_eq!(second.rotation_degrees, 90);
    // Crop box 250x700 rotated 90 degrees displays as 700x250.
    assert_eq!((second.width_points, second.height_points), (700.0, 250.0));
    assert!(second.crop_box.is_some());

    let outline_titles: Vec<(&str, u32, Option<u32>)> = info
        .outlines
        .iter()
        .map(|entry| (entry.title.as_str(), entry.level, entry.page_number))
        .collect();
    assert_eq!(
        outline_titles,
        vec![
            ("Chapter 1", 1, Some(1)),
            ("Section 1.1", 2, Some(2)),
            ("Chapter 2", 1, Some(3)),
        ]
    );

    let subtypes: Vec<&str> = info
        .annotations
        .iter()
        .map(|a| a.subtype.as_str())
        .collect();
    assert!(subtypes.contains(&"Text"));
    assert!(subtypes.contains(&"Link"));
    assert!(subtypes.contains(&"Widget"));
    let note = info
        .annotations
        .iter()
        .find(|a| a.subtype == "Text")
        .ok_or("text annotation missing")?;
    assert_eq!(note.contents.as_deref(), Some("note text"));
    assert_eq!(note.title.as_deref(), Some("Note"));
    assert_eq!(
        note.rect.map(|r| (r.width(), r.height())),
        Some((20.0, 20.0))
    );

    assert_eq!(info.form_fields.len(), 1);
    assert_eq!(info.form_fields[0].name, "name");
    assert_eq!(info.form_fields[0].field_type, "Tx");
    assert_eq!(info.form_fields[0].value.as_deref(), Some("Ada Lovelace"));
    assert!(info.has_form);
    assert!(info.has_signatures);

    assert_eq!(info.embedded_files.len(), 1);
    assert_eq!(info.embedded_files[0].name, "data.txt");
    assert_eq!(
        info.embedded_files[0].description.as_deref(),
        Some("Fixture attachment")
    );
    assert_eq!(
        info.embedded_files[0].mime_type.as_deref(),
        Some("text/plain")
    );

    assert_eq!(info.metadata.title.as_deref(), Some("Rich Fixture"));
    assert_eq!(info.metadata.author.as_deref(), Some("Fixture Author"));
    assert_eq!(
        info.metadata.creator.as_deref(),
        Some("mpdfu-engine test fixtures")
    );
    assert_eq!(info.metadata.trapped.as_deref(), Some("False"));
    assert_eq!(
        info.metadata.custom.get("CustomKey").map(String::as_str),
        Some("custom-value")
    );

    // The plain-data model serialises to JSON and round-trips.
    let json = serde_json::to_string(&info)?;
    assert!(json.contains("Rich Fixture"));
    assert!(json.contains("\"page_count\":3"));
    let decoded: mpdfu_engine::DocumentInfo = serde_json::from_str(&json)?;
    assert_eq!(decoded, info);
    Ok(())
}

#[test]
fn supported_versions_open_with_their_header_version() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    for version in ["1.0", "1.1", "1.3", "1.4", "1.5", "1.6", "1.7", "2.0"] {
        let spec = DocSpec {
            version: version.to_owned(),
            pages: vec![PageSpec::new("version probe"), PageSpec::new("second")],
            ..DocSpec::default()
        };
        let path = write_in(dir.path(), &format!("v{version}.pdf"), &build_bytes(&spec)?)?;
        let info = engine.inspect_document(&path)?;
        assert_eq!(info.pdf_version, version);
        assert_eq!(info.page_count, 2);
    }
    Ok(())
}

#[test]
fn linearized_dictionary_fixture_opens() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    let path = write_in(dir.path(), "linearized.pdf", &linearized_bytes())?;
    let info = engine.inspect_document(&path)?;
    assert!(info.linearized);
    assert_eq!(info.page_count, 1);
    assert_eq!(info.pdf_version, "1.7");
    assert_eq!(info.metadata.title.as_deref(), Some("Linearized Fixture"));
    Ok(())
}

#[test]
fn modern_object_and_xref_streams_open() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    let spec = DocSpec {
        pages: vec![PageSpec::new("modern one"), PageSpec::new("modern two")],
        ..DocSpec::default()
    };
    let mut doc = build_document(&spec)?;
    let bytes = doc_bytes_modern(&mut doc)?;
    let path = write_in(dir.path(), "modern.pdf", &bytes)?;
    let info = engine.inspect_document(&path)?;
    assert_eq!(info.page_count, 2);
    Ok(())
}

#[test]
fn incremental_revision_wins_on_open() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let engine = PdfEngine::new();
    let original = build_bytes(&DocSpec {
        title: "Original Title".to_owned(),
        ..DocSpec::default()
    })?;
    let revised = incremental_bytes(&original, "Revised Title")?;
    assert!(revised.len() > original.len());
    let path = write_in(dir.path(), "incremental.pdf", &revised)?;
    let info = engine.inspect_document(&path)?;
    assert_eq!(info.metadata.title.as_deref(), Some("Revised Title"));
    assert_eq!(info.page_count, 1);
    Ok(())
}

#[test]
fn open_from_bytes_and_file_errors() -> TestResult<()> {
    let engine = PdfEngine::new();
    let bytes = build_bytes(&DocSpec::default())?;
    let doc = engine.open(Path::new("unused.pdf"), None);
    assert!(doc.is_err(), "path-based open of a missing file must fail");

    let from_bytes = mpdfu_engine::Document::open_from_bytes(&bytes, None)?;
    assert_eq!(from_bytes.page_count(), 1);
    assert_eq!(
        from_bytes.inspect().metadata.title.as_deref(),
        Some("Fixture Document")
    );
    assert!(from_bytes.source_path().is_none());

    let missing = engine.open(Path::new("definitely/no/such/file.pdf"), None);
    match missing {
        Ok(_) => return Err("missing file unexpectedly opened".into()),
        Err(err) => {
            assert_eq!(err.exit_code(), 3);
            assert!(err.to_string().contains("no/such/file.pdf"));
        }
    }
    // A directory is not a readable document file.
    let dir = tempfile::tempdir()?;
    let as_dir = engine.open(dir.path(), None);
    match as_dir {
        Ok(_) => return Err("directory unexpectedly opened as a document".into()),
        Err(err) => assert_eq!(err.exit_code(), 3),
    }
    Ok(())
}

#[test]
fn empty_page_tree_document_opens_and_accepts_blank_pages() -> TestResult<()> {
    // lopdf reads a zero-page document with a readable (empty) /Kids
    // array; the engine accepts it and page operations can grow it.
    let objects: Vec<(u32, String)> = vec![
        (1, "<< /Title (Empty) >>".to_owned()),
        (
            2,
            "<< /Type /Pages /Kids [] /Count 0 /MediaBox [0 0 612 792] >>".to_owned(),
        ),
        (3, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()),
    ];
    let bytes = common::raw_pdf(&objects, 3, 1, "1.7");
    let mut doc = mpdfu_engine::Document::open_from_bytes(&bytes, None)?;
    assert_eq!(doc.page_count(), 0);
    let summary = doc.append_blank_pages(1, &mpdfu_engine::PageSize::LETTER)?;
    assert_eq!(summary.pages_after, 1);
    Ok(())
}
