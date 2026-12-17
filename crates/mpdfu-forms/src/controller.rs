//! Frontend-neutral form model for the GUI forms screen.
//!
//! The screen holds a [`FormsForm`] with the user's raw text fields, builds a
//! validated [`FormTask`] from it, and runs the task through [`crate::ops`] -
//! the same code path the CLI uses - so equivalent fixtures and options give
//! equivalent documents and values in both frontends.
//!
//! [`TabTraversal`] is the logical Tab/Shift+Tab sequence over the document
//! tab order reported by the engine; it wraps at both ends and is tested
//! headlessly.

use std::path::PathBuf;

use mpdfu_engine::{
    AcroFieldEdit, AcroFieldKind, AcroFormReport, FieldAlignment, NewAcroField, PageBox,
    PushButtonAction,
};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{CommandOutcome, MpdfuError, OperationContext, Result};

use crate::model::{
    DataFormat, FieldSet, FormOperation, FormProgressObserver, FormTask, MismatchPolicy,
};
use crate::ops::execute_task;

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn trimmed(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty() { None } else { Some(value) }
}

/// Raw form state of the GUI forms screen.
///
/// Every field is the literal text/value the user entered; parsing and
/// validation happen in the `build_*_task` methods, which return the shared
/// runtime error type so the GUI shows the same messages as the CLI.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is one independent checkbox of the form"
)]
pub struct FormsForm {
    /// Input document path.
    pub input: String,
    /// Password for a protected input (empty = none).
    pub password: String,
    /// Explicit output path (empty = deterministic default).
    pub output: String,
    /// Output directory (empty = beside the input).
    pub out_dir: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only, write nothing.
    pub dry_run: bool,
    /// Selected field row in the report list.
    pub selected_field: usize,
    /// Field name used by fill/edit/delete.
    pub field_name: String,
    /// Field value used by fill (list selections separated by ';').
    pub field_value: String,
    /// Field type used by create.
    pub field_kind: AcroFieldKind,
    /// Page used by create or by a widget move.
    pub page: u32,
    /// Widget rectangle as `[x, y, width, height]` in points.
    pub rect: [f64; 4],
    /// Tooltip / alternate description.
    pub tooltip: String,
    /// Default value.
    pub default_value: String,
    /// Required flag.
    pub required: bool,
    /// Read-only flag.
    pub read_only: bool,
    /// Multiline text flag.
    pub multiline: bool,
    /// Multi-select list flag.
    pub multi_select: bool,
    /// Options for choice/radio fields, comma separated.
    pub options: String,
    /// Font size in points (0 = automatic).
    pub font_size: f64,
    /// Text colour as RGB components in `0.0..=1.0`.
    pub color: [f64; 3],
    /// Text alignment.
    pub alignment: FieldAlignment,
    /// Push-button action text (`uri:<text>` or `page:<n>`).
    pub action: String,
    /// Push-button caption.
    pub caption: String,
    /// Flatten non-widget annotations too.
    pub annotations: bool,
    /// Data file path for import/export.
    pub data_path: String,
    /// Data format for import/export.
    pub data_format: DataFormat,
    /// Mismatch policy for import.
    pub mismatch: MismatchPolicy,
    /// Reset only the selected field instead of all fields.
    pub reset_subset: bool,
    /// Page for a per-page tab-order edit (`None` = document order).
    pub tab_page: Option<u32>,
    /// Latest inspection report.
    pub report: Option<AcroFormReport>,
    /// Path the report was produced from.
    pub report_path: Option<PathBuf>,
}

impl Default for FormsForm {
    fn default() -> Self {
        Self {
            input: String::new(),
            password: String::new(),
            output: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
            selected_field: 0,
            field_name: String::new(),
            field_value: String::new(),
            field_kind: AcroFieldKind::Text,
            page: 1,
            rect: [100.0, 600.0, 200.0, 40.0],
            tooltip: String::new(),
            default_value: String::new(),
            required: false,
            read_only: false,
            multiline: false,
            multi_select: false,
            options: String::new(),
            font_size: 12.0,
            color: [0.0, 0.0, 0.0],
            alignment: FieldAlignment::Left,
            action: String::new(),
            caption: String::new(),
            annotations: false,
            data_path: String::new(),
            data_format: DataFormat::Json,
            mismatch: MismatchPolicy::Skip,
            reset_subset: false,
            tab_page: None,
            report: None,
            report_path: None,
        }
    }
}

