//! End-to-end forms acceptance tests: every field type, data exchange in
//! all four formats, mismatch reports, malformed data, dry-run/overwrite,
//! deterministic naming, no input mutation, tab order, flatten, XFA
//! limitation, encrypted inputs, and GUI-controller/CLI equivalence.
//!
//! Fixtures are generated at test time with the pinned PDF object library
//! (or with this workspace's own engine APIs): no committed binaries and
//! no third-party documents.

#![allow(
    clippy::similar_names,
    reason = "path variables intentionally read alike in the fixture setup"
)]

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Object, Stream};
use mpdfu_engine::{AcroFieldKind, AcroFormReport, Document, NewAcroField, PageBox, PdfEngine};
use mpdfu_forms::cli;
use mpdfu_forms::controller::{FormsForm, TabTraversal};
use mpdfu_forms::model::DataFormat;
use mpdfu_runtime::atomic_io::WriteOptions;
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandInvocation, CommandOutcome, OperationContext};

type TestResult<T> = Result<T, Box<dyn Error>>;

fn dict(entries: &[(&str, Object)]) -> Dictionary {
    let mut dict = Dictionary::new();
    for (key, value) in entries {
        dict.set(*key, value.clone());
    }
    dict
}

fn name(text: &str) -> Object {
    Object::Name(text.as_bytes().to_vec())
}

fn text(value: &str) -> Object {
    Object::string_literal(value)
}

fn num(value: f64) -> Object {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "fixture geometry is whole points"
    )]
    if value.fract() == 0.0 {
        Object::Integer(value as i64)
    } else {
        Object::Real(value as f32)
    }
}

/// Two-page blank document with a font resource.
fn base_pdf() -> TestResult<Vec<u8>> {
    let mut doc = lopdf::Document::with_version("1.7");
    let font = doc.add_object(dict(&[
        ("Type", name("Font")),
        ("Subtype", name("Type1")),
        ("BaseFont", name("Helvetica")),
    ]));
    let pages_id = doc.new_object_id();
    let mut page_ids = Vec::new();
    for index in 0..2_u32 {
        let content = format!(
            "0 0 1 rg 30 30 120 50 re f 0 g BT /F1 12 Tf 40 700 Td (page {}) Tj ET",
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
                ("Type", name("Page")),
                ("Parent", Object::Reference(pages_id)),
                (
                    "MediaBox",
                    Object::Array(vec![num(0.0), num(0.0), num(612.0), num(792.0)]),
                ),
                (
                    "Resources",
                    dict(&[("Font", dict(&[("F1", Object::Reference(font))]).into())]).into(),
                ),
                ("Contents", Object::Reference(content_id)),
            ])),
        );
        page_ids.push(page_id);
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name("Pages")),
            (
                "Kids",
                Object::Array(page_ids.iter().map(|id| Object::Reference(*id)).collect()),
            ),
            ("Count", Object::Integer(2)),
        ])),
    );
    let catalog = doc.add_object(dict(&[
        ("Type", name("Catalog")),
        ("Pages", Object::Reference(pages_id)),
    ]));
    doc.trailer.set("Root", Object::Reference(catalog));
    doc.trailer.set(
        "ID",
        Object::Array(vec![text("fixture-id"), text("fixture-id")]),
    );
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> PageBox {
    PageBox {
        x1: x,
        y1: y,
        x2: x + width,
        y2: y + height,
    }
}

