//! `AcroForm` editing acceptance tests: inspection, fill, create, edit,
//! move/resize, delete, reset, tab order, flatten, XFA limitation, and
//! encrypted inputs, all on generated fixtures.

#![allow(
    clippy::similar_names,
    reason = "page and widget ids intentionally read alike in the fixture"
)]

mod common;

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use lopdf::{Dictionary, Object, ObjectId, Stream};
use mpdfu_engine::{
    AcroFieldEdit, AcroFieldKind, Document, FlattenOptions, NewAcroField, PageBox, PushButtonAction,
};
use mpdfu_runtime::atomic_io::WriteOptions;

type TestResult<T> = Result<T, Box<dyn Error>>;

use common::{arr, dict, name_obj, num, str_obj};

/// Build a two-page `AcroForm` fixture covering every field type.
#[allow(
    clippy::too_many_lines,
    reason = "linear fixture assembly for every field type"
)]
fn form_document() -> TestResult<lopdf::Document> {
    let mut doc = lopdf::Document::with_version("1.7");
    let font_id = doc.add_object(dict(&[
        ("Type", name_obj("Font")),
        ("Subtype", name_obj("Type1")),
        ("BaseFont", name_obj("Helvetica")),
    ]));
    let pages_id = doc.new_object_id();
    let mut page_ids = Vec::new();
    for index in 0..2_u32 {
        let content = format!(
            "0 0 1 rg 20 20 100 40 re f 0 g BT /F1 12 Tf 30 700 Td (page {}) Tj ET",
            index + 1
        );
        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            content.into_bytes(),
        )));
        let page_id = doc.new_object_id();
        doc.objects.insert(
            page_id,
            Object::Dictionary(dict(&[
                ("Type", name_obj("Page")),
                ("Parent", Object::Reference(pages_id)),
                (
                    "MediaBox",
                    arr(vec![num(0.0), num(0.0), num(612.0), num(792.0)]),
                ),
                (
                    "Resources",
                    dict(&[("Font", dict(&[("F1", Object::Reference(font_id))]).into())]).into(),
                ),
                ("Contents", Object::Reference(content_id)),
            ])),
        );
        page_ids.push(page_id);
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name_obj("Pages")),
            (
                "Kids",
                arr(page_ids.iter().map(|id| Object::Reference(*id)).collect()),
            ),
            ("Count", Object::Integer(2)),
        ])),
    );
    let page_one = page_ids[0];
    let page_two = page_ids[1];

    let mut widgets: Vec<(u32, ObjectId)> = Vec::new();
    let mut field_entries: Vec<Object> = Vec::new();
    let mut next_widget = |doc: &mut lopdf::Document, page: ObjectId, rect: [f64; 4]| -> ObjectId {
        let widget = doc.add_object(dict(&[
            ("Type", name_obj("Annot")),
            ("Subtype", name_obj("Widget")),
            (
                "Rect",
                arr(vec![num(rect[0]), num(rect[1]), num(rect[2]), num(rect[3])]),
            ),
            ("P", Object::Reference(page)),
            ("F", Object::Integer(4)),
        ]));
        widgets.push((if page == page_one { 1 } else { 2 }, widget));
        widget
    };

    // Nested parent with two text children.
    let name_w = next_widget(&mut doc, page_one, [40.0, 700.0, 300.0, 722.0]);
    let name_f = doc.add_object(dict(&[
        ("FT", name_obj("Tx")),
        ("T", str_obj("name")),
        ("V", str_obj("Ada Lovelace")),
        ("DV", str_obj("Ada")),
        ("TU", str_obj("Full name")),
        ("DA", str_obj("/Helv 12 Tf 0 g")),
        ("Kids", arr(vec![Object::Reference(name_w)])),
    ]));
    set_parent(&mut doc, name_w, name_f);
    let age_w = next_widget(&mut doc, page_one, [40.0, 660.0, 200.0, 682.0]);
    let age_f = doc.add_object(dict(&[
        ("FT", name_obj("Tx")),
        ("T", str_obj("age")),
        ("DA", str_obj("/Helv 10 Tf 0 0 1 rg")),
        ("Ff", Object::Integer(1)),
        ("Kids", arr(vec![Object::Reference(age_w)])),
    ]));
    set_parent(&mut doc, age_w, age_f);
    let person_f = doc.add_object(dict(&[
        ("T", str_obj("person")),
        (
            "Kids",
            arr(vec![Object::Reference(name_f), Object::Reference(age_f)]),
        ),
    ]));
    field_entries.push(Object::Reference(person_f));

    // Checkbox.
    let agree_w = next_widget(&mut doc, page_one, [40.0, 620.0, 60.0, 640.0]);
    let agree_f = doc.add_object(dict(&[
        ("FT", name_obj("Btn")),
        ("T", str_obj("agree")),
        ("V", name_obj("Off")),
        ("Kids", arr(vec![Object::Reference(agree_w)])),
    ]));
    set_parent(&mut doc, agree_w, agree_f);
    field_entries.push(Object::Reference(agree_f));

    // Radio group with two widgets.
    let red_w = next_widget(&mut doc, page_one, [40.0, 580.0, 60.0, 600.0]);
    let blue_w = next_widget(&mut doc, page_one, [40.0, 550.0, 60.0, 570.0]);
    let color_f = doc.add_object(dict(&[
        ("FT", name_obj("Btn")),
        ("T", str_obj("color")),
        ("Ff", Object::Integer(1 << 15)),
        ("Opt", arr(vec![str_obj("Red"), str_obj("Blue")])),
        (
            "Kids",
            arr(vec![Object::Reference(red_w), Object::Reference(blue_w)]),
        ),
    ]));
    set_parent(&mut doc, red_w, color_f);
    set_parent(&mut doc, blue_w, color_f);
    field_entries.push(Object::Reference(color_f));

    // Combo box.
    let country_w = next_widget(&mut doc, page_two, [40.0, 700.0, 220.0, 722.0]);
    let country_f = doc.add_object(dict(&[
        ("FT", name_obj("Ch")),
        ("T", str_obj("country")),
        ("Ff", Object::Integer(1 << 17)),
        ("V", str_obj("France")),
        ("Opt", arr(vec![str_obj("Germany"), str_obj("France")])),
        ("Kids", arr(vec![Object::Reference(country_w)])),
    ]));
    set_parent(&mut doc, country_w, country_f);
    field_entries.push(Object::Reference(country_f));

    // Multi-select list box.
    let tags_w = next_widget(&mut doc, page_two, [40.0, 600.0, 220.0, 690.0]);
    let tags_f = doc.add_object(dict(&[
        ("FT", name_obj("Ch")),
        ("T", str_obj("tags")),
        ("Ff", Object::Integer(1 << 21)),
        (
            "Opt",
            arr(vec![str_obj("alpha"), str_obj("beta"), str_obj("gamma")]),
        ),
        ("Kids", arr(vec![Object::Reference(tags_w)])),
    ]));
    set_parent(&mut doc, tags_w, tags_f);
    field_entries.push(Object::Reference(tags_f));

    // Push button with a declared action (never a value).
    let submit_w = next_widget(&mut doc, page_two, [40.0, 520.0, 140.0, 550.0]);
    let submit_f = doc.add_object(dict(&[
        ("FT", name_obj("Btn")),
        ("T", str_obj("submit")),
        ("Ff", Object::Integer(1 << 16)),
        (
            "A",
            dict(&[
                ("S", name_obj("URI")),
                ("URI", str_obj("https://example.invalid/")),
            ])
            .into(),
        ),
        ("MK", dict(&[("CA", str_obj("Submit"))]).into()),
        ("Kids", arr(vec![Object::Reference(submit_w)])),
    ]));
    set_parent(&mut doc, submit_w, submit_f);
    field_entries.push(Object::Reference(submit_f));

    // Signature field.
    let sig_w = next_widget(&mut doc, page_two, [40.0, 450.0, 240.0, 500.0]);
    let sig_f = doc.add_object(dict(&[
        ("FT", name_obj("Sig")),
        ("T", str_obj("sig")),
        ("Kids", arr(vec![Object::Reference(sig_w)])),
    ]));
    set_parent(&mut doc, sig_w, sig_f);
    field_entries.push(Object::Reference(sig_f));

    // Duplicate name, used to prove fill refuses ambiguity.
    let dup_w1 = next_widget(&mut doc, page_two, [300.0, 700.0, 400.0, 720.0]);
    let dup_f1 = doc.add_object(dict(&[
        ("FT", name_obj("Tx")),
        ("T", str_obj("dup")),
        ("Kids", arr(vec![Object::Reference(dup_w1)])),
    ]));
    set_parent(&mut doc, dup_w1, dup_f1);
    let dup_w2 = next_widget(&mut doc, page_two, [300.0, 660.0, 400.0, 680.0]);
    let dup_f2 = doc.add_object(dict(&[
        ("FT", name_obj("Tx")),
        ("T", str_obj("dup")),
        ("Kids", arr(vec![Object::Reference(dup_w2)])),
    ]));
    set_parent(&mut doc, dup_w2, dup_f2);
    field_entries.push(Object::Reference(dup_f1));
    field_entries.push(Object::Reference(dup_f2));

    // Attach widgets to their pages in a deliberately scrambled order.
    for (page_number, widget) in &widgets {
        let page_id = if *page_number == 1 {
            page_one
        } else {
            page_two
        };
        append_annots(&mut doc, page_id, *widget)?;
    }
    if let Ok(page) = doc.get_dictionary_mut(page_two) {
        if let Ok(Object::Array(items)) = page.get_mut(b"Annots") {
            items.reverse();
        }
    }

    let acroform_id = doc.add_object(dict(&[
        ("Fields", arr(field_entries)),
        ("DA", str_obj("/Helv 0 Tf 0 g")),
        (
            "DR",
            dict(&[("Font", dict(&[("Helv", Object::Reference(font_id))]).into())]).into(),
        ),
    ]));
    let catalog_id = doc.add_object(dict(&[
        ("Type", name_obj("Catalog")),
        ("Pages", Object::Reference(pages_id)),
        ("AcroForm", Object::Reference(acroform_id)),
    ]));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.trailer.set(
        "ID",
        arr(vec![str_obj("fixture-id-001"), str_obj("fixture-id-001")]),
    );
    Ok(doc)
}

