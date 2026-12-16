//! Plain-data model shared by the forms CLI, the GUI controller, and the
//! data-exchange codecs.
//!
//! Field values use fully qualified names (the same dot-joined names the
//! engine reports). A field may hold one value (text, checkbox state, radio
//! export value, combo selection) or several (multi-select list box), so
//! every entry is a list of strings.

use std::path::{Path, PathBuf};

use mpdfu_engine::{AcroFieldEdit, AcroFieldKind, NewAcroField};
use serde::{Deserialize, Serialize};

/// One field's values, in document-independent form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormDataEntry {
    /// Fully qualified field name.
    pub name: String,
    /// Values: one for scalar fields, several for multi-select fields.
    pub values: Vec<String>,
}

/// Ordered field data exchanged between a document and a data file.
///
/// Order is the order entries were added (export order or import file
/// order), which keeps written files deterministic. Repeated names from an
/// imported file are kept as repeated entries and merged by the import
/// step, so no data is silently dropped while parsing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FormData {
    /// Entries in insertion order.
    pub entries: Vec<FormDataEntry>,
}

impl FormData {
    /// Empty data.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one entry (repeated names are preserved).
    pub fn push(&mut self, name: impl Into<String>, values: Vec<String>) {
        self.entries.push(FormDataEntry {
            name: name.into(),
            values,
        });
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Unique field names in first-seen order.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for entry in &self.entries {
            if !out.contains(&entry.name) {
                out.push(entry.name.clone());
            }
        }
        out
    }

    /// Merge repeated names into one entry per name, appending values in
    /// first-seen order.
    #[must_use]
    pub fn merged(&self) -> Self {
        let mut merged = Self::new();
        for entry in &self.entries {
            if let Some(existing) = merged
                .entries
                .iter_mut()
                .find(|candidate| candidate.name == entry.name)
            {
                existing.values.extend(entry.values.iter().cloned());
            } else {
                merged.entries.push(entry.clone());
            }
        }
        merged
    }

    /// Values of the first entry named `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&[String]> {
        self.entries
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| entry.values.as_slice())
    }

    /// Iterate over `(name, values)` pairs in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.values.as_slice()))
    }
}

/// Supported data-exchange formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DataFormat {
    /// PDF form-data format (FDF).
    Fdf,
    /// XML form-data format (XFDF).
    Xfdf,
    /// Structured JSON with a `fields` list.
    #[default]
    Json,
    /// Comma-separated rows with a `name,value` header.
    Csv,
}

impl DataFormat {
    /// Every format, in documentation order.
    pub const ALL: [Self; 4] = [Self::Fdf, Self::Xfdf, Self::Json, Self::Csv];

    /// Stable name used in CLI flags and JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fdf => "fdf",
            Self::Xfdf => "xfdf",
            Self::Json => "json",
            Self::Csv => "csv",
        }
    }

    /// Default file extension (without the dot).
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Fdf => "fdf",
            Self::Xfdf => "xfdf",
            Self::Json => "json",
            Self::Csv => "csv",
        }
    }

    /// Parse a format name (case-insensitive).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "fdf" => Some(Self::Fdf),
            "xfdf" => Some(Self::Xfdf),
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            _ => None,
        }
    }

    /// Guess the format from a file extension.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|extension| extension.to_str())
            .and_then(Self::parse)
    }
}

/// How an import handles fields that do not line up with the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MismatchPolicy {
    /// Apply the matching fields and report the rest (the default).
    #[default]
    Skip,
    /// Fail before writing anything when the data names a field the
    /// document does not have.
    Fail,
}

impl MismatchPolicy {
    /// Stable name used in CLI flags and JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Fail => "fail",
        }
    }

    /// Parse a policy name.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "skip" => Some(Self::Skip),
            "fail" => Some(Self::Fail),
            _ => None,
        }
    }
}

/// One name/value pair to fill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSet {
    /// Fully qualified field name.
    pub name: String,
    /// Values for the field.
    pub values: Vec<String>,
}

/// Report of an import's field-name mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ImportReport {
    /// Fields present in both data and document that were applied.
    pub applied: Vec<String>,
    /// Data fields absent from the document (not written).
    pub missing_in_document: Vec<String>,
    /// Document fields absent from the data (left untouched).
    pub missing_in_data: Vec<String>,
    /// Data fields present in the document but not fillable (push
    /// buttons, signature fields).
    pub skipped_unfillable: Vec<String>,
    /// Number of value-bearing fields in the document.
    pub fields_in_document: usize,
    /// Number of unique field names in the data file.
    pub fields_in_data: usize,
    /// Policy that decided the mismatch handling.
    pub policy: MismatchPolicy,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
}

impl ImportReport {
    /// Whether any data field or document field did not line up.
    #[must_use]
    pub fn has_mismatch(&self) -> bool {
        !self.missing_in_document.is_empty() || !self.missing_in_data.is_empty()
    }

