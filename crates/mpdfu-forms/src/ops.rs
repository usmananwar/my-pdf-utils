//! Forms operations shared by the CLI and the GUI controller.
//!
//! One [`FormTask`] describes an input document and an operation; running it
//! through [`execute_task`] produces the same [`CommandOutcome`] for both
//! frontends, so equivalent fixtures and options give equivalent documents
//! and result data.
//!
//! Outputs follow the runtime safety rules: an explicit `--out` path is
//! collision-checked and refused when it names the input file, a default
//! name is deterministic (`<stem>-form.pdf`, `<stem>-form.<ext>` for data
//! exports, `<stem>-flatten.pdf` through the runtime naming policy), and
//! every write goes through [`OperationContext::write_output`], so
//! `--dry-run` writes nothing and the input is never mutated.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use mpdfu_engine::{AcroFormReport, Document, FlattenOptions, PdfEngine};
use mpdfu_runtime::naming::Operation;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};
use serde_json::{Value, json};

use crate::exchange;
use crate::model::{
    DataFormat, FieldSet, FormData, FormOperation, FormProgressObserver, FormTask, ImportReport,
    MismatchPolicy,
};

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Serialise the interactive-form report to JSON.
fn report_json(report: &AcroFormReport) -> Result<Value> {
    serde_json::to_value(report)
        .map_err(|err| MpdfuError::internal(format!("could not serialise the form report: {err}")))
}

/// Field data exported from a report: value-bearing fields with their
/// current values (empty fields included as empty value lists).
#[must_use]
pub fn form_data_from_report(report: &AcroFormReport) -> FormData {
    let mut data = FormData::new();
    for field in &report.fields {
        if field.kind.is_value_bearing() {
            data.push(field.name.clone(), field.values.clone());
        }
    }
    data
}