fn set_parent(doc: &mut lopdf::Document, widget: ObjectId, parent: ObjectId) {
    if let Ok(dict) = doc.get_dictionary_mut(widget) {
        dict.set("Parent", Object::Reference(parent));
    }
}

fn append_annots(doc: &mut lopdf::Document, page: ObjectId, widget: ObjectId) -> TestResult<()> {
    let page_dict = doc.get_dictionary_mut(page)?;
    match page_dict.get_mut(b"Annots") {
        Ok(Object::Array(items)) => items.push(Object::Reference(widget)),
        _ => page_dict.set("Annots", arr(vec![Object::Reference(widget)])),
    }
    Ok(())
}

fn fixture_bytes() -> TestResult<Vec<u8>> {
    let mut doc = form_document()?;
    doc.compress();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

fn open_fixture() -> TestResult<Document> {
    Ok(Document::open_from_bytes(&fixture_bytes()?, None)?)
}

fn save_to(doc: &mut Document, path: &Path) -> TestResult<()> {
    doc.save_as(path, &WriteOptions::new())?;
    Ok(())
}

/// Ground-truth counts from a saved file.
fn widget_count(path: &Path) -> TestResult<usize> {
    let doc = lopdf::Document::load(path)?;
    let mut count = 0;
    for page in doc.get_pages().values() {
        let Ok(page) = doc.get_dictionary(*page) else {
            continue;
        };
        let Some(items) = page
            .get(b"Annots")
            .ok()
            .and_then(|o| doc.dereference(o).ok().map(|(_, r)| r))
            .and_then(|o| o.as_array().ok())
        else {
            continue;
        };
        for item in items {
            let resolved = item
                .as_reference()
                .ok()
                .and_then(|id| doc.get_dictionary(id).ok());
            if resolved
                .and_then(|d| d.get(b"Subtype").ok())
                .and_then(|o| o.as_name().ok())
                == Some(b"Widget")
            {
                count += 1;
            }
        }
    }
    Ok(count)
}

fn contains_pixel(
    buffer: &mpdfu_engine::RenderedPage,
    predicate: impl Fn([u8; 4]) -> bool,
) -> bool {
    buffer
        .rgba8
        .chunks_exact(4)
        .any(|pixel| predicate([pixel[0], pixel[1], pixel[2], pixel[3]]))
}

#[test]
fn inspection_reports_every_field_type_and_tab_order() -> TestResult<()> {
    let document = open_fixture()?;
    let report = document.acroform_report();
    assert!(report.has_acroform);
    assert!(!report.xfa.present);
    let by_name: BTreeMap<&str, &mpdfu_engine::AcroFieldInfo> =
        report.fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(by_name["person.name"].kind, AcroFieldKind::Text);
    assert_eq!(
        by_name["person.name"].value.as_deref(),
        Some("Ada Lovelace")
    );
    assert_eq!(by_name["person.name"].tooltip.as_deref(), Some("Full name"));
    assert_eq!(by_name["person.age"].kind, AcroFieldKind::Text);
    assert!(by_name["person.age"].read_only);
    assert_eq!(by_name["agree"].kind, AcroFieldKind::CheckBox);
    assert_eq!(by_name["color"].kind, AcroFieldKind::RadioGroup);
    assert_eq!(by_name["country"].kind, AcroFieldKind::ComboBox);
    assert_eq!(by_name["tags"].kind, AcroFieldKind::ListBox);
    assert_eq!(by_name["submit"].kind, AcroFieldKind::PushButton);
    assert_eq!(by_name["sig"].kind, AcroFieldKind::Signature);
    assert_eq!(report.signature_fields, 1);
    assert_eq!(report.push_buttons, 1);
    assert_eq!(by_name["person.name"].page_numbers, vec![1]);
    assert_eq!(by_name["country"].page_numbers, vec![2]);
    assert_eq!(by_name["color"].widget_count, 2);
    assert_eq!(by_name["country"].options, vec!["Germany", "France"]);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("'dup' is duplicated"))
    );
    // Document tab order follows the field tree; page order follows /Annots.
    let first = report
        .document_tab_order
        .first()
        .cloned()
        .unwrap_or_default();
    assert_eq!(first, "person.name");
    let page_two = report
        .page_tab_orders
        .iter()
        .find(|p| p.page_number == 2)
        .cloned()
        .unwrap_or_default();
    assert!(!page_two.field_names.is_empty());
    Ok(())
}

