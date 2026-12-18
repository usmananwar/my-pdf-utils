//! Domain tests for the in-place editing session: command application,
//! 50-step undo/redo, save semantics, geometry scope, notices, and feature
//! preservation. All fixtures are generated at test time.

use std::path::{Path, PathBuf};

use mpdfu_editing::{
    EditCommand, EditSession, GeometryScope, ImageSource, PageSelection, TextStyle,
};
use mpdfu_engine::{
    Document, EncryptionWriteOptions, FontRequest, FontStyle, PageBox, PageGeometry,
};
use mpdfu_runtime::atomic_io::{FaultPoint, WriteOptions};
use mpdfu_runtime::key_store::Secret;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

#[allow(
    clippy::needless_pass_by_value,
    reason = "fixture builder consumes its object table"
)]
fn assemble(objects: Vec<(u32, String)>) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    for (number, body) in &objects {
        offsets.push((*number, out.len()));
        out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let xref_start = out.len();
    let size = objects.iter().map(|(number, _)| *number).max().unwrap_or(0) + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for number in 1..size {
        let offset = offsets
            .iter()
            .find(|(candidate, _)| *candidate == number)
            .map_or(0, |(_, offset)| *offset);
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_start}\n%%EOF\n")
            .as_bytes(),
    );
    out
}

/// Two-page document with two independent text runs on page 1 and one on
/// page 2, plus an outline entry and a text annotation on page 1.
fn fixture() -> Vec<u8> {
    let p1 = "BT /F1 14 Tf 20 150 Td (KEEP-ALPHA-11) Tj ET\n\
              BT /F1 14 Tf 20 120 Td (TARGET-BETA-22) Tj ET\n";
    let p2 = "BT /F1 14 Tf 20 150 Td (PAGE-TWO-33) Tj ET\n";
    let font = "<< /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";
    let objects: Vec<(u32, String)> = vec![
        (
            1,
            "<< /Type /Catalog /Pages 2 0 R /Outlines 20 0 R >>".to_owned(),
        ),
        (
            2,
            "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_owned(),
        ),
        (
            3,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R \
                 /Resources << /Font {font} >> /Annots [30 0 R] >>"
            ),
        ),
        (
            4,
            format!("<< /Length {} >>\nstream\n{p1}\nendstream", p1.len()),
        ),
        (
            5,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 6 0 R \
                 /Resources << /Font {font} >> >>"
            ),
        ),
        (
            6,
            format!("<< /Length {} >>\nstream\n{p2}\nendstream", p2.len()),
        ),
        (
            20,
            "<< /Type /Outlines /First 21 0 R /Last 21 0 R /Count 1 >>".to_owned(),
        ),
        (
            21,
            "<< /Title (Bookmark) /Parent 20 0 R /Dest [3 0 R /Fit] >>".to_owned(),
        ),
        (
            30,
            "<< /Type /Annot /Subtype /Text /Rect [10 10 30 30] /Contents (note) >>".to_owned(),
        ),
    ];
    assemble(objects)
}

fn write_fixture(dir: &Path, name: &str) -> TestResult<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, fixture())?;
    Ok(path)
}

fn bytes_contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn target_id(session: &EditSession, page: u32, text: &str) -> TestResult<String> {
    session
        .page(page)?
        .objects
        .into_iter()
        .find(|object| object.text.as_deref() == Some(text))
        .map(|object| object.id)
        .ok_or_else(|| format!("no object with text {text}").into())
}

fn rect(x: f64, y: f64) -> PageBox {
    PageBox {
        x1: x,
        y1: y,
        x2: x + 100.0,
        y2: y + 20.0,
    }
}

#[test]
fn edit_command_reopens_with_expected_text() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "input.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let id = target_id(&session, 1, "TARGET-BETA-22")?;
    let outcome = session.apply(&EditCommand::EditText {
        page: 1,
        id,
        text: "REPLACED-GAMMA-44".to_owned(),
        style: TextStyle::new().size(18.0).color([1.0, 0.0, 0.0]),
    })?;
    assert_eq!(outcome.changed_objects, 1);
    assert!(session.is_dirty());
    let out = dir.path().join("edited.pdf");
    let saved = session.save_as(&out, false)?;
    assert!(!session.is_dirty());
    assert!(saved.warnings.is_empty());
    let reopened = Document::open(&out, None)?;
    let mut doc = reopened;
    let bytes = doc.to_bytes()?;
    assert!(bytes_contains(&bytes, "REPLACED-GAMMA-44"));
    assert!(!bytes_contains(&bytes, "TARGET-BETA-22"));
    assert!(bytes_contains(&bytes, "KEEP-ALPHA-11"));
    Ok(())
}

