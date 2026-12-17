//! Pure command application: high-level commands become reversible engine
//! transactions. No GUI and no CLI concerns live here.

use std::path::Path;

use mpdfu_engine::{Document, EditTransaction, FontRequest, FontStyle};
use mpdfu_runtime::{MpdfuError, Result};

use super::model::{EditCommand, EditOutcome, ImageSource};

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

impl EditOutcome {
    fn from_transaction(transaction: &EditTransaction) -> Self {
        Self {
            changed_objects: transaction.pages.len(),
            substitutions: transaction.substitution_notices(),
            warnings: transaction.warnings.clone(),
        }
    }

    fn merge(&mut self, other: &EditTransaction) {
        let next = Self::from_transaction(other);
        self.changed_objects += next.changed_objects;
        for notice in next.substitutions {
            if !self.substitutions.contains(&notice) {
                self.substitutions.push(notice);
            }
        }
        for warning in next.warnings {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
    }
}

/// Apply one command to `document`, returning the outcome and the exact
/// transaction needed to undo it.
///
/// # Errors
/// Usage error for an invalid selection, empty text, or an out-of-range page;
/// I/O or unsupported-input error propagated from the engine.
pub fn apply_command(
    document: &mut Document,
    command: &EditCommand,
) -> Result<(EditOutcome, EditTransaction)> {
    match command {
        EditCommand::EditText {
            page,
            id,
            text,
            style,
        } => {
            if id.trim().is_empty() {
                return Err(usage("no text object is selected"));
            }
            let transaction = document.edit_object_text(
                *page,
                id,
                text,
                style.font.as_ref(),
                style.size,
                style.color,
            )?;
            Ok((EditOutcome::from_transaction(&transaction), transaction))
        }
        EditCommand::InsertText {
            page,
            bounds,
            text,
            style,
        } => {
            let font = style
                .font
                .clone()
                .unwrap_or_else(|| FontRequest::new("Helvetica").style(FontStyle::Regular));
            let size = style.size.unwrap_or(12.0);
            let color = style.color.unwrap_or([0.0, 0.0, 0.0]);
            let transaction = document.insert_text(*page, text, *bounds, &font, size, color)?;
            Ok((EditOutcome::from_transaction(&transaction), transaction))
        }
        EditCommand::InsertImage {
            page,
            bounds,
            image,
        } => {
            let transaction = match image {
                ImageSource::Path(path) => {
                    document.insert_image_file(*page, Path::new(path), *bounds)?
                }
                ImageSource::Bytes(bytes) => document.insert_image_bytes(*page, bytes, *bounds)?,
            };
            Ok((EditOutcome::from_transaction(&transaction), transaction))
        }
        EditCommand::Move { page, ids, dx, dy } => {
            require_ids(ids)?;
            let transaction = document.move_objects(*page, ids, *dx, *dy)?;
            Ok((EditOutcome::from_transaction(&transaction), transaction))
        }
        EditCommand::Resize { page, ids, sx, sy } => {
            require_ids(ids)?;
            let transaction = document.resize_objects(*page, ids, *sx, *sy)?;
            Ok((EditOutcome::from_transaction(&transaction), transaction))
        }
        EditCommand::Delete { page, ids } => {
            require_ids(ids)?;
            let transaction = document.delete_objects(*page, ids)?;
            Ok((EditOutcome::from_transaction(&transaction), transaction))
        }
        EditCommand::SetGeometry { pages, geometry } => {
            let selection = pages.resolve(document.page_count());
            if selection.is_empty() {
                return Err(usage("no pages are selected for the geometry change"));
            }
            let mut outcome = EditOutcome::default();
            let mut merged = EditTransaction::default();
            for page in selection {
                let transaction = document.set_page_geometry(page, geometry)?;
                outcome.merge(&transaction);
                merged.geometry.extend(transaction.geometry);
                merged.pages.extend(transaction.pages);
                merged.fonts.extend(transaction.fonts);
                merged.warnings.extend(transaction.warnings);
            }
            Ok((outcome, merged))
        }
    }
}

fn require_ids(ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Err(usage("no objects are selected"));
    }
    if ids.iter().any(|id| id.trim().is_empty()) {
        return Err(usage("an object id is empty"));
    }
    Ok(())
}
