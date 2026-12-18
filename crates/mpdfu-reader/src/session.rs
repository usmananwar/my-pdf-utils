//! Persisted reader session: last tabs with per-tab page, zoom, rotation,
//! and layout, plus the restore toggle.
//!
//! The GUI stores the JSON in its own settings file; this module owns the
//! schema, bounds checking, and the small file store used by tests and
//! tooling. Restore is enabled by default and can be turned off or cleared
//! from the reader UI.

use std::path::{Path, PathBuf};

use mpdfu_runtime::Result;
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use serde::{Deserialize, Serialize};

use crate::view::{LayoutMode, ViewRotation, ZoomMode};

/// File name used by [`SessionStore`].
pub const SESSION_FILE_NAME: &str = "reader-session.json";
/// Schema version written with every snapshot.
pub const SESSION_VERSION: u32 = 1;
/// Largest number of remembered tabs.
pub const MAX_SESSION_TABS: usize = 32;
/// Largest accepted page number in a snapshot.
pub const MAX_SESSION_PAGE: usize = 1_000_000;
/// Largest session file read from disk (1 MiB).
pub const MAX_SESSION_BYTES: u64 = 1024 * 1024;

/// One remembered tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReaderTabState {
    /// Document path.
    pub path: PathBuf,
    /// 1-based page/chapter.
    pub page: usize,
    /// Zoom mode.
    pub zoom: ZoomMode,
    /// View rotation (never written to the file).
    pub rotation: ViewRotation,
    /// Layout mode.
    pub layout: LayoutMode,
}

impl ReaderTabState {
    /// A tab at the first page with default presentation.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            page: 1,
            zoom: ZoomMode::default_for_reading(),
            rotation: ViewRotation::None,
            layout: LayoutMode::Single,
        }
    }
}

/// Persisted reader settings and tabs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReaderSettings {
    /// Schema version of the snapshot.
    pub version: u32,
    /// Whether to restore the remembered tabs on start.
    pub restore_enabled: bool,
    /// Remembered tabs, most recently used first.
    pub tabs: Vec<ReaderTabState>,
    /// Index of the active tab.
    pub active: Option<usize>,
}

impl Default for ReaderSettings {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            restore_enabled: true,
            tabs: Vec::new(),
            active: None,
        }
    }
}

impl ReaderSettings {
    /// Drop invalid or excessive entries. Unknown future fields are already
    /// ignored by serde; this bounds what a hand-edited file can request.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.tabs.retain(|tab| {
            !tab.path.as_os_str().is_empty()
                && tab.path.as_os_str().len() <= 4096
                && tab.page >= 1
                && tab.page <= MAX_SESSION_PAGE
        });
        self.tabs.truncate(MAX_SESSION_TABS);
        if self.active.is_some_and(|index| index >= self.tabs.len()) {
            self.active = if self.tabs.is_empty() { None } else { Some(0) };
        }
        self
    }

    /// Paths in remembered order.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.tabs.iter().map(|tab| tab.path.clone()).collect()
    }

    /// Remembered state for one path.
    #[must_use]
    pub fn tab_for(&self, path: &Path) -> Option<&ReaderTabState> {
        self.tabs.iter().find(|tab| tab.path == path)
    }
}