#[test]
fn fifty_step_undo_redo_returns_to_identical_checkpoints() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "history.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let original = session.snapshot()?;
    let id = target_id(&session, 1, "TARGET-BETA-22")?;
    for _ in 0..50 {
        session.apply(&EditCommand::Move {
            page: 1,
            ids: vec![id.clone()],
            dx: 1.0,
            dy: 0.0,
        })?;
    }
    assert_eq!(session.undo_depth(), 50);
    let final_bytes = session.snapshot()?;
    assert_ne!(original, final_bytes);
    for _ in 0..50 {
        session.undo()?;
    }
    assert_eq!(session.undo_depth(), 0);
    assert_eq!(session.redo_depth(), 50);
    assert_eq!(
        session.snapshot()?,
        original,
        "undo must restore every checkpoint"
    );
    for _ in 0..50 {
        session.redo()?;
    }
    assert_eq!(session.undo_depth(), 50);
    assert_eq!(session.redo_depth(), 0);
    assert_eq!(
        session.snapshot()?,
        final_bytes,
        "redo must restore the final state"
    );
    Ok(())
}

#[test]
fn save_leaves_input_unchanged_until_explicit_overwrite() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "save-input.pdf")?;
    let before = std::fs::read(&input)?;
    let mut session = EditSession::open(&input, None)?;
    let id = target_id(&session, 1, "TARGET-BETA-22")?;
    session.apply(&EditCommand::EditText {
        page: 1,
        id,
        text: "SAVED-TEXT".to_owned(),
        style: TextStyle::new(),
    })?;
    assert_eq!(std::fs::read(&input)?, before);

    // Save As cannot silently replace the input.
    assert!(session.save_as(&input, false).is_err());
    let copy = dir.path().join("save-copy.pdf");
    session.save_as(&copy, false)?;
    assert!(bytes_contains(&std::fs::read(&input)?, "TARGET-BETA-22"));
    assert!(bytes_contains(&std::fs::read(&copy)?, "SAVED-TEXT"));

    // A second Save As without overwrite is refused (output collision).
    session.apply(&EditCommand::Move {
        page: 1,
        ids: vec![target_id(&session, 1, "SAVED-TEXT")?],
        dx: 2.0,
        dy: 0.0,
    })?;
    assert!(session.save_as(&copy, false).is_err());
    assert!(session.save_as(&copy, true).is_ok());

    assert!(session.save_overwrite(false).is_err());
    assert_eq!(std::fs::read(&input)?, before);
    let overwritten = session.save_overwrite(true)?;
    assert_eq!(overwritten.path, input);
    assert!(!bytes_contains(&std::fs::read(&input)?, "TARGET-BETA-22"));
    assert!(bytes_contains(&std::fs::read(&input)?, "SAVED-TEXT"));
    Ok(())
}

#[test]
#[allow(clippy::float_cmp, reason = "fixture geometry uses exact whole points")]
fn geometry_scope_applies_to_selection_or_all_pages() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "geometry.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let geometry = PageGeometry {
        media_box: Some(rect(0.0, 0.0)),
        crop_box: Some(rect(10.0, 10.0)),
        rotation: Some(90),
    };
    session.apply(&EditCommand::SetGeometry {
        pages: PageSelection::One(2),
        geometry,
    })?;
    let first = session.document().page_info(1)?;
    let second = session.document().page_info(2)?;
    assert_eq!(first.rotation_degrees, 0);
    assert_eq!(second.rotation_degrees, 90);
    assert_eq!(first.width_points, 300.0);
    // A 100x20 crop box displays as 20x100 after a 90-degree rotation.
    assert_eq!(second.width_points, 20.0);
    assert_eq!(second.height_points, 100.0);

    session.apply(&EditCommand::SetGeometry {
        pages: PageSelection::All,
        geometry: PageGeometry::rotation(180),
    })?;
    assert_eq!(session.document().page_info(1)?.rotation_degrees, 180);
    assert_eq!(session.document().page_info(2)?.rotation_degrees, 180);
    assert_eq!(GeometryScope::All, GeometryScope::All);
    let output = dir.path().join("geometry-reopened.pdf");
    session.save_as(&output, false)?;
    let reopened = Document::open(&output, None)?;
    assert_eq!(reopened.page_info(1)?.rotation_degrees, 180);
    let second = reopened.page_info(2)?;
    assert_eq!(second.rotation_degrees, 180);
    assert_eq!((second.width_points, second.height_points), (100.0, 20.0));
    let media = second.media_box.ok_or("reopened page has no media box")?;
    assert_eq!((media.width(), media.height()), (100.0, 20.0));
    let crop = second.crop_box.ok_or("reopened page has no crop box")?;
    assert_eq!((crop.width(), crop.height()), (100.0, 20.0));
    Ok(())
}