    /// One-line human summary of the mapping.
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "{} applied, {} in data only, {} in document only",
            self.applied.len(),
            self.missing_in_document.len(),
            self.missing_in_data.len()
        )
    }
}

/// What a forms task does.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum FormOperation {
    /// Inspect fields, properties, tab order, and XFA status.
    #[default]
    Inspect,
    /// Fill fields, optionally flattening afterwards.
    Fill {
        /// Name/value pairs.
        fields: Vec<FieldSet>,
        /// Flatten the form after filling.
        flatten: bool,
        /// Flatten non-widget annotations too (only with `flatten`).
        annotations: bool,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Export field data to a data file.
    Export {
        /// Target format.
        format: DataFormat,
        /// Explicit data output path (`None` = deterministic default).
        output: Option<PathBuf>,
    },
    /// Import field data from a data file.
    Import {
        /// The data file to read.
        data: PathBuf,
        /// Explicit format (`None` = guess from the extension).
        format: Option<DataFormat>,
        /// Mismatch handling.
        mismatch: MismatchPolicy,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Reset all or selected fields to their defaults.
    Reset {
        /// Selected field names (empty = all).
        fields: Vec<String>,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Flatten the interactive form.
    Flatten {
        /// Flatten non-widget annotations too.
        annotations: bool,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Create a field.
    Create {
        /// Field description.
        spec: NewAcroField,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Edit a field's properties, position, or name.
    Edit {
        /// Field to edit.
        name: String,
        /// Requested changes.
        edit: AcroFieldEdit,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Delete fields.
    Delete {
        /// Field names to delete.
        names: Vec<String>,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
    /// Edit the document or per-page tab order.
    TabOrder {
        /// New order (field names).
        order: Vec<String>,
        /// Page for a per-page edit (`None` = document order).
        page: Option<u32>,
        /// Explicit PDF output path.
        output: Option<PathBuf>,
    },
}

impl FormOperation {
    /// Stable subcommand name.
    #[must_use]
    pub const fn subcommand(&self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::Fill { .. } => "fill",
            Self::Export { .. } => "export",
            Self::Import { .. } => "import",
            Self::Reset { .. } => "reset",
            Self::Flatten { .. } => "flatten",
            Self::Create { .. } => "create",
            Self::Edit { .. } => "edit",
            Self::Delete { .. } => "delete",
            Self::TabOrder { .. } => "tab-order",
        }
    }

    /// Whether the operation writes a PDF output.
    #[must_use]
    pub const fn writes_pdf(&self) -> bool {
        !matches!(self, Self::Inspect | Self::Export { .. })
    }

    /// Explicit PDF output path, when the operation has one.
    #[must_use]
    pub fn output(&self) -> Option<&Path> {
        match self {
            Self::Inspect => None,
            Self::Fill { output, .. }
            | Self::Export { output, .. }
            | Self::Import { output, .. }
            | Self::Reset { output, .. }
            | Self::Flatten { output, .. }
            | Self::Create { output, .. }
            | Self::Edit { output, .. }
            | Self::Delete { output, .. }
            | Self::TabOrder { output, .. } => output.as_deref(),
        }
    }
}

/// One forms task: an input document plus the operation to run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FormTask {
    /// Input PDF path.
    pub input: PathBuf,
    /// Operation to run.
    pub operation: FormOperation,
}

impl FormTask {
    /// A task running `operation` on `input`.
    #[must_use]
    pub fn new(input: impl Into<PathBuf>, operation: FormOperation) -> Self {
        Self {
            input: input.into(),
            operation,
        }
    }

    /// Stable subcommand name of the operation.
    #[must_use]
    pub const fn subcommand(&self) -> &'static str {
        self.operation.subcommand()
    }
}

/// Progress callback for forms operations (CLI passes a no-op, the GUI
/// bridges it to a background job).
pub trait FormProgressObserver {
    /// Report progress in `0..=total` units with a short message.
    fn progress(&mut self, done: u32, total: u32, message: &str);

    /// Whether the user asked to cancel; checked between steps.
    fn is_cancelled(&self) -> bool;
}

/// Observer that ignores everything.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopObserver;

impl FormProgressObserver for NoopObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}

    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Convenience: a field kind from its CLI name.
#[must_use]
pub fn field_kind_from_name(text: &str) -> Option<AcroFieldKind> {
    match text.trim().to_ascii_lowercase().as_str() {
        "text" => Some(AcroFieldKind::Text),
        "checkbox" | "check" => Some(AcroFieldKind::CheckBox),
        "radio" | "radiogroup" | "radio-group" => Some(AcroFieldKind::RadioGroup),
        "combo" | "combobox" | "combo-box" => Some(AcroFieldKind::ComboBox),
        "list" | "listbox" | "list-box" => Some(AcroFieldKind::ListBox),
        "pushbutton" | "push-button" | "button" => Some(AcroFieldKind::PushButton),
        "signature" | "sig" => Some(AcroFieldKind::Signature),
        _ => None,
    }
}
