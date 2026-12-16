//! Recent-files list persisted through the runtime config layer.
//!
//! The list format, deduplication, and truncation are owned by
//! [`mpdfu_runtime::config::RecentFiles`]; this wrapper adds the GUI's
//! dirty-tracking and save-on-change policy plus a clear action. Keeping it
//! separate means tests use an injected directory and never touch the real
//! per-user configuration.

use std::path::{Path, PathBuf};

use mpdfu_runtime::Result;
use mpdfu_runtime::config::RecentFiles;

/// GUI-side owner of the persisted recent-files list.
#[derive(Debug)]
pub struct RecentFilesStore {
    dir: PathBuf,
    recent: RecentFiles,
}

impl RecentFilesStore {
    /// Load `recent.json` from `dir` (missing or corrupt lists start empty).
    #[must_use]
    pub fn load(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let recent = RecentFiles::load_from(&dir).unwrap_or_default();
        Self { dir, recent }
    }

    /// Directory holding `recent.json`.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Entries, newest first.
    #[must_use]
    pub fn entries(&self) -> &[PathBuf] {
        self.recent.entries()
    }

    /// Whether the list is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.recent.is_empty()
    }

    /// Record an opened file and persist the list.
    ///
    /// # Errors
    /// Returns an error when the list cannot be written; the in-memory list
    /// is still updated so the session stays usable.
    pub fn record(&mut self, path: impl Into<PathBuf>) -> Result<()> {
        self.recent.add(path);
        self.persist()
    }

    /// Remove every entry and persist the empty list.
    ///
    /// # Errors
    /// Returns an error when the list cannot be written.
    pub fn clear(&mut self) -> Result<()> {
        self.recent.clear();
        self.persist()
    }

    /// Write the current list to disk atomically.
    ///
    /// # Errors
    /// Returns an error when the directory or file cannot be written.
    pub fn persist(&self) -> Result<()> {
        self.recent.save_to(&self.dir)
    }
}

#[cfg(test)]
mod tests {
    use super::RecentFilesStore;
    use mpdfu_runtime::config::RecentFiles;

    #[test]
    fn record_and_clear_persist_across_instances()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut store = RecentFilesStore::load(dir.path());
        assert!(store.is_empty());
        store.record("/docs/a.pdf")?;
        store.record("/docs/b.pdf")?;
        store.record("/docs/a.pdf")?;

        let reloaded = RecentFilesStore::load(dir.path());
        assert_eq!(
            reloaded.entries(),
            [
                std::path::PathBuf::from("/docs/a.pdf"),
                std::path::PathBuf::from("/docs/b.pdf"),
            ]
        );

        let mut cleared = reloaded;
        cleared.clear()?;
        assert!(RecentFilesStore::load(dir.path()).is_empty());
        Ok(())
    }

    #[test]
    fn capacity_and_order_come_from_the_runtime()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut store = RecentFilesStore::load(dir.path());
        for index in 0..(mpdfu_runtime::config::DEFAULT_RECENT_MAX + 3) {
            store.record(format!("/docs/{index}.pdf"))?;
        }
        assert_eq!(
            store.entries().len(),
            mpdfu_runtime::config::DEFAULT_RECENT_MAX
        );
        let persisted = RecentFiles::load_from(dir.path())?;
        assert_eq!(persisted.entries(), store.entries());
        Ok(())
    }

    #[test]
    fn corrupted_file_starts_empty() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join(mpdfu_runtime::config::RECENT_FILE_NAME),
            b"not json at all",
        )?;
        let store = RecentFilesStore::load(dir.path());
        assert!(store.is_empty());
        Ok(())
    }
}