#[test]
fn font_substitution_and_scan_guidance_are_reported() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "notices.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let outcome = session.apply(&EditCommand::InsertText {
        page: 1,
        bounds: rect(20.0, 60.0),
        text: "SUBSTITUTED".to_owned(),
        style: TextStyle::new()
            .font(FontRequest::new("Deliberately Missing Family").style(FontStyle::Bold)),
    })?;
    assert_eq!(outcome.substitutions.len(), 1);
    assert!(outcome.substitutions[0].contains("Deliberately Missing Family"));
    assert!(
        session
            .notices()
            .iter()
            .any(|n| n.contains("Deliberately Missing Family"))
    );
    let standard = session.apply(&EditCommand::InsertText {
        page: 2,
        bounds: rect(20.0, 60.0),
        text: "STANDARD".to_owned(),
        style: TextStyle::new().font(FontRequest::new("Helvetica")),
    })?;
    assert!(standard.substitutions.is_empty());
    Ok(())
}

#[test]
fn feature_inventory_is_preserved_and_reported_clean() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "features.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let baseline = session.document().inspect();
    assert_eq!(baseline.outlines.len(), 1);
    assert_eq!(baseline.annotations.len(), 1);
    let id = target_id(&session, 1, "TARGET-BETA-22")?;
    session.apply(&EditCommand::EditText {
        page: 1,
        id,
        text: "PRESERVED".to_owned(),
        style: TextStyle::new(),
    })?;
    let out = dir.path().join("features-out.pdf");
    let saved = session.save_as(&out, false)?;
    assert!(
        saved.warnings.is_empty(),
        "unexpected loss report: {:?}",
        saved.warnings
    );
    let reopened = Document::open(&out, None)?;
    let after = reopened.inspect();
    assert_eq!(after.outlines.len(), baseline.outlines.len());
    assert_eq!(after.annotations.len(), baseline.annotations.len());
    assert_eq!(after.pages.len(), baseline.pages.len());
    Ok(())
}

#[test]
fn invalid_commands_leave_the_session_untouched() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "invalid.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let original = session.snapshot()?;
    assert!(
        session
            .apply(&EditCommand::Delete {
                page: 1,
                ids: Vec::new(),
            })
            .is_err()
    );
    assert!(
        session
            .apply(&EditCommand::Move {
                page: 9,
                ids: vec!["t0".to_owned()],
                dx: 1.0,
                dy: 0.0,
            })
            .is_err()
    );
    assert!(
        session
            .apply(&EditCommand::SetGeometry {
                pages: PageSelection::All,
                geometry: PageGeometry {
                    media_box: Some(rect(0.0, 0.0)),
                    crop_box: Some(PageBox {
                        x1: 0.0,
                        y1: 0.0,
                        x2: 0.0,
                        y2: 20.0,
                    }),
                    rotation: Some(90),
                },
            })
            .is_err()
    );
    assert!(session.undo().is_err());
    assert!(session.redo().is_err());
    assert_eq!(session.undo_depth(), 0);
    assert!(!session.is_dirty());
    assert_eq!(session.snapshot()?, original);
    Ok(())
}

#[test]
fn separate_sessions_survive_interleaved_switching() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let first_path = write_fixture(dir.path(), "tab-a.pdf")?;
    let second_path = dir.path().join("tab-b.pdf");
    std::fs::write(&second_path, fixture())?;
    let mut first = EditSession::open(&first_path, None)?;
    let mut second = EditSession::open(&second_path, None)?;
    let first_id = target_id(&first, 1, "TARGET-BETA-22")?;
    let second_id = target_id(&second, 1, "TARGET-BETA-22")?;
    let first_before = first.snapshot()?;
    let second_before = second.snapshot()?;

    first.apply(&EditCommand::EditText {
        page: 1,
        id: first_id,
        text: "TAB-A-EDIT".to_owned(),
        style: TextStyle::new(),
    })?;
    second.apply(&EditCommand::Move {
        page: 1,
        ids: vec![second_id],
        dx: 5.0,
        dy: 0.0,
    })?;
    assert_eq!(first.undo_depth(), 1);
    assert_eq!(second.undo_depth(), 1);
    assert_ne!(first.snapshot()?, first_before);
    assert_ne!(second.snapshot()?, second_before);

    first.undo()?;
    assert_eq!(
        first.snapshot()?,
        first_before,
        "tab A checkpoint survived tab B edits"
    );
    assert_ne!(
        second.snapshot()?,
        second_before,
        "tab B state was not disturbed"
    );
    Ok(())
}