/// Build a document with every field type using the engine's own create API.
fn build_fixture(dir: &Path) -> TestResult<PathBuf> {
    let input = dir.join("forms.pdf");
    std::fs::write(&input, base_pdf()?)?;
    let mut document = Document::open(&input, None)?;
    let mut text_field = NewAcroField::new("person.name", AcroFieldKind::Text)
        .on_page(1)
        .at(rect(50.0, 680.0, 250.0, 24.0))
        .with_value("Ada Lovelace");
    text_field.tooltip = Some("Full name".to_owned());
    text_field.default_value = Some("Ada".to_owned());
    document.create_form_field(&text_field)?;
    document.create_form_field(
        &NewAcroField::new("person.age", AcroFieldKind::Text)
            .on_page(1)
            .at(rect(50.0, 640.0, 120.0, 24.0)),
    )?;
    document.create_form_field(
        &NewAcroField::new("agree", AcroFieldKind::CheckBox)
            .on_page(1)
            .at(rect(50.0, 600.0, 20.0, 20.0)),
    )?;
    let mut radio = NewAcroField::new("color", AcroFieldKind::RadioGroup)
        .on_page(1)
        .at(rect(50.0, 520.0, 22.0, 60.0));
    radio.options = vec!["Red".to_owned(), "Blue".to_owned()];
    document.create_form_field(&radio)?;
    let mut combo = NewAcroField::new("country", AcroFieldKind::ComboBox)
        .on_page(2)
        .at(rect(50.0, 680.0, 180.0, 24.0));
    combo.options = vec!["Germany".to_owned(), "France".to_owned()];
    document.create_form_field(&combo)?;
    let mut list = NewAcroField::new("tags", AcroFieldKind::ListBox)
        .on_page(2)
        .at(rect(50.0, 560.0, 180.0, 90.0));
    list.options = vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()];
    list.multi_select = true;
    document.create_form_field(&list)?;
    let mut push = NewAcroField::new("submit", AcroFieldKind::PushButton)
        .on_page(2)
        .at(rect(50.0, 500.0, 100.0, 28.0));
    push.button_caption = Some("Submit".to_owned());
    push.push_action = Some(mpdfu_engine::PushButtonAction::GoToPage(1));
    document.create_form_field(&push)?;
    document.create_form_field(
        &NewAcroField::new("sig", AcroFieldKind::Signature)
            .on_page(2)
            .at(rect(50.0, 440.0, 200.0, 40.0)),
    )?;
    let output = dir.join("forms-fields.pdf");
    document.save_as(&output, &WriteOptions::new())?;
    Ok(output)
}

fn run(args: &[&str], context: OperationContext) -> mpdfu_runtime::Result<CommandOutcome> {
    cli::dispatch(&CommandInvocation::new(
        "form",
        args.iter().map(|arg| (*arg).to_owned()).collect(),
        context,
    ))
}

fn run_ok(args: &[&str], context: OperationContext) -> TestResult<CommandOutcome> {
    Ok(run(args, context)?)
}

fn run_code(args: &[&str], context: OperationContext) -> u8 {
    match run(args, context) {
        Ok(_) => 0,
        Err(err) => err.exit_code(),
    }
}

fn report(path: &Path) -> TestResult<AcroFormReport> {
    Ok(PdfEngine::new().open(path, None)?.acroform_report())
}

fn field_values(report: &AcroFormReport) -> BTreeMap<String, Vec<String>> {
    report
        .fields
        .iter()
        .map(|field| (field.name.clone(), field.values.clone()))
        .collect()
}

fn filled_values() -> Vec<(&'static str, &'static str)> {
    vec![
        ("person.name", "Grace Hopper"),
        ("person.age", "37"),
        ("agree", "Yes"),
        ("color", "Blue"),
        ("country", "France"),
        ("tags", "alpha"),
    ]
}

fn fill_args(input: &str, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = vec!["fill".to_owned(), input.to_owned()];
    for (name, value) in filled_values() {
        args.push("--set".to_owned());
        args.push(format!("{name}={value}"));
    }
    args.extend(extra.iter().map(|value| (*value).to_owned()));
    args
}

fn run_owned(args: &[String], context: OperationContext) -> TestResult<CommandOutcome> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(run(&refs, context)?)
}

fn copy_fixture(source: &Path, target: &Path) -> TestResult<PathBuf> {
    std::fs::copy(source, target)?;
    Ok(target.to_path_buf())
}

fn with_password(mut context: OperationContext, password: &str) -> OperationContext {
    context.password = Some(Secret::from_text(password));
    context
}