#[test]
fn fill_all_value_bearing_types_persists_after_reopen() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("filled.pdf");
    let mut document = open_fixture()?;
    document.fill_form_field("person.name", &["Grace Hopper".to_owned()])?;
    document.fill_form_field("person.age", &["37".to_owned()])?;
    document.fill_form_field("agree", &["Yes".to_owned()])?;
    document.fill_form_field("color", &["Blue".to_owned()])?;
    document.fill_form_field("country", &["Germany".to_owned()])?;
    document.fill_form_field("tags", &["alpha".to_owned(), "gamma".to_owned()])?;
    save_to(&mut document, &output)?;

    let reopened = Document::open(&output, None)?;
    let report = reopened.acroform_report();
    let by_name: BTreeMap<&str, &mpdfu_engine::AcroFieldInfo> =
        report.fields.iter().map(|f| (f.name.as_str(), f)).collect();
    assert_eq!(
        by_name["person.name"].value.as_deref(),
        Some("Grace Hopper")
    );
    assert_eq!(by_name["person.age"].value.as_deref(), Some("37"));
    assert_eq!(by_name["agree"].value.as_deref(), Some("Yes"));
    assert_eq!(by_name["color"].value.as_deref(), Some("Blue"));
    assert_eq!(by_name["country"].value.as_deref(), Some("Germany"));
    assert_eq!(by_name["tags"].values, vec!["alpha", "gamma"]);
    // Appearances were generated for every widget.
    let raw = lopdf::Document::load(&output)?;
    let mut with_appearance = 0;
    for page in raw.get_pages().values() {
        if let Ok(page_dict) = raw.get_dictionary(*page) {
            if let Ok(items) = page_dict.get(b"Annots").and_then(|o| o.as_array()) {
                for item in items {
                    if let Some(widget) = item
                        .as_reference()
                        .ok()
                        .and_then(|id| raw.get_dictionary(id).ok())
                    {
                        if widget.has(b"AP") {
                            with_appearance += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(
        with_appearance >= 7,
        "only {with_appearance} widgets have appearances"
    );
    Ok(())
}

#[test]
fn fill_refuses_push_button_signature_and_duplicates() -> TestResult<()> {
    let mut document = open_fixture()?;
    let push = document.fill_form_field("submit", &["x".to_owned()]);
    assert!(push.is_err());
    if let Err(err) = push {
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("push button"));
    }
    let signature = document.fill_form_field("sig", &["x".to_owned()]);
    assert!(signature.is_err());
    if let Err(err) = signature {
        assert_eq!(err.exit_code(), 5);
        assert!(err.to_string().contains("signature field"));
    }
    let duplicate = document.fill_form_field("dup", &["x".to_owned()]);
    assert!(duplicate.is_err());
    if let Err(err) = duplicate {
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("duplicated"));
    }
    let missing = document.fill_form_field("nope", &["x".to_owned()]);
    assert!(missing.is_err());
    Ok(())
}

#[test]
fn create_edit_move_delete_and_sibling_safety() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("edited.pdf");
    let mut document = open_fixture()?;
    let rect = PageBox {
        x1: 100.0,
        y1: 100.0,
        x2: 300.0,
        y2: 140.0,
    };
    document.create_form_field(
        &NewAcroField::new("contact.email", AcroFieldKind::Text)
            .on_page(2)
            .at(rect)
            .with_value("ada@example.invalid"),
    )?;
    let mut check = NewAcroField::new("contact.subscribe", AcroFieldKind::CheckBox)
        .on_page(2)
        .at(rect);
    check.tooltip = Some("Subscribe".to_owned());
    document.create_form_field(&check)?;
    document.create_form_field(
        &NewAcroField::new("contact.plan", AcroFieldKind::RadioGroup)
            .on_page(1)
            .at(rect),
    )?;
    document.create_form_field(
        &NewAcroField::new("contact.notes", AcroFieldKind::ListBox)
            .on_page(1)
            .at(rect),
    )?;
    document.create_form_field(
        &NewAcroField::new("contact.go", AcroFieldKind::PushButton)
            .on_page(1)
            .at(rect),
    )?;
    document.create_form_field(
        &NewAcroField::new("contact.sign", AcroFieldKind::Signature)
            .on_page(1)
            .at(rect),
    )?;
    // Duplicate creation is refused.
    let duplicate = document.create_form_field(
        &NewAcroField::new("contact.email", AcroFieldKind::Text)
            .on_page(1)
            .at(rect),
    );
    assert!(duplicate.is_err());

    document.edit_form_field(
        "contact.email",
        &AcroFieldEdit {
            new_name: Some("contact.mail".to_owned()),
            tooltip: Some("E-mail".to_owned()),
            required: Some(true),
            read_only: Some(true),
            rect: Some(PageBox {
                x1: 120.0,
                y1: 120.0,
                x2: 320.0,
                y2: 160.0,
            }),
            page_number: Some(1),
            font_size: Some(14.0),
            color: Some([1.0, 0.0, 0.0]),
            alignment: Some(mpdfu_engine::FieldAlignment::Center),
            ..AcroFieldEdit::new()
        },
    )?;
    document.delete_form_field("contact.subscribe")?;
    save_to(&mut document, &output)?;

    let reopened = Document::open(&output, None)?;
    let report = reopened.acroform_report();
    let names = report.field_names();
    assert!(
        names.contains(&"contact.mail".to_owned()),
        "names: {names:?}"
    );
    assert!(!names.contains(&"contact.subscribe".to_owned()));
    assert!(names.contains(&"contact.plan".to_owned()));
    assert!(!names.contains(&"contact.email".to_owned()));
    let mail = report.field("contact.mail").cloned();
    assert!(mail.is_some());
    if let Some(mail) = mail {
        assert!(mail.required);
        assert!(mail.read_only);
        assert_eq!(mail.tooltip.as_deref(), Some("E-mail"));
        assert_eq!(mail.page_numbers, vec![1]);
        let rect = mail.rect.unwrap_or(PageBox {
            x1: 0.0,
            y1: 0.0,
            x2: 0.0,
            y2: 0.0,
        });
        assert!((rect.x1 - 120.0).abs() < 0.01);
        assert!((rect.y2 - 160.0).abs() < 0.01);
    }
    // Sibling fields survived.
    assert!(names.contains(&"person.name".to_owned()));
    assert!(names.contains(&"person.age".to_owned()));
    Ok(())
}

#[test]
fn tab_order_edits_update_field_and_page_sequences() -> TestResult<()> {
    let mut document = open_fixture()?;
    document.resolve_form_field_collisions(mpdfu_engine::FormFieldCollisionPolicy::Rename)?;
    let report = document.acroform_report();
    let mut order = report.document_tab_order.clone();
    order.reverse();
    document.set_form_tab_order(&order)?;
    let (document_order, page_orders) = document.form_tab_order();
    assert_eq!(document_order, order);
    assert!(page_orders.iter().any(|p| p.page_number == 1));

    let invalid = document.set_form_tab_order(&["only-one".to_owned()]);
    assert!(invalid.is_err());

    let page_one = page_orders
        .iter()
        .find(|p| p.page_number == 1)
        .cloned()
        .unwrap_or_default();
    let mut page_order = page_one.field_names.clone();
    page_order.reverse();
    document.set_page_tab_order(1, &page_order)?;
    let (_, page_orders) = document.form_tab_order();
    let page_one_after = page_orders
        .iter()
        .find(|p| p.page_number == 1)
        .cloned()
        .unwrap_or_default();
    assert_eq!(page_one_after.field_names, page_order);
    Ok(())
}

#[test]
fn reset_restores_defaults_only_for_the_subset() -> TestResult<()> {
    let mut document = open_fixture()?;
    document.fill_form_field("person.name", &["Changed".to_owned()])?;
    document.fill_form_field("person.age", &["99".to_owned()])?;
    let summary = document.reset_form_fields(&["person.name".to_owned()])?;
    assert!(summary.fields_before >= 2);
    let report = document.acroform_report();
    assert_eq!(
        report
            .field("person.name")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("Ada")
    );
    // The unselected field keeps its filled value.
    assert_eq!(
        report
            .field("person.age")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("99")
    );
    let all = document.reset_form_fields(&[])?;
    assert!(all.fields_before >= 2);
    let report = document.acroform_report();
    assert_eq!(
        report.field("person.age").and_then(|f| f.value.clone()),
        None
    );
    let unknown = document.reset_form_fields(&["nope".to_owned()])?;
    assert!(unknown.warnings.iter().any(|w| w.contains("nope")));
    Ok(())
}

#[test]
fn flatten_removes_every_widget_and_keeps_visuals() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("flat.pdf");
    let mut document = open_fixture()?;
    document.fill_form_field("person.name", &["Visible Value".to_owned()])?;
    let before = document.render_page_at_dpi(1, 72.0)?;
    let widgets_before = widget_count(&{
        let raw = dir.path().join("before.pdf");
        save_to(&mut document, &raw)?;
        raw
    })?;
    assert!(widgets_before > 0);
    let summary = document.flatten_form_fields(&FlattenOptions::default())?;
    assert!(summary.fields_before > 0);
    assert_eq!(summary.fields_after, 0);
    assert!(summary.widgets_flattened > 0);
    save_to(&mut document, &output)?;
    assert_eq!(widget_count(&output)?, 0);
    let report = Document::open(&output, None)?.acroform_report();
    assert!(report.fields.is_empty());
    assert!(!report.has_acroform);
    let after = Document::open(&output, None)?.render_page_at_dpi(1, 72.0)?;
    assert_eq!(before.width_px, after.width_px);
    assert_eq!(before.rgba8.len(), after.rgba8.len());
    // The flattened page keeps the same visual: at most a small fraction of
    // pixels may differ because the appearance moved from the annotation
    // layer into the page content.
    let total = before.rgba8.chunks_exact(4).count().max(1);
    let changed = before
        .rgba8
        .chunks_exact(4)
        .zip(after.rgba8.chunks_exact(4))
        .filter(|(old, new)| old != new)
        .count();
    assert!(
        changed * 50 <= total,
        "{changed} of {total} pixels changed (tolerance 2%)"
    );
    // The widget text is visible in the flattened page.
    assert!(contains_pixel(&after, |p| p[0] < 80
        && p[1] < 80
        && p[2] < 80));
    Ok(())
}

#[test]
fn flatten_with_annotations_removes_non_widget_annotations() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut doc = form_document()?;
    let page_one = *doc.get_pages().get(&1).ok_or("page one")?;
    let note_ap = doc.add_object(Object::Stream(Stream::new(
        dict(&[("BBox", arr(vec![num(0.0), num(0.0), num(20.0), num(20.0)]))]),
        b"0 1 0 rg 0 0 20 20 re f".to_vec(),
    )));
    let note_id = doc.add_object(dict(&[
        ("Type", name_obj("Annot")),
        ("Subtype", name_obj("Text")),
        (
            "Rect",
            arr(vec![num(10.0), num(10.0), num(30.0), num(30.0)]),
        ),
        ("AP", dict(&[("N", Object::Reference(note_ap))]).into()),
        ("P", Object::Reference(page_one)),
    ]));
    append_annots(&mut doc, page_one, note_id)?;
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    let input = dir.path().join("input.pdf");
    std::fs::write(&input, &bytes)?;

    let output = dir.path().join("flat-annots.pdf");
    let mut document = Document::open(&input, None)?;
    let summary = document.flatten_form_fields(&FlattenOptions {
        flatten_annotations: true,
    })?;
    assert_eq!(summary.fields_after, 0);
    assert!(summary.annotations_flattened >= 1);
    save_to(&mut document, &output)?;
    let raw = lopdf::Document::load(&output)?;
    for page in raw.get_pages().values() {
        if let Ok(page_dict) = raw.get_dictionary(*page) {
            let annotations = page_dict
                .get(b"Annots")
                .ok()
                .and_then(|o| o.as_array().ok())
                .map_or(0, Vec::len);
            assert_eq!(annotations, 0, "annotations remain on page");
        }
    }
    Ok(())
}