#[test]
fn insert_image_and_extract_pages_images_through_the_session() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "images.pdf")?;
    let mut session = EditSession::open(&input, None)?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3])))
        .write_to(&mut png, image::ImageFormat::Png)?;
    session.apply(&EditCommand::InsertImage {
        page: 1,
        bounds: rect(20.0, 20.0),
        image: ImageSource::Bytes(png.into_inner()),
    })?;
    let out = dir.path().join("images-out.pdf");
    session.save_as(&out, false)?;
    let doc = Document::open(&out, None)?;
    assert_eq!(doc.embedded_images()?.len(), 1);
    let extracted_images = doc.extract_images(dir.path())?;
    assert_eq!(extracted_images.len(), 1);
    let pages = dir.path().join("extracted.pdf");
    doc.extract_pages(&[2], &pages, &WriteOptions::new())?;
    assert_eq!(Document::open(&pages, None)?.page_count(), 1);
    Ok(())
}

#[test]
fn encrypted_inputs_are_saved_unencrypted_with_a_warning() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let plain = write_fixture(dir.path(), "plain.pdf")?;
    let input = dir.path().join("encrypted.pdf");
    let mut document = Document::open(&plain, None)?;
    document.save_encrypted_as(
        &input,
        &EncryptionWriteOptions::new(
            Secret::from_text("editing-user"),
            Secret::from_text("editing-owner"),
        ),
        &WriteOptions::new(),
    )?;

    let password_error = EditSession::open(&input, Some("incorrect"))
        .err()
        .ok_or("an incorrect encrypted-input password unexpectedly succeeded")?;
    assert_eq!(
        password_error.category(),
        mpdfu_runtime::error::ErrorCategory::Password
    );
    let mut session = EditSession::open(&input, Some("editing-user"))?;
    assert!(session.was_encrypted());
    let out = dir.path().join("encrypted-out.pdf");
    let saved = session.save_as(&out, false)?;
    assert!(saved.warnings.iter().any(|w| w.contains("encrypted")));
    assert!(!Document::open(&out, None)?.was_encrypted());
    Ok(())
}

#[test]
fn atomic_save_failure_keeps_target_input_and_dirty_state() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = write_fixture(dir.path(), "atomic-input.pdf")?;
    let input_before = std::fs::read(&input)?;
    let mut session = EditSession::open(&input, None)?;
    session.apply(&EditCommand::Move {
        page: 1,
        ids: vec!["t0".to_owned()],
        dx: 4.0,
        dy: 0.0,
    })?;
    assert!(session.is_dirty());
    let target = dir.path().join("existing-output.pdf");
    let previous_target = b"previous target bytes";
    std::fs::write(&target, previous_target)?;

    let result = session.save_as_with_options(
        &target,
        &WriteOptions::new()
            .overwrite()
            .with_fault(FaultPoint::FailBeforePersist),
    );
    assert!(result.is_err());
    assert_eq!(std::fs::read(&target)?, previous_target);
    assert_eq!(std::fs::read(&input)?, input_before);
    assert!(session.is_dirty());
    assert_eq!(
        std::fs::read_dir(dir.path())?.count(),
        2,
        "failed atomic save must remove its staged temporary file"
    );
    let cancelled =
        session.save_as_with_options_and_check(&target, &WriteOptions::new().overwrite(), || {
            Err(mpdfu_runtime::MpdfuError::cancelled("test save"))
        });
    assert!(
        cancelled
            .as_ref()
            .is_err_and(|error| error.category() == mpdfu_runtime::error::ErrorCategory::Cancelled)
    );
    assert_eq!(std::fs::read(&target)?, previous_target);
    assert_eq!(std::fs::read(&input)?, input_before);
    assert!(session.is_dirty());
    assert_eq!(std::fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}