#[test]
fn inspect_reports_every_field_type_properties_and_tab_order() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let outcome = run_ok(&["inspect", &input_arg], OperationContext::new())?;
    let data = outcome.data.ok_or("inspect has no JSON data")?;
    let kinds: BTreeMap<String, String> = data["fields"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|field| {
            Some((
                field["name"].as_str()?.to_owned(),
                field["kind"].as_str()?.to_owned(),
            ))
        })
        .collect();
    assert_eq!(kinds["person.name"], "text");
    assert_eq!(kinds["agree"], "checkbox");
    assert_eq!(kinds["color"], "radio_group");
    assert_eq!(kinds["country"], "combo_box");
    assert_eq!(kinds["tags"], "list_box");
    assert_eq!(kinds["submit"], "push_button");
    assert_eq!(kinds["sig"], "signature");
    assert_eq!(data["push_buttons"], 1);
    assert_eq!(data["signature_fields"], 1);
    assert_eq!(data["xfa"]["present"], false);
    assert!(
        !data["document_tab_order"]
            .as_array()
            .unwrap_or(&Vec::new())
            .is_empty()
    );
    assert!(outcome.detail.contains("Tab order:"));
    assert!(outcome.detail.contains("person.name [text]"));

    // Read-only inspect in dry-run mode only warns.
    let dry = OperationContext {
        dry_run: true,
        ..OperationContext::new()
    };
    let outcome = run_ok(&["inspect", &input_arg], dry)?;
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("dry-run"))
    );
    Ok(())
}

#[test]
fn every_data_format_round_trips_through_export_and_import() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let filled = copy_fixture(&input, &dir.path().join("filled.pdf"))?;
    let filled_arg = filled.display().to_string();
    let fill = fill_args(&filled_arg, &[]);
    let fill_outcome = run_owned(&fill, OperationContext::new())?;
    let filled_output = fill_outcome
        .outputs
        .first()
        .cloned()
        .ok_or("fill wrote no output")?;
    let filled_output_arg = filled_output.display().to_string();
    let expected = field_values(&report(&filled_output)?);

    for format in DataFormat::ALL {
        let data_path = dir.path().join(format!("data.{}", format.extension()));
        let data_arg = data_path.display().to_string();
        let export = run_ok(
            &[
                "export",
                &filled_output_arg,
                "--format",
                format.as_str(),
                "--data-out",
                &data_arg,
            ],
            OperationContext::new(),
        )?;
        assert_eq!(
            export.data.as_ref().and_then(|d| d["format"].as_str()),
            Some(format.as_str())
        );
        assert!(data_path.is_file(), "no data file for {format:?}");

        let target = dir.path().join(format!("imported-{}.pdf", format.as_str()));
        let target_arg = target.display().to_string();
        let outcome = run_ok(
            &[
                "import",
                &input_arg,
                "--data",
                &data_arg,
                "--format",
                format.as_str(),
                "--out",
                &target_arg,
            ],
            OperationContext::new(),
        )?;
        let mismatch = outcome
            .data
            .as_ref()
            .and_then(|data| data["mismatch"].as_object().cloned())
            .unwrap_or_default();
        assert_eq!(
            mismatch["missing_in_document"].as_array().map(Vec::len),
            Some(0),
            "{format:?}: {mismatch:?}"
        );
        assert_eq!(
            mismatch["missing_in_data"].as_array().map(Vec::len),
            Some(0),
            "{format:?}: {mismatch:?}"
        );
        let imported = field_values(&report(&target)?);
        assert_eq!(
            imported, expected,
            "values differ after {format:?} round trip"
        );
    }
    Ok(())
}

#[test]
fn import_mismatch_report_honours_skip_and_fail() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let data_path = dir.path().join("data.json");
    let data_arg = data_path.display().to_string();
    run_ok(
        &[
            "export",
            &input_arg,
            "--format",
            "json",
            "--data-out",
            &data_arg,
        ],
        OperationContext::new(),
    )?;
    let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&data_path)?)?;
    let fields = data["fields"].as_array_mut().ok_or("fields array")?;
    fields.retain(|field| field["name"] != "agree");
    fields.push(serde_json::json!({"name": "ghost", "values": ["x"]}));
    std::fs::write(&data_path, serde_json::to_vec_pretty(&data)?)?;

    let skip_target = dir.path().join("skip.pdf");
    let skip_arg = skip_target.display().to_string();
    let outcome = run_ok(
        &[
            "import", &input_arg, "--data", &data_arg, "--out", &skip_arg,
        ],
        OperationContext::new(),
    )?;
    let mismatch = outcome
        .data
        .as_ref()
        .map(|d| d["mismatch"].clone())
        .unwrap_or_default();
    assert_eq!(
        mismatch["missing_in_document"],
        serde_json::json!(["ghost"])
    );
    assert_eq!(mismatch["missing_in_data"], serde_json::json!(["agree"]));
    assert_eq!(mismatch["policy"], "skip");
    assert!(skip_target.is_file());
    assert!(outcome.detail.contains("in data only") || outcome.detail.contains("1 in data only"));

    let fail_target = dir.path().join("fail.pdf");
    let fail_arg = fail_target.display().to_string();
    let code = run_code(
        &[
            "import",
            &input_arg,
            "--data",
            &data_arg,
            "--on-mismatch",
            "fail",
            "--out",
            &fail_arg,
        ],
        OperationContext::new(),
    );
    assert_eq!(code, 2);
    assert!(!fail_target.exists(), "mismatch failure must write nothing");
    Ok(())
}