impl FormsForm {
    /// Input path, required.
    ///
    /// # Errors
    /// Usage error when the input field is empty.
    pub fn input_path(&self) -> Result<PathBuf> {
        trimmed(&self.input)
            .map(PathBuf::from)
            .ok_or_else(|| usage("choose an input PDF first"))
    }

    /// Data file path, required by import.
    ///
    /// # Errors
    /// Usage error when the data field is empty.
    pub fn data_path(&self) -> Result<PathBuf> {
        trimmed(&self.data_path)
            .map(PathBuf::from)
            .ok_or_else(|| usage("choose a form-data file first"))
    }

    /// Explicit output path, when entered.
    fn output_path(&self) -> Option<PathBuf> {
        trimmed(&self.output).map(PathBuf::from)
    }

    /// Shared operation context matching the form's global options.
    #[must_use]
    pub fn operation_context(&self) -> OperationContext {
        OperationContext {
            out_dir: trimmed(&self.out_dir).map(PathBuf::from),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            yes: true,
            json: false,
            quiet: false,
            verbose: false,
            deterministic: false,
            password: trimmed(&self.password).map(Secret::from_text),
        }
    }

    /// Rectangle as a page box.
    ///
    /// # Errors
    /// Usage error for non-finite or non-positive width/height.
    pub fn rect_box(&self) -> Result<PageBox> {
        let [x, y, width, height] = self.rect;
        if ![x, y, width, height].iter().all(|value| value.is_finite())
            || width <= 0.0
            || height <= 0.0
        {
            return Err(usage(
                "rectangle needs a finite position and a positive width and height",
            ));
        }
        Ok(PageBox {
            x1: x,
            y1: y,
            x2: x + width,
            y2: y + height,
        })
    }