#[test]
fn xfa_documents_are_preserved_and_edits_report_the_limitation() -> TestResult<()> {
    let mut doc = form_document()?;
    let xfa_stream = Stream::new(
        Dictionary::new(),
        b"<xdp:xdp><template/><datasets/></xdp:xdp>".to_vec(),
    );
    let xfa_id = doc.add_object(Object::Stream(xfa_stream));
    let catalog_id = doc
        .trailer
        .get(b"Root")
        .and_then(lopdf::Object::as_reference)?;
    let acroform_id = doc
        .get_dictionary(catalog_id)?
        .get(b"AcroForm")
        .and_then(lopdf::Object::as_reference)?;
    doc.get_dictionary_mut(acroform_id)?.set(
        "XFA",
        arr(vec![str_obj("template"), Object::Reference(xfa_id)]),
    );
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    let mut document = Document::open_from_bytes(&bytes, None)?;
    let report = document.acroform_report();
    assert!(report.xfa.present);
    assert_eq!(report.xfa.packets, vec!["template"]);
    // Hybrid document: editing is allowed with a warning, XFA preserved.
    let change = document.fill_form_field("person.name", &["Hybrid".to_owned()])?;
    assert!(change.warnings.iter().any(|w| w.contains("XFA")));
    let flatten = document.flatten_form_fields(&FlattenOptions::default());
    assert!(flatten.is_err());
    if let Err(err) = flatten {
        assert_eq!(err.exit_code(), 5);
        assert!(err.to_string().contains("XFA"));
    }
    // The refused flatten did not touch the XFA packet or the field.
    let report = document.acroform_report();
    assert!(report.xfa.present);
    assert!(report.field("person.name").is_some());
    Ok(())
}