#[test]
fn malformed_and_missing_data_files_fail_clearly() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, b"{not json")?;
    let bad_arg = bad.display().to_string();
    let target = dir.path().join("out.pdf");
    let target_arg = target.display().to_string();
    let err = match run(
        &[
            "import",
            &input_arg,
            "--data",
            &bad_arg,
            "--format",
            "json",
            "--out",
            &target_arg,
        ],
        OperationContext::new(),
    ) {
        Ok(_) => return Err("malformed import unexpectedly succeeded".into()),
        Err(err) => err,
    };
    assert_eq!(err.exit_code(), 5);
    assert!(err.to_string().contains("malformed"), "{err}");
    assert!(!target.exists());

    let missing_arg = dir.path().join("missing.json").display().to_string();
    let code = run_code(
        &[
            "import",
            &input_arg,
            "--data",
            &missing_arg,
            "--format",
            "json",
        ],
        OperationContext::new(),
    );
    assert_eq!(code, 3);

    let unknown_ext = dir.path().join("data.unknown");
    std::fs::write(&unknown_ext, b"x")?;
    let unknown_arg = unknown_ext.display().to_string();
    let code = run_code(
        &["import", &input_arg, "--data", &unknown_arg],
        OperationContext::new(),
    );
    assert_eq!(code, 2);
    Ok(())
}

#[test]
fn inputs_are_never_mutated_and_collisions_are_refused() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let original = std::fs::read(&input)?;
    let input_arg = input.display().to_string();
    let args = fill_args(&input_arg, &[]);

    let outcome = run_owned(&args, OperationContext::new())?;
    let planned = outcome.outputs.first().cloned().ok_or("no output")?;
    assert_eq!(
        planned.file_name().and_then(|name| name.to_str()),
        Some("forms-fields-form.pdf"),
        "deterministic -form suffix"
    );
    assert_eq!(std::fs::read(&input)?, original, "input must not change");

    let args_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let collision = run_code(&args_refs, OperationContext::new());
    assert_eq!(collision, 6);

    let overwriting = OperationContext {
        overwrite: true,
        ..OperationContext::new()
    };
    let outcome = run_owned(&args, overwriting.clone())?;
    assert!(outcome.outputs[0].is_file());
    assert_eq!(std::fs::read(&input)?, original);

    // Even with overwrite and yes, an explicit output naming the input is refused.
    let self_target = OperationContext {
        yes: true,
        ..overwriting
    };
    let code = run_code(
        &[
            "fill",
            &input_arg,
            "--set",
            "person.name=x",
            "--out",
            &input_arg,
        ],
        self_target,
    );
    assert_eq!(code, 2);
    assert_eq!(std::fs::read(&input)?, original);
    Ok(())
}

#[test]
fn dry_run_plans_outputs_without_writing() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let context = OperationContext {
        dry_run: true,
        ..OperationContext::new()
    };
    let args = fill_args(&input_arg, &[]);
    let outcome = run_owned(&args, context)?;
    let planned = outcome
        .outputs
        .first()
        .cloned()
        .ok_or("no planned output")?;
    assert!(!planned.exists(), "dry run wrote {planned:?}");
    assert_eq!(
        outcome.data.as_ref().and_then(|d| d["written"].as_str()),
        Some("dry-run")
    );
    assert!(
        outcome
            .warnings
            .iter()
            .any(|warning| warning.contains("dry-run"))
    );
    Ok(())
}

#[test]
fn export_uses_the_deterministic_default_data_name() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let outcome = run_ok(
        &["export", &input_arg, "--format", "csv"],
        OperationContext::new(),
    )?;
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("forms-fields-form.csv")
    );
    assert!(output.is_file());
    let text = std::fs::read_to_string(&output)?;
    assert!(text.starts_with("name,value\r\n"));
    Ok(())
}

