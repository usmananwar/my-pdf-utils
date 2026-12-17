//! Optional local inventory export (CSV or JSON).
//!
//! Exports are written only to an explicit local path through the runtime
//! atomic-write API. There is no network code and no implicit destination.

use std::path::Path;

use mpdfu_engine::AnnotationRecord;
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::{MpdfuError, Result};

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// Serialisation format for an annotation inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InventoryFormat {
    /// Comma-separated values with a header row.
    #[default]
    Csv,
    /// Pretty-printed JSON array of annotation records.
    Json,
}

impl InventoryFormat {
    /// Infer the format from a file extension (`.csv` or `.json`).
    ///
    /// # Errors
    /// Usage error for an unknown extension.
    pub fn from_path(path: &Path) -> Result<Self> {
        match path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "csv" => Ok(Self::Csv),
            "json" => Ok(Self::Json),
            _ => Err(usage("inventory export needs a .csv or .json path")),
        }
    }

    /// Stable lowercase identifier.
    #[must_use]
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

fn csv_cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn optional(value: Option<&String>) -> &str {
    value.map_or("", String::as_str)
}

/// Render records as CSV with one row per annotation.
#[must_use]
pub fn to_csv(records: &[AnnotationRecord]) -> String {
    let mut out = String::from(
        "page,type,subtype,author,date,contents,summary,x1,y1,x2,y2,opacity,width,quad_points,ink_strokes,has_appearance\n",
    );
    for record in records {
        let cells = [
            record.page.to_string(),
            record.kind.identifier().to_owned(),
            record.subtype.clone(),
            optional(record.author.as_ref()).to_owned(),
            optional(record.modified.as_ref()).to_owned(),
            optional(record.contents.as_ref()).to_owned(),
            record.summary.clone(),
            format!("{}", record.rect.x1),
            format!("{}", record.rect.y1),
            format!("{}", record.rect.x2),
            format!("{}", record.rect.y2),
            format!("{}", record.opacity),
            format!("{}", record.width),
            record.quad_points.len().to_string(),
            record.ink_points.len().to_string(),
            record.has_appearance.to_string(),
        ];
        out.push_str(
            &cells
                .iter()
                .map(|cell| csv_cell(cell))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    }
    out
}

/// Render records as pretty JSON.
///
/// # Errors
/// Serialisation error (only possible for non-finite geometry, which the
/// engine never produces).
pub fn to_json(records: &[AnnotationRecord]) -> Result<String> {
    serde_json::to_string_pretty(records)
        .map_err(|err| MpdfuError::unsupported(format!("inventory JSON failed: {err}")))
}

/// Write an inventory to `path` atomically, inferring the format from the
/// extension.
///
/// # Errors
/// Usage error for an unknown extension, output-collision or I/O error from
/// the atomic-write API, and serialisation errors.
pub fn export_inventory(records: &[AnnotationRecord], path: &Path) -> Result<()> {
    let format = InventoryFormat::from_path(path)?;
    let bytes = match format {
        InventoryFormat::Csv => to_csv(records).into_bytes(),
        InventoryFormat::Json => to_json(records)?.into_bytes(),
    };
    write_atomic_with(path, &bytes, &WriteOptions::new())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{InventoryFormat, export_inventory, to_csv, to_json};
    use mpdfu_engine::{AnnotationId, AnnotationRecord, AnnotationType, PageBox};

    fn record() -> AnnotationRecord {
        AnnotationRecord {
            id: AnnotationId::from_numbers(3, 0),
            page: 1,
            kind: AnnotationType::Text,
            subtype: "Text".to_owned(),
            rect: PageBox {
                x1: 1.0,
                y1: 2.0,
                x2: 3.0,
                y2: 4.0,
            },
            author: Some("Alice, Reviewer".to_owned()),
            contents: Some("a note".to_owned()),
            modified: Some("D:20260101000000Z".to_owned()),
            subject: None,
            name: None,
            color: None,
            fill: None,
            opacity: 1.0,
            width: 1.0,
            quad_points: Vec::new(),
            ink_points: Vec::new(),
            line_endpoints: Vec::new(),
            points: Vec::new(),
            line_ends: None,
            has_appearance: true,
            summary: "note: a note".to_owned(),
        }
    }

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn csv_and_json_exports_are_parseable_and_local() -> TestResult<()> {
        let records = vec![record()];
        let csv = to_csv(&records);
        assert!(csv.starts_with("page,type,subtype,"));
        assert!(csv.contains("\"Alice, Reviewer\""));
        assert_eq!(csv.lines().count(), 2);
        let json = to_json(&records)?;
        assert!(json.contains("\"author\": \"Alice, Reviewer\""));

        let dir = tempfile::tempdir()?;
        let csv_path = dir.path().join("inventory.csv");
        let json_path = dir.path().join("inventory.json");
        export_inventory(&records, &csv_path)?;
        export_inventory(&records, &json_path)?;
        assert_eq!(std::fs::read_to_string(csv_path)?, csv);
        let parsed: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(json_path)?)?;
        assert_eq!(parsed.as_array().map_or(0, Vec::len), 1);
        Ok(())
    }

    #[test]
    fn unknown_extension_is_rejected_without_writing() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inventory.txt");
        assert!(export_inventory(&[], &path).is_err());
        assert!(!path.exists());
        assert_eq!(
            InventoryFormat::from_path(Path::new("a.JSON"))?,
            InventoryFormat::Json
        );
        Ok(())
    }
}