#[test]
fn xfa_only_document_refuses_edits_with_a_clear_message() -> TestResult<()> {
    let mut doc = form_document()?;
    let catalog_id = doc
        .trailer
        .get(b"Root")
        .and_then(lopdf::Object::as_reference)?;
    let acroform_id = doc
        .get_dictionary(catalog_id)?
        .get(b"AcroForm")
        .and_then(lopdf::Object::as_reference)?;
    let xfa_id = doc.add_object(Object::Stream(Stream::new(
        Dictionary::new(),
        b"<xdp:xdp><template/></xdp:xdp>".to_vec(),
    )));
    {
        let acroform = doc.get_dictionary_mut(acroform_id)?;
        acroform.set("Fields", arr(vec![]));
        acroform.set(
            "XFA",
            arr(vec![str_obj("template"), Object::Reference(xfa_id)]),
        );
    }
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    let mut document = Document::open_from_bytes(&bytes, None)?;
    let report = document.acroform_report();
    assert!(report.xfa.present);
    assert!(report.fields.is_empty());
    for result in [
        document.fill_form_field("anything", &["x".to_owned()]),
        document.create_form_field(
            &NewAcroField::new("new", AcroFieldKind::Text)
                .on_page(1)
                .at(PageBox {
                    x1: 10.0,
                    y1: 10.0,
                    x2: 100.0,
                    y2: 30.0,
                }),
        ),
    ] {
        assert!(result.is_err());
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 5);
            assert!(err.to_string().contains("XFA-based"));
        }
    }
    Ok(())
}