#[test]
fn flatten_leaves_no_interactive_fields_and_keeps_values_visible() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let filled = copy_fixture(&input, &dir.path().join("filled.pdf"))?;
    let filled_arg = filled.display().to_string();
    let fill = fill_args(&filled_arg, &[]);
    run_owned(&fill, OperationContext::new())?;
    let outcome = run_ok(
        &["flatten", &filled_arg, "--annotations"],
        OperationContext::new(),
    )?;
    let data = outcome.data.ok_or("no JSON data")?;
    assert_eq!(data["subcommand"], "flatten");
    assert_eq!(data["fields_after"], 0);
    assert!(data["widgets_flattened"].as_u64().unwrap_or(0) > 0);
    let output = outcome.outputs.first().cloned().ok_or("no output")?;
    assert_eq!(
        output.file_name().and_then(|name| name.to_str()),
        Some("filled-flatten.pdf")
    );
    let flattened_report = report(&output)?;
    assert!(flattened_report.fields.is_empty());
    assert!(!flattened_report.has_acroform);
    let info = PdfEngine::new().inspect_document(&output)?;
    assert_eq!(
        info.annotations.len(),
        0,
        "annotations remain after flatten"
    );
    Ok(())
}

#[test]
fn xfa_fixture_is_preserved_and_edits_report_the_limitation() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let mut raw = lopdf::Document::load(&input)?;
    let catalog_id = raw.trailer.get(b"Root")?.as_reference()?;
    let acroform_id = raw
        .get_dictionary(catalog_id)?
        .get(b"AcroForm")?
        .as_reference()?;
    let xfa_id = raw.add_object(Object::Stream(Stream::new(
        Dictionary::new(),
        b"<xdp:xdp><template/><datasets/></xdp:xdp>".to_vec(),
    )));
    raw.get_dictionary_mut(acroform_id)?.set(
        "XFA",
        Object::Array(vec![text("template"), Object::Reference(xfa_id)]),
    );
    let mut bytes = Vec::new();
    raw.save_to(&mut bytes)?;
    std::fs::write(&input, &bytes)?;
    let original = std::fs::read(&input)?;
    let input_arg = input.display().to_string();

    let inspect = run_ok(&["inspect", &input_arg], OperationContext::new())?;
    let data = inspect.data.ok_or("no JSON data")?;
    assert_eq!(data["xfa"]["present"], true);
    assert!(inspect.detail.contains("XFA: present"));

    // Hybrid document (XFA plus AcroForm fields): filling is allowed but
    // warns that XFA is preserved untouched.
    let fill = run_ok(
        &["fill", &input_arg, "--set", "person.name=Hybrid"],
        OperationContext::new(),
    )?;
    assert!(fill.warnings.iter().any(|warning| warning.contains("XFA")));
    let filled_output = fill.outputs.first().cloned().ok_or("no fill output")?;
    let filled_report = report(&filled_output)?;
    assert!(filled_report.xfa.present, "XFA must be preserved");
    assert_eq!(
        filled_report
            .field("person.name")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("Hybrid")
    );

    // Flattening would drop XFA: refused with the limitation, no output.
    let flatten_out = dir.path().join("flat.pdf");
    let flatten_arg = flatten_out.display().to_string();
    let code = run_code(
        &["flatten", &input_arg, "--out", &flatten_arg],
        OperationContext::new(),
    );
    assert_eq!(code, 5);
    assert!(!flatten_out.exists(), "refused flatten must write nothing");
    assert_eq!(
        std::fs::read(&input)?,
        original,
        "refused edits must not mutate"
    );
    Ok(())
}