/// Deterministic default path for edited form PDFs: `<stem>-form.pdf`
/// beside the input or in `--out-dir`.
fn plan_pdf_output(context: &OperationContext, input: &Path) -> Result<PathBuf> {
    let stem = input
        .file_stem()
        .ok_or_else(|| usage(format!("input '{}' has no file name", input.display())))?;
    let extension = input.extension().map_or_else(
        || "pdf".to_owned(),
        |extension| extension.to_string_lossy().into_owned(),
    );
    let mut name = stem.to_os_string();
    name.push("-form.");
    name.push(extension);
    let directory = context
        .out_dir
        .clone()
        .or_else(|| input.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    context.ensure_output_writable(&directory.join(name))
}

/// Deterministic default path for exported data: `<stem>-form.<ext>`.
fn plan_data_output(
    context: &OperationContext,
    input: &Path,
    format: DataFormat,
) -> Result<PathBuf> {
    let stem = input
        .file_stem()
        .ok_or_else(|| usage(format!("input '{}' has no file name", input.display())))?;
    let mut name = stem.to_os_string();
    name.push("-form.");
    name.push(format.extension());
    let directory = context
        .out_dir
        .clone()
        .or_else(|| input.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    context.ensure_output_writable(&directory.join(name))
}

/// Plan the output of an operation (explicit path or deterministic default).
fn plan_output(
    context: &OperationContext,
    input: &Path,
    operation: &FormOperation,
) -> Result<PathBuf> {
    match operation.output() {
        Some(path) => {
            context.ensure_output_not_input(input, path)?;
            context.ensure_output_writable(path)
        }
        None => match operation {
            FormOperation::Export { format, .. } => plan_data_output(context, input, *format),
            FormOperation::Flatten { .. } => context.plan_output(input, &Operation::Flatten),
            _ => plan_pdf_output(context, input),
        },
    }
}

/// Inspect a document's interactive form.
///
/// # Errors
/// Input, password, and unsupported-input categories from the engine.
pub fn inspect(
    path: &Path,
    password: Option<&str>,
    context: &OperationContext,
) -> Result<CommandOutcome> {
    let document = PdfEngine::new().open(path, password)?;
    let report = document.acroform_report();
    let data = report_json(&report)?;
    let mut outcome = CommandOutcome::new(format!(
        "{} field(s); XFA {}, tab order {}",
        report.fields.len(),
        if report.xfa.present {
            "present"
        } else {
            "absent"
        },
        if report.document_tab_order.is_empty() {
            "empty".to_owned()
        } else {
            format!("{} entr(ies)", report.document_tab_order.len())
        }
    ))
    .inputs(vec![path.to_path_buf()])
    .detail(format_report(path, &report))
    .data(data);
    if context.dry_run {
        outcome = outcome.warning("dry-run: inspect is read-only; no files were written");
    }
    Ok(outcome)
}

/// Run one forms task.
///
/// # Errors
/// Usage for bad arguments and field values, input/password/unsupported
/// categories for the document and data files, output-collision category
/// for existing targets, and the cancelled category when the observer
/// requests cancellation between steps.
#[allow(clippy::too_many_lines, reason = "one match arm per form subcommand")]
pub fn execute_task(
    task: &FormTask,
    context: &OperationContext,
    observer: &mut dyn FormProgressObserver,
) -> Result<CommandOutcome> {
    if observer.is_cancelled() {
        return Err(MpdfuError::cancelled(task.subcommand()));
    }
    let password = context.password_text();
    if matches!(task.operation, FormOperation::Inspect) {
        return inspect(&task.input, password.as_deref(), context);
    }
    let output = plan_output(context, &task.input, &task.operation)?;
    let mut document = PdfEngine::new().open(&task.input, password.as_deref())?;
    observer.progress(1, 4, "document opened");
    let outcome = match &task.operation {
        FormOperation::Inspect => {
            return Err(MpdfuError::internal(
                "inspect must not reach the mutation path",
            ));
        }
        FormOperation::Fill {
            fields,
            flatten,
            annotations,
            ..
        } => run_fill(
            &mut document,
            fields,
            *flatten,
            *annotations,
            &task.input,
            &output,
            context,
            observer,
        )?,
        FormOperation::Export { format, .. } => {
            run_export(&document, *format, &task.input, &output, context)?
        }
        FormOperation::Import {
            data,
            format,
            mismatch,
            ..
        } => run_import(
            &mut document,
            data,
            *format,
            *mismatch,
            &task.input,
            &output,
            context,
        )?,
        FormOperation::Reset { fields, .. } => {
            let summary = document.reset_form_fields(fields)?;
            finish_pdf(
                &mut document,
                &task.input,
                &output,
                context,
                "reset",
                summary.warnings,
                json!({
                    "fields_before": summary.fields_before,
                    "fields_after": summary.fields_after,
                }),
            )?
        }
        FormOperation::Flatten { annotations, .. } => {
            let summary = document.flatten_form_fields(&FlattenOptions {
                flatten_annotations: *annotations,
            })?;
            finish_pdf(
                &mut document,
                &task.input,
                &output,
                context,
                "flatten",
                summary.warnings,
                json!({
                    "fields_before": summary.fields_before,
                    "fields_after": summary.fields_after,
                    "widgets_flattened": summary.widgets_flattened,
                    "annotations_flattened": summary.annotations_flattened,
                }),
            )?
        }
        FormOperation::Create { spec, .. } => {
            let change = document.create_form_field(spec)?;
            finish_pdf(
                &mut document,
                &task.input,
                &output,
                context,
                "create",
                change.warnings,
                json!({ "field": change.name, "kind": change.kind, "value": change.value }),
            )?
        }
        FormOperation::Edit { name, edit, .. } => {
            let change = document.edit_form_field(name, edit)?;
            finish_pdf(
                &mut document,
                &task.input,
                &output,
                context,
                "edit",
                change.warnings,
                json!({ "field": change.name, "kind": change.kind, "value": change.value }),
            )?
        }
        FormOperation::Delete { names, .. } => {
            let mut deleted = Vec::new();
            for name in names {
                let change = document.delete_form_field(name)?;
                deleted.push(change.name);
            }
            finish_pdf(
                &mut document,
                &task.input,
                &output,
                context,
                "delete",
                Vec::new(),
                json!({ "deleted": deleted }),
            )?
        }
        FormOperation::TabOrder { order, page, .. } => {
            let summary = match page {
                Some(page) => document.set_page_tab_order(*page, order)?,
                None => document.set_form_tab_order(order)?,
            };
            finish_pdf(
                &mut document,
                &task.input,
                &output,
                context,
                "tab-order",
                summary.warnings,
                json!({
                    "page": page,
                    "order": order,
                }),
            )?
        }
    };
    observer.progress(4, 4, "finished");
    Ok(outcome)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the fill step needs the document, the request, and the output context"
)]
fn run_fill(
    document: &mut Document,
    fields: &[FieldSet],
    flatten: bool,
    annotations: bool,
    input: &Path,
    output: &Path,
    context: &OperationContext,
    observer: &mut dyn FormProgressObserver,
) -> Result<CommandOutcome> {
    if fields.is_empty() {
        return Err(usage(
            "fill needs at least one field: --set <NAME=VALUE> (repeat for list selections)",
        ));
    }
    let total = u32::try_from(fields.len()).unwrap_or(u32::MAX);
    let mut warnings: Vec<String> = Vec::new();
    let mut applied: Vec<Value> = Vec::new();
    for (index, set) in fields.iter().enumerate() {
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("form fill"));
        }
        let change = document.fill_form_field(&set.name, &set.values)?;
        warnings.extend(change.warnings);
        applied.push(json!({
            "name": change.name,
            "kind": change.kind,
            "value": change.value,
        }));
        observer.progress(
            u32::try_from(index + 1).unwrap_or(u32::MAX),
            total,
            "field filled",
        );
    }
    let mut flatten_data = Value::Null;
    if flatten {
        let summary = document.flatten_form_fields(&FlattenOptions {
            flatten_annotations: annotations,
        })?;
        warnings.extend(summary.warnings);
        flatten_data = json!({
            "fields_before": summary.fields_before,
            "fields_after": summary.fields_after,
            "widgets_flattened": summary.widgets_flattened,
            "annotations_flattened": summary.annotations_flattened,
        });
    }
    finish_pdf(
        document,
        input,
        output,
        context,
        "fill",
        warnings,
        json!({ "applied": applied, "flattened": flatten_data }),
    )
}