    /// Comma-separated options text as a list.
    #[must_use]
    pub fn options_list(&self) -> Vec<String> {
        self.options
            .split(',')
            .map(str::trim)
            .filter(|option| !option.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Values entered for the selected field: list boxes accept several,
    /// separated by `;`.
    #[must_use]
    pub fn field_values(&self) -> Vec<String> {
        if self.field_kind == AcroFieldKind::ListBox {
            let values: Vec<String> = self
                .field_value
                .split(';')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect();
            if !values.is_empty() {
                return values;
            }
        }
        vec![self.field_value.clone()]
    }

    /// Parse the push-button action text.
    ///
    /// # Errors
    /// Usage error for text that is not `uri:<text>` or `page:<n>`.
    pub fn push_action(&self) -> Result<Option<PushButtonAction>> {
        let Some(text) = trimmed(&self.action) else {
            return Ok(None);
        };
        if let Some(uri) = text.strip_prefix("uri:") {
            return Ok(Some(PushButtonAction::Uri(uri.to_owned())));
        }
        if let Some(page) = text.strip_prefix("page:") {
            let page: u32 = page
                .trim()
                .parse()
                .map_err(|_| usage("action page must be a whole page number: page:<n>"))?;
            return Ok(Some(PushButtonAction::GoToPage(page)));
        }
        Err(usage(
            "action must be 'uri:<text>' or 'page:<n>' (or empty)",
        ))
    }

    fn base_task(&self, operation: FormOperation) -> Result<FormTask> {
        Ok(FormTask::new(self.input_path()?, operation))
    }

    /// Task inspecting the input document.
    ///
    /// # Errors
    /// Usage error when the input field is empty.
    pub fn build_inspect_task(&self) -> Result<FormTask> {
        self.base_task(FormOperation::Inspect)
    }

    /// Task filling the entered field value.
    ///
    /// # Errors
    /// Usage error when the field name is empty or the input is missing.
    pub fn build_fill_task(&self) -> Result<FormTask> {
        let name = trimmed(&self.field_name)
            .ok_or_else(|| usage("enter the field name to fill"))?
            .to_owned();
        self.base_task(FormOperation::Fill {
            fields: vec![FieldSet {
                name,
                values: self.field_values(),
            }],
            flatten: false,
            annotations: self.annotations,
            output: self.output_path(),
        })
    }

    /// Task exporting field data.
    ///
    /// # Errors
    /// Usage error when the input is missing.
    pub fn build_export_task(&self) -> Result<FormTask> {
        self.base_task(FormOperation::Export {
            format: self.data_format,
            output: trimmed(&self.data_path).map(PathBuf::from),
        })
    }

    /// Task importing a data file.
    ///
    /// # Errors
    /// Usage error when the input or data path is missing.
    pub fn build_import_task(&self) -> Result<FormTask> {
        self.base_task(FormOperation::Import {
            data: self.data_path()?,
            format: Some(self.data_format),
            mismatch: self.mismatch,
            output: self.output_path(),
        })
    }

    /// Task resetting all fields or the selected one.
    ///
    /// # Errors
    /// Usage error when the input is missing or a subset reset has no field.
    pub fn build_reset_task(&self) -> Result<FormTask> {
        let fields = if self.reset_subset {
            vec![
                trimmed(&self.field_name)
                    .ok_or_else(|| usage("enter the field name to reset"))?
                    .to_owned(),
            ]
        } else {
            Vec::new()
        };
        self.base_task(FormOperation::Reset {
            fields,
            output: self.output_path(),
        })
    }

    /// Task flattening the form.
    ///
    /// # Errors
    /// Usage error when the input is missing.
    pub fn build_flatten_task(&self) -> Result<FormTask> {
        self.base_task(FormOperation::Flatten {
            annotations: self.annotations,
            output: self.output_path(),
        })
    }

    /// Task creating a field from the entered properties.
    ///
    /// # Errors
    /// Usage error for a missing name/rectangle or a bad action.
    pub fn build_create_task(&self) -> Result<FormTask> {
        let name = trimmed(&self.field_name)
            .ok_or_else(|| usage("enter a name for the new field"))?
            .to_owned();
        let mut spec = NewAcroField::new(name, self.field_kind)
            .on_page(self.page)
            .at(self.rect_box()?);
        spec.value = trimmed(&self.field_value).map(str::to_owned);
        spec.default_value = trimmed(&self.default_value).map(str::to_owned);
        spec.tooltip = trimmed(&self.tooltip).map(str::to_owned);
        spec.required = self.required;
        spec.read_only = self.read_only;
        spec.options = self.options_list();
        spec.multiline = self.multiline;
        spec.multi_select = self.multi_select;
        spec.font_size = Some(self.font_size);
        spec.color = Some(self.color);
        spec.alignment = self.alignment;
        spec.button_caption = trimmed(&self.caption).map(str::to_owned);
        spec.push_action = self.push_action()?;
        self.base_task(FormOperation::Create {
            spec,
            output: self.output_path(),
        })
    }

    /// Task editing the selected field.
    ///
    /// # Errors
    /// Usage error when the field name is empty or the rectangle is invalid.
    pub fn build_edit_task(&self) -> Result<FormTask> {
        let name = trimmed(&self.field_name)
            .ok_or_else(|| usage("select or enter the field to edit"))?
            .to_owned();
        let edit = AcroFieldEdit {
            new_name: None,
            tooltip: trimmed(&self.tooltip).map(str::to_owned),
            default_value: trimmed(&self.default_value).map(str::to_owned),
            required: Some(self.required),
            read_only: Some(self.read_only),
            rect: Some(self.rect_box()?),
            page_number: Some(self.page),
            font_size: Some(self.font_size),
            color: Some(self.color),
            alignment: Some(self.alignment),
            multiline: Some(self.multiline),
            options: None,
            push_action: self.push_action()?,
            caption: trimmed(&self.caption).map(str::to_owned),
        };
        self.base_task(FormOperation::Edit {
            name,
            edit,
            output: self.output_path(),
        })
    }

    /// Task deleting the selected field.
    ///
    /// # Errors
    /// Usage error when no field name was entered.
    pub fn build_delete_task(&self) -> Result<FormTask> {
        let name = trimmed(&self.field_name)
            .ok_or_else(|| usage("select or enter the field to delete"))?
            .to_owned();
        self.base_task(FormOperation::Delete {
            names: vec![name],
            output: self.output_path(),
        })
    }

    /// Task rewriting the tab order (document or one page).
    ///
    /// # Errors
    /// Usage error when the input is missing or no order is available.
    pub fn build_tab_order_task(&self, order: Vec<String>) -> Result<FormTask> {
        if order.is_empty() {
            return Err(usage("inspect the document first: the tab order is empty"));
        }
        self.base_task(FormOperation::TabOrder {
            order,
            page: self.tab_page,
            output: self.output_path(),
        })
    }

    /// Store a fresh inspection report and select its first field.
    pub fn load_report(&mut self, path: PathBuf, report: AcroFormReport) {
        self.report = Some(report);
        self.report_path = Some(path);
        self.selected_field = 0;
        if self
            .report
            .as_ref()
            .is_some_and(|report| !report.fields.is_empty())
        {
            self.select_field(0);
        }
    }

    /// Select one field of the loaded report and copy its properties into
    /// the editor fields.
    pub fn select_field(&mut self, index: usize) {
        let Some(field) = self
            .report
            .as_ref()
            .and_then(|report| report.fields.get(index))
            .cloned()
        else {
            return;
        };
        self.selected_field = index;
        self.field_name.clone_from(&field.name);
        self.field_kind = field.kind;
        self.field_value = field.value.clone().unwrap_or_default();
        self.default_value = field.default_value.clone().unwrap_or_default();
        self.tooltip = field.tooltip.clone().unwrap_or_default();
        self.required = field.required;
        self.read_only = field.read_only;
        self.multiline = field.multiline;
        self.options = field.options.join(", ");
        if let Some(page) = field.page_numbers.first() {
            self.page = *page;
        }
        if let Some(rect) = field.rect {
            self.rect = [rect.x1, rect.y1, rect.width(), rect.height()];
        }
    }

    /// Run a task synchronously (the headless test path and the worker body).
    ///
    /// # Errors
    /// The task's runtime error.
    pub fn run(
        &self,
        task: &FormTask,
        observer: &mut dyn FormProgressObserver,
    ) -> Result<CommandOutcome> {
        execute_task(task, &self.operation_context(), observer)
    }
}

/// Logical Tab/Shift+Tab traversal over the document tab order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabTraversal {
    names: Vec<String>,
    index: usize,
}

impl TabTraversal {
    /// Traversal over `names` (empty names are ignored), starting at the
    /// first field.
    #[must_use]
    pub fn new(names: Vec<String>) -> Self {
        Self {
            names: names.into_iter().filter(|name| !name.is_empty()).collect(),
            index: 0,
        }
    }