fn encrypt_pdf(bytes: &[u8], user: &str, owner: &str) -> TestResult<Vec<u8>> {
    let mut doc = lopdf::Document::load_mem(bytes)?;
    let version = lopdf::EncryptionVersion::V2 {
        document: &mut doc,
        owner_password: owner,
        user_password: user,
        key_length: 128,
        permissions: lopdf::Permissions::all(),
    };
    let state = lopdf::EncryptionState::try_from(version)?;
    doc.encrypt(&state)?;
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

#[test]
fn encrypted_input_uses_the_cli_password_and_writes_a_readable_copy() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let plain = build_fixture(dir.path())?;
    let encrypted = encrypt_pdf(&std::fs::read(&plain)?, "user-fixture", "owner-fixture")?;
    let input = dir.path().join("encrypted.pdf");
    std::fs::write(&input, encrypted)?;
    let input_arg = input.display().to_string();

    assert_eq!(
        run_code(&["inspect", &input_arg], OperationContext::new()),
        4
    );
    let wrong = with_password(OperationContext::new(), "wrong-password");
    assert_eq!(run_code(&["inspect", &input_arg], wrong), 4);
    let correct = with_password(OperationContext::new(), "user-fixture");
    run_ok(&["inspect", &input_arg], correct.clone())?;

    let output = dir.path().join("unlocked.pdf");
    let output_arg = output.display().to_string();
    run_ok(
        &[
            "fill",
            &input_arg,
            "--set",
            "person.name=Encrypted",
            "--out",
            &output_arg,
        ],
        correct,
    )?;
    let report = report(&output)?;
    assert_eq!(
        report
            .field("person.name")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("Encrypted")
    );
    let info = PdfEngine::new().inspect_document(&output)?;
    assert!(!info.encryption.encrypted, "saved copy must be unencrypted");
    Ok(())
}

#[test]
fn tab_order_rewrite_matches_the_controller_traversal() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let inspect = run_ok(&["inspect", &input_arg], OperationContext::new())?;
    let data = inspect.data.ok_or("no data")?;
    let order: Vec<String> = data["document_tab_order"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    assert!(order.len() >= 7);
    let reversed: Vec<String> = order.iter().rev().cloned().collect();
    let reversed_arg = reversed.join(",");
    let tab_outcome = run_ok(
        &["tab-order", &input_arg, "--order", &reversed_arg],
        OperationContext::new(),
    )?;
    let tab_output = tab_outcome
        .outputs
        .first()
        .cloned()
        .ok_or("no tab-order output")?;
    let tab_output_arg = tab_output.display().to_string();
    let updated = report(&tab_output)?;
    assert_eq!(updated.document_tab_order, reversed);

    // Controller Tab/Shift+Tab traversal follows the configured order.
    let mut traversal = TabTraversal::from_report(&updated);
    assert_eq!(traversal.current(), reversed.first());
    for expected in reversed.iter().skip(1) {
        assert_eq!(traversal.next_tab(), Some(expected));
    }
    assert_eq!(traversal.next_tab(), reversed.first(), "Tab wraps");
    assert_eq!(
        traversal.previous_tab(),
        reversed.last(),
        "Shift+Tab wraps backwards"
    );

    // Per-page rewrite.
    let page = updated
        .page_tab_orders
        .iter()
        .find(|page| page.page_number == 1)
        .cloned()
        .unwrap_or_default();
    let mut page_order = page.field_names.clone();
    page_order.reverse();
    let page_outcome = run_ok(
        &[
            "tab-order",
            &tab_output_arg,
            "--page",
            "1",
            "--order",
            &page_order.join(","),
        ],
        OperationContext::new(),
    )?;
    let page_output = page_outcome
        .outputs
        .first()
        .cloned()
        .ok_or("no page output")?;
    let updated = report(&page_output)?;
    let page_one = updated
        .page_tab_orders
        .iter()
        .find(|page| page.page_number == 1)
        .cloned()
        .unwrap_or_default();
    assert_eq!(page_one.field_names, page_order);
    Ok(())
}

#[test]
fn gui_controller_and_cli_produce_identical_outputs() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let cli_target = dir.path().join("cli.pdf");
    let gui_target = dir.path().join("gui.pdf");
    let cli_arg = cli_target.display().to_string();
    let gui_arg = gui_target.display().to_string();

    run_ok(
        &[
            "fill",
            &input_arg,
            "--set",
            "person.name=Equivalent",
            "--out",
            &cli_arg,
        ],
        OperationContext::new(),
    )?;

    let form = FormsForm {
        input: input_arg.clone(),
        field_name: "person.name".to_owned(),
        field_value: "Equivalent".to_owned(),
        output: gui_arg,
        ..FormsForm::default()
    };
    let task = form.build_fill_task()?;
    let mut observer = mpdfu_forms::NoopObserver;
    form.run(&task, &mut observer)?;
    assert_eq!(
        std::fs::read(&cli_target)?,
        std::fs::read(&gui_target)?,
        "CLI and GUI outputs must be equivalent"
    );
    assert_eq!(
        field_values(&report(&cli_target)?),
        field_values(&report(&gui_target)?)
    );
    Ok(())
}