fn run_export(
    document: &Document,
    format: DataFormat,
    input: &Path,
    output: &Path,
    context: &OperationContext,
) -> Result<CommandOutcome> {
    let report = document.acroform_report();
    let data = form_data_from_report(&report);
    let bytes = exchange::export(&data, format)?;
    let written = context.write_output(output, &bytes)?;
    let summary = format!(
        "exported {} field(s) as {} to {}",
        data.len(),
        format.as_str().to_ascii_uppercase(),
        output.display()
    );
    Ok(CommandOutcome::new(summary.clone())
        .inputs(vec![input.to_path_buf()])
        .outputs(vec![output.to_path_buf()])
        .detail(format!("{summary}\nwritten: {}\n", written.as_str()))
        .data(json!({
            "subcommand": "export",
            "format": format,
            "fields": data.len(),
            "output": output.display().to_string(),
            "written": written.as_str(),
        })))
}

fn run_import(
    document: &mut Document,
    data_path: &Path,
    format: Option<DataFormat>,
    mismatch: MismatchPolicy,
    input: &Path,
    output: &Path,
    context: &OperationContext,
) -> Result<CommandOutcome> {
    let bytes = std::fs::read(data_path).map_err(|err| MpdfuError::input_io(data_path, &err))?;
    let format = format
        .or_else(|| DataFormat::from_path(data_path))
        .ok_or_else(|| {
            usage(format!(
                "cannot tell the form-data format of '{}': use --format fdf|xfdf|json|csv",
                data_path.display()
            ))
        })?;
    let imported = exchange::import(&bytes, format)?.merged();
    let report = document.acroform_report();
    let document_fields: Vec<&mpdfu_engine::AcroFieldInfo> = report
        .fields
        .iter()
        .filter(|field| field.kind.is_value_bearing())
        .collect();
    let document_names: HashSet<&str> = document_fields
        .iter()
        .map(|field| field.name.as_str())
        .collect();
    let data_names: HashSet<&str> = imported
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    let mut import_report = ImportReport {
        fields_in_document: document_fields.len(),
        fields_in_data: imported.names().len(),
        policy: mismatch,
        ..ImportReport::default()
    };
    for name in &data_names {
        if document_names.contains(name) {
            continue;
        }
        if report.fields.iter().any(|field| field.name == *name) {
            import_report.skipped_unfillable.push((*name).to_owned());
        } else {
            import_report.missing_in_document.push((*name).to_owned());
        }
    }
    for name in &document_names {
        if !data_names.contains(name) {
            import_report.missing_in_data.push((*name).to_owned());
        }
    }
    import_report.missing_in_document.sort_unstable();
    import_report.missing_in_data.sort_unstable();
    if mismatch == MismatchPolicy::Fail && !import_report.missing_in_document.is_empty() {
        return Err(usage(format!(
            "import mismatch: {} data field(s) are absent from the document ({}); rerun with --on-mismatch skip to apply the matching fields",
            import_report.missing_in_document.len(),
            import_report.missing_in_document.join(", ")
        )));
    }
    for entry in &imported.entries {
        if !document_names.contains(entry.name.as_str()) {
            continue;
        }
        let change = document.fill_form_field(&entry.name, &entry.values)?;
        import_report.applied.push(change.name.clone());
        import_report.warnings.extend(change.warnings);
    }
    let mismatch_json = serde_json::to_value(&import_report).map_err(|err| {
        MpdfuError::internal(format!("could not serialise the import report: {err}"))
    })?;
    let mut outcome = finish_pdf(
        document,
        input,
        output,
        context,
        "import",
        import_report.warnings.clone(),
        json!({ "mismatch": mismatch_json, "data": data_path.display().to_string() }),
    )?;
    let _ = writeln!(
        outcome.detail,
        "applied {} field(s); {} in data only; {} in document only",
        import_report.applied.len(),
        import_report.missing_in_document.len(),
        import_report.missing_in_data.len()
    );
    Ok(outcome)
}