    /// Traversal over a report's document tab order.
    #[must_use]
    pub fn from_report(report: &AcroFormReport) -> Self {
        Self::new(report.document_tab_order.clone())
    }

    /// Field names in order.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Current position.
    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }

    /// Currently focused field.
    #[must_use]
    pub fn current(&self) -> Option<&String> {
        self.names.get(self.index)
    }

    /// Tab: advance with wrap-around.
    pub fn next_tab(&mut self) -> Option<&String> {
        if self.names.is_empty() {
            return None;
        }
        self.index = (self.index + 1) % self.names.len();
        self.current()
    }

    /// Shift+Tab: go back with wrap-around.
    pub fn previous_tab(&mut self) -> Option<&String> {
        if self.names.is_empty() {
            return None;
        }
        self.index = (self.index + self.names.len() - 1) % self.names.len();
        self.current()
    }

    /// Focus a named field; returns whether it exists.
    pub fn select(&mut self, name: &str) -> bool {
        match self.names.iter().position(|candidate| candidate == name) {
            Some(index) => {
                self.index = index;
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FormsForm, TabTraversal};
    use mpdfu_engine::AcroFormReport;

    #[test]
    fn tab_traversal_follows_the_configured_order_and_wraps() {
        let report = AcroFormReport {
            document_tab_order: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            ..AcroFormReport::default()
        };
        let mut traversal = TabTraversal::from_report(&report);
        assert_eq!(traversal.current().map(String::as_str), Some("a"));
        assert_eq!(traversal.next_tab().map(String::as_str), Some("b"));
        assert_eq!(traversal.next_tab().map(String::as_str), Some("c"));
        // Tab wraps to the first field.
        assert_eq!(traversal.next_tab().map(String::as_str), Some("a"));
        // Shift+Tab wraps backwards to the last field.
        assert_eq!(traversal.previous_tab().map(String::as_str), Some("c"));
        assert_eq!(traversal.previous_tab().map(String::as_str), Some("b"));
        assert!(traversal.select("a"));
        assert!(!traversal.select("nope"));
    }

    #[test]
    fn empty_traversal_is_graceful() {
        let mut traversal = TabTraversal::new(vec![String::new()]);
        assert_eq!(traversal.next_tab(), None);
        assert_eq!(traversal.previous_tab(), None);
        assert_eq!(traversal.current(), None);
    }

    #[test]
    fn form_builders_require_their_inputs() {
        let form = FormsForm::default();
        assert!(form.build_inspect_task().is_err());
        assert!(form.build_fill_task().is_err());
        let form = FormsForm {
            input: "a.pdf".to_owned(),
            ..FormsForm::default()
        };
        assert!(form.build_inspect_task().is_ok());
        assert!(form.build_fill_task().is_err());
        assert!(form.build_import_task().is_err());
    }

    #[test]
    fn list_values_split_on_semicolons_and_rect_is_validated() {
        let form = FormsForm {
            input: "a.pdf".to_owned(),
            field_name: "tags".to_owned(),
            field_value: "alpha; gamma".to_owned(),
            field_kind: mpdfu_engine::AcroFieldKind::ListBox,
            ..FormsForm::default()
        };
        assert_eq!(form.field_values(), vec!["alpha", "gamma"]);
        assert!(form.rect_box().is_ok());
        let bad = FormsForm {
            rect: [0.0, 0.0, 0.0, 10.0],
            ..FormsForm::default()
        };
        assert!(bad.rect_box().is_err());
    }

    #[test]
    fn push_action_parses_both_forms() {
        let form = FormsForm {
            action: "uri:https://example.invalid/".to_owned(),
            ..FormsForm::default()
        };
        assert!(matches!(
            form.push_action(),
            Ok(Some(mpdfu_engine::PushButtonAction::Uri(_)))
        ));
        let form = FormsForm {
            action: "page:3".to_owned(),
            ..FormsForm::default()
        };
        assert!(matches!(
            form.push_action(),
            Ok(Some(mpdfu_engine::PushButtonAction::GoToPage(3)))
        ));
        let form = FormsForm {
            action: "not-an-action".to_owned(),
            ..FormsForm::default()
        };
        assert!(form.push_action().is_err());
    }

    #[test]
    fn selecting_a_report_field_copies_its_properties() {
        use mpdfu_engine::{AcroFieldInfo, AcroFieldKind};
        let mut form = FormsForm::default();
        form.load_report(
            "in.pdf".into(),
            AcroFormReport {
                fields: vec![AcroFieldInfo {
                    name: "person.name".to_owned(),
                    kind: AcroFieldKind::Text,
                    value: Some("Ada".to_owned()),
                    values: vec!["Ada".to_owned()],
                    default_value: Some("A".to_owned()),
                    tooltip: Some("Name".to_owned()),
                    read_only: true,
                    required: true,
                    multiline: false,
                    page_numbers: vec![2],
                    rect: Some(mpdfu_engine::PageBox {
                        x1: 10.0,
                        y1: 20.0,
                        x2: 110.0,
                        y2: 40.0,
                    }),
                    widget_count: 1,
                    options: Vec::new(),
                    tab_index: Some(0),
                }],
                document_tab_order: vec!["person.name".to_owned()],
                ..AcroFormReport::default()
            },
        );
        assert_eq!(form.field_name, "person.name");
        assert_eq!(form.page, 2);
        assert!(form.required && form.read_only);
        form.select_field(0);
        let [x, y, width, height] = form.rect;
        for (actual, expected) in [(x, 10.0), (y, 20.0), (width, 100.0), (height, 20.0)] {
            assert!((actual - expected).abs() < 0.001, "{actual} != {expected}");
        }
        assert_eq!(form.tooltip, "Name");
    }
}