#[test]
fn create_edit_delete_through_the_cli() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let target = dir.path().join("edited.pdf");
    let target_arg = target.display().to_string();
    run_ok(
        &[
            "create",
            &input_arg,
            "--name",
            "extra.note",
            "--type",
            "text",
            "--page",
            "2",
            "--rect",
            "300,300,150,30",
            "--value",
            "hello",
            "--tooltip",
            "Note",
            "--required",
            "--out",
            &target_arg,
        ],
        OperationContext::new(),
    )?;
    let created = report(&target)?;
    let note = created
        .field("extra.note")
        .cloned()
        .ok_or("created field missing")?;
    assert!(note.required);
    assert_eq!(note.tooltip.as_deref(), Some("Note"));
    assert_eq!(note.value.as_deref(), Some("hello"));

    let target2 = dir.path().join("renamed.pdf");
    let target2_arg = target2.display().to_string();
    run_ok(
        &[
            "edit",
            &target_arg,
            "--field",
            "extra.note",
            "--name",
            "extra.renamed",
            "--required",
            "off",
            "--font-size",
            "16",
            "--out",
            &target2_arg,
        ],
        OperationContext::new(),
    )?;
    let edited = report(&target2)?;
    let renamed = edited
        .field("extra.renamed")
        .cloned()
        .ok_or("renamed field missing")?;
    assert!(!renamed.required);

    let target3 = dir.path().join("deleted.pdf");
    let target3_arg = target3.display().to_string();
    run_ok(
        &[
            "delete",
            &target2_arg,
            "--field",
            "extra.renamed",
            "--out",
            &target3_arg,
        ],
        OperationContext::new(),
    )?;
    let deleted = report(&target3)?;
    assert!(deleted.field("extra.renamed").is_none());
    // Siblings survived.
    assert!(deleted.field("person.name").is_some());
    assert!(deleted.field("country").is_some());
    Ok(())
}

#[test]
fn reset_restores_only_the_requested_subset() -> TestResult<()> {
    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let target = dir.path().join("reset.pdf");
    let target_arg = target.display().to_string();
    run_ok(
        &[
            "fill",
            &input_arg,
            "--set",
            "person.name=Changed",
            "--set",
            "country=Germany",
            "--out",
            &target_arg,
        ],
        OperationContext::new(),
    )?;
    let subset = dir.path().join("subset.pdf");
    let subset_arg = subset.display().to_string();
    run_ok(
        &[
            "reset",
            &target_arg,
            "--field",
            "person.name",
            "--out",
            &subset_arg,
        ],
        OperationContext::new(),
    )?;
    let subset_report = report(&subset)?;
    // person.name had a default ("Ada"); country was not reset.
    assert_eq!(
        subset_report
            .field("person.name")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("Ada")
    );
    assert_eq!(
        subset_report
            .field("country")
            .and_then(|f| f.value.clone())
            .as_deref(),
        Some("Germany")
    );
    let all = dir.path().join("all.pdf");
    let all_arg = all.display().to_string();
    run_ok(
        &["reset", &target_arg, "--out", &all_arg],
        OperationContext::new(),
    )?;
    let all_report = report(&all)?;
    assert_eq!(
        all_report.field("country").and_then(|f| f.value.clone()),
        None
    );
    Ok(())
}

#[test]
fn form_help_and_json_data_are_available() -> TestResult<()> {
    let help = run_ok(&["help"], OperationContext::new())?;
    assert!(help.detail.contains("subcommands") || help.detail.contains("Subcommands"));
    let help = run_ok(&["help", "import"], OperationContext::new())?;
    assert!(help.detail.contains("mpdfu form import"));

    let dir = tempfile::tempdir()?;
    let input = build_fixture(dir.path())?;
    let input_arg = input.display().to_string();
    let outcome = run_ok(
        &["fill", &input_arg, "--set", "person.name=JSON"],
        OperationContext::new(),
    )?;
    let data = outcome.data.ok_or("no JSON data")?;
    assert_eq!(data["subcommand"], "fill");
    assert_eq!(data["written"], "written");
    assert!(
        data["output"]
            .as_str()
            .unwrap_or_default()
            .ends_with("forms-fields-form.pdf")
    );
    assert!(
        data["applied"]
            .as_array()
            .is_some_and(|items| items.len() == 1)
    );
    Ok(())
}