#[test]
fn encrypted_input_opens_with_password_and_output_is_unencrypted() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let mut doc = form_document()?;
    let encrypted = common::encrypt_bytes(
        &mut doc,
        common::EncryptKind::Rc4_128,
        "owner-fixture",
        "user-fixture",
    )?;
    let input = dir.path().join("encrypted.pdf");
    std::fs::write(&input, encrypted)?;
    let refused = Document::open(&input, None);
    assert!(refused.is_err());
    if let Err(err) = refused {
        assert_eq!(err.exit_code(), 4);
    }
    let mut document = Document::open(&input, Some("user-fixture"))?;
    document.fill_form_field("person.name", &["Encrypted".to_owned()])?;
    let output = dir.path().join("out.pdf");
    save_to(&mut document, &output)?;
    let reopened = Document::open(&output, None)?;
    assert_eq!(
        reopened
            .acroform_report()
            .field("person.name")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("Encrypted")
    );
    Ok(())
}

#[test]
fn push_button_creation_declares_its_action_without_a_value() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let output = dir.path().join("button.pdf");
    let mut document = open_fixture()?;
    let mut spec = NewAcroField::new("go", AcroFieldKind::PushButton)
        .on_page(1)
        .at(PageBox {
            x1: 50.0,
            y1: 50.0,
            x2: 150.0,
            y2: 80.0,
        });
    spec.push_action = Some(PushButtonAction::GoToPage(2));
    spec.button_caption = Some("Go".to_owned());
    document.create_form_field(&spec)?;
    save_to(&mut document, &output)?;
    let raw = lopdf::Document::load(&output)?;
    let mut found_action = false;
    for object in raw.objects.values() {
        if let Some(dict) = match object {
            Object::Dictionary(dict) => Some(dict),
            Object::Stream(stream) => Some(&stream.dict),
            _ => None,
        } {
            if dict.get(b"T").ok().and_then(|o| o.as_str().ok()) == Some(b"go") {
                assert!(!dict.has(b"V"), "push button must not carry a value");
                found_action = dict.has(b"A");
            }
        }
    }
    assert!(found_action, "push button action missing");

    document.edit_form_field(
        "go",
        &AcroFieldEdit {
            push_action: Some(PushButtonAction::Uri(
                "https://example.invalid/other".to_owned(),
            )),
            caption: Some("Go elsewhere".to_owned()),
            ..AcroFieldEdit::new()
        },
    )?;
    let edited = dir.path().join("button-edited.pdf");
    save_to(&mut document, &edited)?;
    let raw = lopdf::Document::load(&edited)?;
    let mut found_uri = false;
    let mut found_caption = false;
    for object in raw.objects.values() {
        if let Some(dict) = match object {
            Object::Dictionary(dict) => Some(dict),
            Object::Stream(stream) => Some(&stream.dict),
            _ => None,
        } {
            if dict.get(b"T").ok().and_then(|o| o.as_str().ok()) == Some(b"go") {
                if let Ok((_, action)) = dict.get(b"A").and_then(|o| raw.dereference(o)) {
                    if let Ok(uri) = action
                        .as_dict()
                        .and_then(|action| action.get(b"URI"))
                        .and_then(|uri| uri.as_str())
                    {
                        found_uri = uri == b"https://example.invalid/other";
                    }
                }
                if let Ok((_, mk)) = dict.get(b"MK").and_then(|o| raw.dereference(o)) {
                    if let Ok(caption) = mk
                        .as_dict()
                        .and_then(|mk| mk.get(b"CA"))
                        .and_then(|caption| caption.as_str())
                    {
                        found_caption = caption == b"Go elsewhere";
                    }
                }
            }
        }
    }
    assert!(found_uri, "edited URI action missing");
    assert!(found_caption, "edited caption missing");
    Ok(())
}
