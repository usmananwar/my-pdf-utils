//! Saved presets and recent-settings history for the Insert tools.
//!
//! Presets go through the runtime [`PresetStore`] (`<config>/presets/`), and
//! the recent-settings ring is one plain JSON file in the config directory,
//! written atomically. Both hold only serialised tool settings - never a
//! password, key, or document text beyond the options the user typed - so
//! they are safe to inspect, back up, or delete.

use std::path::PathBuf;

use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::config::{AppDirs, PresetStore, PresetValues};
use mpdfu_runtime::{MpdfuError, Result};
use serde_json::{Map, Value};

use crate::insert::model::InsertOperation;

/// File name of the recent-settings history inside the config directory.
pub const HISTORY_FILE_NAME: &str = "insert-recent.json";
/// How many recent settings entries are kept.
pub const HISTORY_LIMIT: usize = 10;

fn internal(message: String) -> MpdfuError {
    MpdfuError::internal(message)
}

/// Named presets plus the recent-settings history.
#[derive(Debug, Clone)]
pub struct InsertPresets {
    store: PresetStore,
    config_dir: PathBuf,
}

impl InsertPresets {
    /// Use `config_dir` for presets and history (tests pass a temp dir).
    #[must_use]
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        let config_dir = config_dir.into();
        Self {
            store: PresetStore::new(&config_dir),
            config_dir,
        }
    }

    /// Resolve the per-user config directory from the environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(AppDirs::from_env().config_dir().to_path_buf())
    }

    /// Directory holding the preset files and the history file.
    #[must_use]
    pub fn config_dir(&self) -> &std::path::Path {
        &self.config_dir
    }

    /// Save `operation` under `name`, replacing any previous preset.
    ///
    /// # Errors
    /// Invalid preset name or an unwritable config directory.
    pub fn save(&self, name: &str, operation: &InsertOperation) -> Result<()> {
        self.store.save(name, &operation_values(operation)?)
    }

    /// Load the preset named `name`.
    ///
    /// # Errors
    /// Invalid name, unreadable file, or a file that is not valid settings.
    pub fn load(&self, name: &str) -> Result<Option<InsertOperation>> {
        match self.store.load(name)? {
            Some(values) => Ok(Some(operation_from_values(values)?)),
            None => Ok(None),
        }
    }

    /// Names of all stored presets, sorted.
    ///
    /// # Errors
    /// Unreadable presets directory.
    pub fn list(&self) -> Result<Vec<String>> {
        self.store.list()
    }

    /// Delete a preset (missing presets are a no-op).
    ///
    /// # Errors
    /// Invalid name or unremovable file.
    pub fn delete(&self, name: &str) -> Result<()> {
        self.store.delete(name)
    }

    fn history_path(&self) -> PathBuf {
        self.config_dir.join(HISTORY_FILE_NAME)
    }

    /// Read the recent-settings list (newest first).
    ///
    /// A missing or corrupted file yields an empty list: history is
    /// disposable and must never block start-up.
    ///
    /// # Errors
    /// Unreadable history file.
    pub fn recent(&self) -> Result<Vec<InsertOperation>> {
        let path = self.history_path();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        match serde_json::from_slice::<Vec<InsertOperation>>(&bytes) {
            Ok(entries) => Ok(entries),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// Record `operation` as the newest recent entry (deduplicated, capped
    /// at [`HISTORY_LIMIT`]).
    ///
    /// # Errors
    /// Unwritable config directory.
    pub fn record_recent(&self, operation: &InsertOperation) -> Result<()> {
        let mut entries = self.recent()?;
        entries.retain(|entry| entry != operation);
        entries.insert(0, operation.clone());
        entries.truncate(HISTORY_LIMIT);
        self.write_history(&entries)
    }

    /// Remove every recent entry.
    ///
    /// # Errors
    /// Unwritable config directory.
    pub fn clear_recent(&self) -> Result<()> {
        self.write_history(&[])
    }

    fn write_history(&self, entries: &[InsertOperation]) -> Result<()> {
        std::fs::create_dir_all(&self.config_dir)?;
        let bytes = serde_json::to_vec_pretty(entries)
            .map_err(|err| internal(format!("could not serialize recent settings: {err}")))?;
        write_atomic_with(
            &self.history_path(),
            &bytes,
            &WriteOptions::default().overwrite(),
        )
    }
}

/// One operation as the flat key/value map the preset store persists.
fn operation_values(operation: &InsertOperation) -> Result<PresetValues> {
    let value = serde_json::to_value(operation)
        .map_err(|err| internal(format!("could not serialize insert settings: {err}")))?;
    let Value::Object(object) = value else {
        return Err(internal(
            "insert settings did not serialize as a JSON object".to_owned(),
        ));
    };
    Ok(object.into_iter().collect())
}

/// Rebuild an operation from a stored preset map.
fn operation_from_values(values: PresetValues) -> Result<InsertOperation> {
    let object: Map<String, Value> = values.into_iter().collect();
    serde_json::from_value(Value::Object(object))
        .map_err(|err| MpdfuError::usage(format!("preset is not valid insert settings: {err}")))
}

#[cfg(test)]
mod tests {
    use super::{HISTORY_FILE_NAME, HISTORY_LIMIT, InsertPresets};
    use crate::insert::model::{
        HeaderFooterSettings, InsertOperation, PageNumberSettings, WatermarkSettings,
    };

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn presets_save_load_list_and_delete() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let presets = InsertPresets::new(dir.path());
        assert!(presets.list()?.is_empty());
        assert!(presets.load("draft")?.is_none());

        let operation = InsertOperation::Watermark(WatermarkSettings::text("DRAFT"));
        presets.save("draft", &operation)?;
        assert_eq!(presets.list()?, vec!["draft".to_owned()]);
        assert_eq!(presets.load("draft")?, Some(operation));

        presets.delete("draft")?;
        assert!(presets.list()?.is_empty());
        Ok(())
    }

    #[test]
    fn history_dedupes_limits_and_clears() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let presets = InsertPresets::new(dir.path());
        assert!(presets.recent()?.is_empty());

        let first = InsertOperation::Watermark(WatermarkSettings::text("one"));
        presets.record_recent(&first)?;
        presets.record_recent(&InsertOperation::HeaderFooter(
            HeaderFooterSettings::footer("two"),
        ))?;
        presets.record_recent(&first)?;
        let recent = presets.recent()?;
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0], first, "the repeated entry moves to the front");

        for index in 0..(HISTORY_LIMIT + 5) {
            presets.record_recent(&InsertOperation::PageNumbers(PageNumberSettings {
                format: format!("Page {{page}} #{index}"),
                ..PageNumberSettings::default()
            }))?;
        }
        assert_eq!(presets.recent()?.len(), HISTORY_LIMIT);
        assert!(dir.path().join(HISTORY_FILE_NAME).is_file());

        presets.clear_recent()?;
        assert!(presets.recent()?.is_empty());
        Ok(())
    }

    #[test]
    fn corrupted_history_fails_safe() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join(HISTORY_FILE_NAME), b"[[[")?;
        let presets = InsertPresets::new(dir.path());
        assert!(presets.recent()?.is_empty());
        Ok(())
    }

    #[test]
    fn invalid_preset_names_are_usage_errors() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let presets = InsertPresets::new(dir.path());
        let operation = InsertOperation::Flatten(super::super::model::FlattenSettings::all());
        let err = presets
            .save("../escape", &operation)
            .err()
            .ok_or("invalid name must fail")?;
        assert_eq!(err.exit_code(), 2);
        Ok(())
    }
}