/// Owner of one session file.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    /// Store inside `dir` (the runtime config directory in production).
    #[must_use]
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Directory holding the session file.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Full path of the session file.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.dir.join(SESSION_FILE_NAME)
    }

    /// Load the snapshot, returning defaults when the file is missing,
    /// oversized, or unreadable.
    #[must_use]
    pub fn load(&self) -> ReaderSettings {
        let Ok(metadata) = std::fs::metadata(self.path()) else {
            return ReaderSettings::default();
        };
        if metadata.len() > MAX_SESSION_BYTES {
            return ReaderSettings::default();
        }
        std::fs::read(self.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ReaderSettings>(&bytes).ok())
            .unwrap_or_default()
            .sanitized()
    }

    /// Persist a snapshot atomically.
    ///
    /// # Errors
    /// Returns an error when the directory or file cannot be written.
    pub fn save(&self, settings: &ReaderSettings) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(settings).map_err(|error| {
            mpdfu_runtime::MpdfuError::internal(format!(
                "could not serialize reader session: {error}"
            ))
        })?;
        std::fs::create_dir_all(&self.dir)?;
        write_atomic_with(&self.path(), &bytes, &WriteOptions::default().overwrite())
    }

    /// Forget every remembered tab while keeping the restore toggle.
    ///
    /// # Errors
    /// Returns an error when the file cannot be written.
    pub fn clear(&self) -> Result<ReaderSettings> {
        let mut settings = self.load();
        settings.tabs.clear();
        settings.active = None;
        self.save(&settings)?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_SESSION_TABS, ReaderSettings, ReaderTabState, SessionStore};
    use crate::view::{LayoutMode, ViewRotation, ZoomMode};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn defaults_restore_on_and_empty() {
        let settings = ReaderSettings::default();
        assert!(settings.restore_enabled);
        assert!(settings.tabs.is_empty());
        assert_eq!(settings.version, super::SESSION_VERSION);
        assert!(settings.active.is_none());
    }

    #[test]
    fn roundtrips_through_the_store() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let store = SessionStore::at(dir.path());
        assert!(
            store.load().restore_enabled,
            "missing file restores by default"
        );
        let mut settings = ReaderSettings::default();
        let mut tab = ReaderTabState::new("C:/docs/a.pdf");
        tab.page = 7;
        tab.zoom = ZoomMode::Percent(150);
        tab.rotation = ViewRotation::Cw90;
        tab.layout = LayoutMode::Continuous;
        settings.tabs.push(tab.clone());
        settings.active = Some(0);
        store.save(&settings)?;
        let loaded = store.load();
        assert_eq!(loaded.tabs, vec![tab]);
        assert_eq!(loaded.active, Some(0));
        assert_eq!(
            loaded.paths(),
            vec![std::path::PathBuf::from("C:/docs/a.pdf")]
        );
        assert_eq!(
            loaded.tab_for(std::path::Path::new("C:/docs/a.pdf")),
            Some(loaded.tabs.first().ok_or("tab")?)
        );
        let cleared = store.clear()?;
        assert!(cleared.tabs.is_empty());
        assert!(cleared.restore_enabled);
        Ok(())
    }

    #[test]
    fn corrupted_and_oversized_files_fall_back_to_defaults() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let store = SessionStore::at(dir.path());
        std::fs::write(store.path(), b"{ not json")?;
        assert_eq!(store.load(), ReaderSettings::default());
        let oversized = vec![b'x'; usize::try_from(super::MAX_SESSION_BYTES + 1)?];
        std::fs::write(store.path(), oversized)?;
        assert_eq!(store.load(), ReaderSettings::default());
        Ok(())
    }

    #[test]
    fn sanitizing_bounds_a_hand_edited_snapshot() {
        let mut settings = ReaderSettings::default();
        for index in 0..(MAX_SESSION_TABS + 10) {
            settings
                .tabs
                .push(ReaderTabState::new(format!("C:/docs/{index}.pdf")));
        }
        settings.tabs.push(ReaderTabState {
            path: std::path::PathBuf::new(),
            page: 1,
            zoom: ZoomMode::FitWidth,
            rotation: ViewRotation::None,
            layout: LayoutMode::Single,
        });
        settings.tabs.push(ReaderTabState {
            path: std::path::PathBuf::from("C:/docs/bad.pdf"),
            page: 0,
            zoom: ZoomMode::FitWidth,
            rotation: ViewRotation::None,
            layout: LayoutMode::Single,
        });
        settings.active = Some(999);
        let sanitized = settings.sanitized();
        assert_eq!(sanitized.tabs.len(), MAX_SESSION_TABS);
        assert_eq!(sanitized.active, Some(0));
        assert!(sanitized.tabs.iter().all(|tab| tab.page >= 1));
    }

    #[test]
    fn unknown_fields_are_ignored() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let store = SessionStore::at(dir.path());
        std::fs::write(
            store.path(),
            br#"{"restore_enabled": false, "future": 7, "tabs": []}"#,
        )?;
        let loaded = store.load();
        assert!(!loaded.restore_enabled);
        assert!(loaded.tabs.is_empty());
        Ok(())
    }
}