/// Serialise, write (or skip in dry-run), and build the success outcome.
fn finish_pdf(
    document: &mut Document,
    input: &Path,
    output: &Path,
    context: &OperationContext,
    subcommand: &str,
    mut warnings: Vec<String>,
    mut extra: Value,
) -> Result<CommandOutcome> {
    let bytes = document.to_bytes()?;
    let written = context.write_output(output, &bytes)?;
    if document.was_encrypted() {
        warnings
            .push("the source document was encrypted; this saved copy is not encrypted".to_owned());
    }
    if context.dry_run {
        warnings.push("dry-run: no files were written".to_owned());
    }
    if let Some(object) = extra.as_object_mut() {
        object.insert("subcommand".to_owned(), json!(subcommand));
        object.insert("output".to_owned(), json!(output.display().to_string()));
        object.insert("written".to_owned(), json!(written.as_str()));
    }
    let summary = format!("{subcommand}: {} ({})", output.display(), written.as_str());
    let mut detail = String::new();
    let _ = writeln!(detail, "{summary}");
    for warning in &warnings {
        let _ = writeln!(detail, "warning: {warning}");
    }
    let mut outcome = CommandOutcome::new(summary)
        .inputs(vec![input.to_path_buf()])
        .outputs(vec![output.to_path_buf()])
        .detail(detail)
        .data(extra);
    for warning in warnings {
        outcome = outcome.warning(warning);
    }
    Ok(outcome)
}

/// Human-readable inspection report.
#[must_use]
#[allow(clippy::too_many_lines, reason = "one section per reported fact group")]
pub fn format_report(path: &Path, report: &AcroFormReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "File: {}", path.display());
    let _ = writeln!(out, "Fields: {}", report.fields.len());
    let _ = writeln!(
        out,
        "Push buttons: {}   Signature fields: {}",
        report.push_buttons, report.signature_fields
    );
    let _ = writeln!(
        out,
        "XFA: {}",
        if report.xfa.present {
            format!(
                "present ({} packet(s): {})",
                report.xfa.packet_count,
                report.xfa.packets.join(", ")
            )
        } else {
            "absent".to_owned()
        }
    );
    let _ = writeln!(
        out,
        "NeedAppearances: {}",
        if report.need_appearances { "yes" } else { "no" }
    );
    let _ = writeln!(out, "\nTab order:");
    if report.document_tab_order.is_empty() {
        out.push_str("  (none)\n");
    }
    for (index, name) in report.document_tab_order.iter().enumerate() {
        let _ = writeln!(out, "  {index}: {name}");
    }
    for page in &report.page_tab_orders {
        if page.field_names.is_empty() {
            continue;
        }
        let _ = writeln!(
            out,
            "  page {}: {}",
            page.page_number,
            page.field_names.join(", ")
        );
    }
    let _ = writeln!(out, "\nFields:");
    if report.fields.is_empty() {
        out.push_str("  (none)\n");
    }
    for field in &report.fields {
        let value = field.value.as_deref().unwrap_or("");
        let _ = writeln!(
            out,
            "  {} [{}] page(s) {} value {:?} default {:?} tab {}",
            field.name,
            field.kind.as_str(),
            field
                .page_numbers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
            value,
            field.default_value.as_deref().unwrap_or(""),
            field
                .tab_index
                .map_or_else(|| "-".to_owned(), |index| index.to_string()),
        );
        let mut flags: Vec<&str> = Vec::new();
        if field.read_only {
            flags.push("read-only");
        }
        if field.required {
            flags.push("required");
        }
        if field.multiline {
            flags.push("multiline");
        }
        if !flags.is_empty() {
            let _ = writeln!(out, "    flags: {}", flags.join(", "));
        }
        if let Some(tooltip) = &field.tooltip {
            let _ = writeln!(out, "    tooltip: {tooltip}");
        }
        if !field.options.is_empty() {
            let _ = writeln!(out, "    options: {}", field.options.join(", "));
        }
        if let Some(rect) = field.rect {
            let _ = writeln!(
                out,
                "    rect: [{}, {}, {}, {}] ({} widget(s))",
                rect.x1, rect.y1, rect.x2, rect.y2, field.widget_count
            );
        }
    }
    if !report.warnings.is_empty() {
        let _ = writeln!(out, "\nWarnings:");
        for warning in &report.warnings {
            let _ = writeln!(out, "  {warning}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{form_data_from_report, format_report, plan_pdf_output};
    use mpdfu_engine::{
        AcroFieldInfo, AcroFieldKind, AcroFormReport, Document, NewAcroField, PageBox,
    };
    use mpdfu_runtime::OperationContext;

    #[test]
    fn report_data_exports_only_value_bearing_fields() {
        let report = AcroFormReport {
            fields: vec![
                AcroFieldInfo {
                    name: "text".to_owned(),
                    kind: AcroFieldKind::Text,
                    value: Some("x".to_owned()),
                    values: vec!["x".to_owned()],
                    default_value: None,
                    tooltip: None,
                    read_only: false,
                    required: false,
                    multiline: false,
                    page_numbers: vec![1],
                    rect: None,
                    widget_count: 1,
                    options: Vec::new(),
                    tab_index: Some(0),
                },
                AcroFieldInfo {
                    name: "button".to_owned(),
                    kind: AcroFieldKind::PushButton,
                    value: None,
                    values: Vec::new(),
                    default_value: None,
                    tooltip: None,
                    read_only: false,
                    required: false,
                    multiline: false,
                    page_numbers: vec![1],
                    rect: None,
                    widget_count: 1,
                    options: Vec::new(),
                    tab_index: Some(1),
                },
            ],
            ..AcroFormReport::default()
        };
        let data = form_data_from_report(&report);
        assert_eq!(data.len(), 1);
        assert_eq!(data.names(), vec!["text"]);
    }

    #[test]
    fn report_text_lists_tab_order_and_fields() {
        let report = AcroFormReport {
            document_tab_order: vec!["a".to_owned()],
            fields: vec![AcroFieldInfo {
                name: "a".to_owned(),
                kind: AcroFieldKind::Text,
                value: Some("v".to_owned()),
                values: vec!["v".to_owned()],
                default_value: None,
                tooltip: Some("tip".to_owned()),
                read_only: true,
                required: true,
                multiline: false,
                page_numbers: vec![1],
                rect: Some(PageBox {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 10.0,
                    y2: 10.0,
                }),
                widget_count: 1,
                options: vec!["one".to_owned()],
                tab_index: Some(0),
            }],
            ..AcroFormReport::default()
        };
        let text = format_report(std::path::Path::new("a.pdf"), &report);
        for expected in [
            "Tab order:",
            "0: a",
            "a [text]",
            "flags: read-only, required",
            "tooltip: tip",
            "options: one",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text}");
        }
    }

    #[test]
    fn default_output_names_are_deterministic() -> mpdfu_runtime::Result<()> {
        let dir = tempfile::tempdir().map_err(mpdfu_runtime::MpdfuError::Io)?;
        let input = dir.path().join("report.pdf");
        std::fs::write(&input, b"%PDF").map_err(mpdfu_runtime::MpdfuError::Io)?;
        let context = OperationContext::new();
        let planned = plan_pdf_output(&context, &input)?;
        assert_eq!(
            planned.file_name().and_then(|n| n.to_str()),
            Some("report-form.pdf")
        );
        assert!(!planned.exists());
        // The planner refuses an existing target without --overwrite.
        std::fs::write(&planned, b"old").map_err(mpdfu_runtime::MpdfuError::Io)?;
        let refused = plan_pdf_output(&context, &input);
        assert!(refused.is_err());
        if let Err(err) = refused {
            assert_eq!(err.exit_code(), 6);
        }
        let overwrite = OperationContext {
            overwrite: true,
            ..OperationContext::new()
        };
        assert_eq!(plan_pdf_output(&overwrite, &input)?, planned);
        Ok(())
    }

    #[test]
    fn created_field_is_exported_by_the_report_mapping() -> mpdfu_runtime::Result<()> {
        let mut document = Document::open_from_bytes(&fixture_bytes(), None)?;
        document.create_form_field(
            &NewAcroField::new("created", AcroFieldKind::Text)
                .on_page(1)
                .at(PageBox {
                    x1: 10.0,
                    y1: 10.0,
                    x2: 100.0,
                    y2: 30.0,
                })
                .with_value("value"),
        )?;
        let report = document.acroform_report();
        let data = form_data_from_report(&report);
        assert_eq!(data.get("created"), Some(&["value".to_owned()][..]));
        Ok(())
    }

    /// Minimal one-page PDF built through the engine's public fixture path.
    fn fixture_bytes() -> Vec<u8> {
        // A tiny hand-written one-page PDF: enough for the engine to open.
        let content = "BT /F1 12 Tf 50 700 Td (page) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> >>".to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
        ];
        let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}
