//! Per-user configuration, recent files, and named presets.
//!
//! Directories follow OS conventions (platform config/state/temp roots plus
//! the application directory name) and can be overridden with environment
//! variables — `MPDFU_CONFIG_DIR`, `MPDFU_LOG_DIR`, and `MPDFU_TEMP_DIR` —
//! so tests and portable installs can redirect every file this crate writes.
//! [`AppDirs::resolve`] exposes the resolution logic with an injectable
//! lookup, letting tests verify overrides without mutating process-global
//! environment state.
//!
//! All files are written atomically through [`crate::atomic_io`] and contain
//! **no secrets**: credentials, passphrases, and key material live only in
//! [`crate::key_store`]. Config, recent files, and presets are plain,
//! user-inspectable JSON files that can be deleted at any time (the next
//! load recreates defaults).

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_io::{WriteOptions, write_atomic_with};
use crate::{MpdfuError, Result};

/// Environment variable that overrides the per-user config directory.
pub const CONFIG_DIR_ENV: &str = "MPDFU_CONFIG_DIR";
/// Environment variable that overrides the log directory.
pub const LOG_DIR_ENV: &str = "MPDFU_LOG_DIR";
/// Environment variable that overrides the temp-directory base.
pub const TEMP_DIR_ENV: &str = "MPDFU_TEMP_DIR";

/// Directory name used under each OS convention root.
const APP_DIR_NAME: &str = "my-pdf-utils";

/// File name of the JSON settings file inside the config directory.
pub const CONFIG_FILE_NAME: &str = "config.json";
/// File name of the recent-files list inside the config directory.
pub const RECENT_FILE_NAME: &str = "recent.json";
/// Directory name for named presets inside the config directory.
pub const PRESETS_DIR_NAME: &str = "presets";

/// Number of entries kept in a default recent-files list.
pub const DEFAULT_RECENT_MAX: usize = 10;

/// Resolved per-user directories.
///
/// Build one with [`AppDirs::from_env`] (production) or
/// [`AppDirs::resolve`] (tests inject their own lookup) or
/// [`AppDirs::new`] (fully explicit paths).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    config: PathBuf,
    logs: PathBuf,
    temp: PathBuf,
}

impl AppDirs {
    /// Build directories from explicit paths (used by tests and tools).
    #[must_use]
    pub fn new(
        config_dir: impl Into<PathBuf>,
        log_dir: impl Into<PathBuf>,
        temp_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            config: config_dir.into(),
            logs: log_dir.into(),
            temp: temp_dir.into(),
        }
    }

    /// Resolve directories from the process environment.
    ///
    /// Reads `MPDFU_CONFIG_DIR`, `MPDFU_LOG_DIR`, and `MPDFU_TEMP_DIR`
    /// first, falling back to OS conventions (XDG base directories or the
    /// roaming/local app-data directories, plus the OS temp directory).
    #[must_use]
    pub fn from_env() -> Self {
        Self::resolve(|key| env::var_os(key))
    }

    /// Resolve directories using `lookup` to read environment variables.
    ///
    /// This is the testable core of [`AppDirs::from_env`]: tests pass a
    /// closure instead of mutating process-global environment state, so
    /// parallel tests cannot race each other.
    #[must_use]
    pub fn resolve(lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        let config_dir =
            env_override(&lookup, CONFIG_DIR_ENV).unwrap_or_else(|| default_config_dir(&lookup));
        let log_dir =
            env_override(&lookup, LOG_DIR_ENV).unwrap_or_else(|| default_log_dir(&lookup));
        let temp_dir =
            env_override(&lookup, TEMP_DIR_ENV).unwrap_or_else(|| default_temp_dir(&lookup));
        Self {
            config: config_dir,
            logs: log_dir,
            temp: temp_dir,
        }
    }

    /// Directory holding `config.json`, `recent.json`, and `presets/`.
    #[must_use]
    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    /// Directory holding log files.
    #[must_use]
    pub fn log_dir(&self) -> &Path {
        &self.logs
    }

    /// Base directory for per-operation temporary workspaces.
    #[must_use]
    pub fn temp_dir(&self) -> &Path {
        &self.temp
    }
}

/// The config directory from the process environment.
#[must_use]
pub fn config_dir() -> PathBuf {
    AppDirs::from_env().config_dir().to_path_buf()
}

/// The log directory from the process environment.
#[must_use]
pub fn log_dir() -> PathBuf {
    AppDirs::from_env().log_dir().to_path_buf()
}

/// The temp-workspace base directory from the process environment.
#[must_use]
pub fn temp_dir() -> PathBuf {
    AppDirs::from_env().temp_dir().to_path_buf()
}

fn non_empty(value: OsString) -> Option<PathBuf> {
    if value.is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

fn env_override(lookup: &impl Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    lookup(key).and_then(non_empty)
}

fn default_config_dir(lookup: &impl Fn(&str) -> Option<OsString>) -> PathBuf {
    if cfg!(windows) {
        if let Some(dir) = env_override(lookup, "APPDATA") {
            return dir.join(APP_DIR_NAME);
        }
        if let Some(home) = env_override(lookup, "USERPROFILE") {
            return home.join("AppData").join("Roaming").join(APP_DIR_NAME);
        }
    } else {
        if let Some(dir) = env_override(lookup, "XDG_CONFIG_HOME") {
            return dir.join(APP_DIR_NAME);
        }
        if let Some(home) = env_override(lookup, "HOME") {
            return home.join(".config").join(APP_DIR_NAME);
        }
    }
    PathBuf::from(APP_DIR_NAME)
}

fn default_log_dir(lookup: &impl Fn(&str) -> Option<OsString>) -> PathBuf {
    if cfg!(windows) {
        if let Some(dir) = env_override(lookup, "LOCALAPPDATA") {
            return dir.join(APP_DIR_NAME).join("logs");
        }
        if let Some(home) = env_override(lookup, "USERPROFILE") {
            return home
                .join("AppData")
                .join("Local")
                .join(APP_DIR_NAME)
                .join("logs");
        }
    } else {
        if let Some(dir) = env_override(lookup, "XDG_STATE_HOME") {
            return dir.join(APP_DIR_NAME).join("logs");
        }
        if let Some(home) = env_override(lookup, "HOME") {
            return home
                .join(".local")
                .join("state")
                .join(APP_DIR_NAME)
                .join("logs");
        }
    }
    PathBuf::from(APP_DIR_NAME).join("logs")
}

fn default_temp_dir(lookup: &impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let base = env_override(lookup, "TMPDIR")
        .or_else(|| env_override(lookup, "TEMP"))
        .or_else(|| env_override(lookup, "TMP"))
        .unwrap_or_else(env::temp_dir);
    base.join(APP_DIR_NAME)
}

/// Application settings, persisted as `config.json`.
///
/// Forward-compatible: unknown JSON fields are ignored and missing fields
/// fall back to defaults, so a newer or older file never breaks loading.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Optional directory override resolved from the environment or flags.
    pub data_dir: Option<PathBuf>,
}

impl Config {
    /// Build a configuration from defaults only (no file or environment I/O).
    #[must_use]
    pub fn defaults() -> Self {
        Self::default()
    }

    /// Load configuration from the environment config directory.
    ///
    /// A missing file yields [`Config::defaults`]; a corrupted file is an
    /// error (use [`Config::load_or_default`] to fail safe instead).
    ///
    /// # Errors
    /// Returns an error when the file exists but cannot be read or parsed.
    pub fn load() -> Result<Self> {
        Self::load_from(AppDirs::from_env().config_dir())
    }

    /// Load `config.json` from `dir`.
    ///
    /// A missing file is not an error: defaults are returned. A corrupted
    /// file fails with an internal error instead of silently mixing good
    /// and bad settings.
    ///
    /// # Errors
    /// Returns an error when the file exists but cannot be read or is not
    /// valid JSON.
    pub fn load_from(dir: &Path) -> Result<Self> {
        let path = dir.join(CONFIG_FILE_NAME);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::defaults()),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        serde_json::from_slice(&bytes).map_err(|err| {
            MpdfuError::internal(format!(
                "configuration file '{}' is not valid JSON: {err}",
                path.display()
            ))
        })
    }

    /// Fail-safe loader: a missing or corrupted file yields defaults.
    ///
    /// Use this at start-up when a broken settings file must never block
    /// the application; use [`Config::load_from`] when the caller wants to
    /// report the corruption.
    #[must_use]
    pub fn load_or_default(dir: &Path) -> Self {
        Self::load_from(dir).unwrap_or_default()
    }

    /// Save to the environment config directory (atomic replace).
    ///
    /// # Errors
    /// Returns an error when the directory or file cannot be written.
    pub fn save(&self) -> Result<()> {
        self.save_to(AppDirs::from_env().config_dir())
    }

    /// Save `config.json` into `dir`, replacing any previous file.
    ///
    /// # Errors
    /// Returns an error when the directory or file cannot be written.
    pub fn save_to(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|err| {
            MpdfuError::internal(format!("could not serialize configuration: {err}"))
        })?;
        write_atomic_with(
            &dir.join(CONFIG_FILE_NAME),
            &bytes,
            &WriteOptions::default().overwrite(),
        )
    }
}

/// Recent-files list persisted as `recent.json`, newest entry first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFiles {
    entries: Vec<PathBuf>,
    #[serde(default = "default_recent_max")]
    max: usize,
}

fn default_recent_max() -> usize {
    DEFAULT_RECENT_MAX
}

impl Default for RecentFiles {
    fn default() -> Self {
        Self::new(DEFAULT_RECENT_MAX)
    }
}

impl RecentFiles {
    /// A list that keeps at most `max` entries (`0` disables the list).
    #[must_use]
    pub fn new(max: usize) -> Self {
        Self {
            entries: Vec::new(),
            max,
        }
    }

    /// Add `path` to the front of the list, dropping duplicates and
    /// truncating to the configured maximum.
    pub fn add(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        self.entries.retain(|entry| entry != &path);
        self.entries.insert(0, path);
        self.entries.truncate(self.max);
    }

    /// Remove every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Entries, newest first.
    #[must_use]
    pub fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    /// Number of entries currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the list is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Load `recent.json` from `dir`.
    ///
    /// A missing file yields an empty list. A corrupted list also yields an
    /// empty list — recent history is disposable, so it fails safe rather
    /// than blocking start-up.
    ///
    /// # Errors
    /// Returns an error when the file exists but cannot be read.
    pub fn load_from(dir: &Path) -> Result<Self> {
        let path = dir.join(RECENT_FILE_NAME);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        match serde_json::from_slice(&bytes) {
            Ok(recent) => Ok(recent),
            Err(_) => Ok(Self::default()),
        }
    }

    /// Save `recent.json` into `dir`, replacing any previous file.
    ///
    /// # Errors
    /// Returns an error when the directory or file cannot be written.
    pub fn save_to(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|err| {
            MpdfuError::internal(format!("could not serialize recent files: {err}"))
        })?;
        write_atomic_with(
            &dir.join(RECENT_FILE_NAME),
            &bytes,
            &WriteOptions::default().overwrite(),
        )
    }
}

/// A preset: a named JSON map of option keys to values.
pub type PresetValues = BTreeMap<String, serde_json::Value>;

/// Named presets stored as individual JSON files under
/// `<config>/presets/<name>.json`.
///
/// Presets are user-inspectable plain JSON and must never hold secrets.
#[derive(Debug, Clone)]
pub struct PresetStore {
    dir: PathBuf,
}

impl PresetStore {
    /// Store presets under `config_dir/presets`.
    #[must_use]
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: config_dir.into().join(PRESETS_DIR_NAME),
        }
    }

    /// Directory holding the preset files (created on first save).
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Save `values` under `name`, replacing any previous preset.
    ///
    /// # Errors
    /// Returns an error when the name is invalid or the file cannot be
    /// written.
    pub fn save(&self, name: &str, values: &PresetValues) -> Result<()> {
        let path = self.preset_path(name)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(values).map_err(|err| {
            MpdfuError::internal(format!("could not serialize preset '{name}': {err}"))
        })?;
        write_atomic_with(&path, &bytes, &WriteOptions::default().overwrite())
    }

    /// Load the preset named `name`, if it exists.
    ///
    /// # Errors
    /// Returns an error when the name is invalid, the file cannot be
    /// read, or it is not valid JSON.
    pub fn load(&self, name: &str) -> Result<Option<PresetValues>> {
        let path = self.preset_path(name)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        serde_json::from_slice(&bytes).map(Some).map_err(|err| {
            MpdfuError::internal(format!(
                "preset file '{}' is not valid JSON: {err}",
                path.display()
            ))
        })
    }

    /// Names of all stored presets, sorted.
    ///
    /// # Errors
    /// Returns an error when the presets directory exists but cannot be
    /// read; a missing directory yields an empty list.
    pub fn list(&self) -> Result<Vec<String>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if let Some(stem) = file_name.strip_suffix(".json") {
                names.push(stem.to_owned());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// Delete the preset named `name`; deleting a missing preset is a
    /// no-op.
    ///
    /// # Errors
    /// Returns an error when the name is invalid or the file cannot be
    /// removed.
    pub fn delete(&self, name: &str) -> Result<()> {
        let path = self.preset_path(name)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(MpdfuError::Io(err)),
        }
    }

    fn preset_path(&self, name: &str) -> Result<PathBuf> {
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(MpdfuError::usage(format!(
                "invalid preset name '{name}': use up to 64 letters, digits, '-' or '_'"
            )));
        }
        Ok(self.dir.join(format!("{name}.json")))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        APP_DIR_NAME, AppDirs, CONFIG_DIR_ENV, CONFIG_FILE_NAME, Config, DEFAULT_RECENT_MAX,
        LOG_DIR_ENV, PresetStore, RECENT_FILE_NAME, RecentFiles, TEMP_DIR_ENV,
    };
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn env_overrides_win_over_os_defaults() {
        let dirs = AppDirs::resolve(|key| match key {
            CONFIG_DIR_ENV => Some(OsString::from("/custom/config")),
            LOG_DIR_ENV => Some(OsString::from("/custom/logs")),
            TEMP_DIR_ENV => Some(OsString::from("/custom/tmp")),
            _ => None,
        });
        assert_eq!(dirs.config_dir(), PathBuf::from("/custom/config"));
        assert_eq!(dirs.log_dir(), PathBuf::from("/custom/logs"));
        assert_eq!(dirs.temp_dir(), PathBuf::from("/custom/tmp"));
    }

    #[test]
    fn default_dirs_follow_os_conventions() {
        let dirs = AppDirs::resolve(|key| match key {
            "HOME" => Some(OsString::from("/home/tester")),
            "APPDATA" => Some(OsString::from(r"C:\Users\tester\AppData\Roaming")),
            "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\tester\AppData\Local")),
            "USERPROFILE" => Some(OsString::from(r"C:\Users\tester")),
            _ => None,
        });
        assert!(dirs.config_dir().ends_with(APP_DIR_NAME));
        assert!(dirs.log_dir().ends_with("logs"));
        assert!(dirs.temp_dir().ends_with(APP_DIR_NAME));
    }

    #[test]
    fn empty_env_override_is_ignored() {
        let dirs = AppDirs::resolve(|key| match key {
            CONFIG_DIR_ENV => Some(OsString::new()),
            "HOME" => Some(OsString::from("/home/tester")),
            "APPDATA" => Some(OsString::from(r"C:\Users\tester\AppData\Roaming")),
            "USERPROFILE" => Some(OsString::from(r"C:\Users\tester")),
            _ => None,
        });
        assert!(dirs.config_dir().ends_with(APP_DIR_NAME));
    }

    #[test]
    fn explicit_construction_is_hermetic() {
        let dirs = AppDirs::new("/cfg", "/logs", "/tmp");
        assert_eq!(dirs.config_dir(), PathBuf::from("/cfg"));
        assert_eq!(dirs.log_dir(), PathBuf::from("/logs"));
        assert_eq!(dirs.temp_dir(), PathBuf::from("/tmp"));
    }

    #[test]
    fn config_roundtrips_atomically() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let config = Config {
            data_dir: Some(PathBuf::from("/data")),
        };
        config.save_to(dir.path())?;
        assert!(dir.path().join(CONFIG_FILE_NAME).is_file());
        let loaded = Config::load_from(dir.path())?;
        assert_eq!(loaded, config);
        Ok(())
    }

    #[test]
    fn missing_config_yields_defaults() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let loaded = Config::load_from(dir.path())?;
        assert_eq!(loaded, Config::defaults());
        Ok(())
    }

    #[test]
    fn corrupted_config_fails_safe() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join(CONFIG_FILE_NAME), b"{ not json")?;

        let strict = Config::load_from(dir.path());
        assert!(strict.is_err(), "strict load must report corruption");
        if let Err(err) = strict {
            assert_eq!(err.exit_code(), 9, "corrupt config maps to internal");
        }

        let lenient = Config::load_or_default(dir.path());
        assert_eq!(lenient, Config::defaults(), "lenient load fails safe");
        Ok(())
    }

    #[test]
    fn recent_files_dedupe_truncate_and_clear() {
        let mut recent = RecentFiles::new(2);
        recent.add("/docs/a.pdf");
        recent.add("/docs/b.pdf");
        recent.add("/docs/a.pdf");
        assert_eq!(
            recent.entries(),
            [PathBuf::from("/docs/a.pdf"), PathBuf::from("/docs/b.pdf")]
        );
        assert_eq!(recent.len(), 2);
        assert!(!recent.is_empty());

        recent.clear();
        assert!(recent.is_empty());
        assert_eq!(recent.len(), 0);
    }

    #[test]
    fn recent_files_default_capacity_is_limited() {
        let mut recent = RecentFiles::default();
        for index in 0..(DEFAULT_RECENT_MAX + 5) {
            recent.add(format!("/docs/{index}.pdf"));
        }
        assert_eq!(recent.len(), DEFAULT_RECENT_MAX);
        // Newest entry is first.
        assert_eq!(
            recent.entries().first(),
            Some(&PathBuf::from(format!(
                "/docs/{}.pdf",
                DEFAULT_RECENT_MAX + 4
            )))
        );
    }

    #[test]
    fn recent_files_roundtrip_and_clear() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut recent = RecentFiles::default();
        recent.add("/docs/report.pdf");
        recent.save_to(dir.path())?;
        let loaded = RecentFiles::load_from(dir.path())?;
        assert_eq!(loaded, recent);

        let mut cleared = loaded;
        cleared.clear();
        cleared.save_to(dir.path())?;
        assert!(RecentFiles::load_from(dir.path())?.is_empty());
        Ok(())
    }

    #[test]
    fn corrupted_recent_list_resets_to_empty() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join(RECENT_FILE_NAME), b"[[[")?;
        let loaded = RecentFiles::load_from(dir.path())?;
        assert!(loaded.is_empty());
        Ok(())
    }

    #[test]
    fn preset_save_load_list_delete() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = PresetStore::new(dir.path());

        assert!(store.list()?.is_empty());
        assert!(store.load("missing")?.is_none());

        let mut values = BTreeMap::new();
        values.insert("pages".to_owned(), serde_json::json!("1-3"));
        values.insert("dpi".to_owned(), serde_json::json!(300));
        store.save("scan-high", &values)?;
        assert_eq!(store.list()?, vec!["scan-high".to_owned()]);
        let loaded = store.load("scan-high")?.unwrap_or_default();
        assert_eq!(loaded, values);

        store.delete("scan-high")?;
        assert!(store.list()?.is_empty());
        assert!(store.load("scan-high")?.is_none());

        // Deleting again is a no-op.
        store.delete("scan-high")?;
        Ok(())
    }

    #[test]
    fn preset_names_are_validated() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = PresetStore::new(dir.path());
        let values = BTreeMap::new();

        let long_name = "n".repeat(65);
        for bad in ["", "../evil", "a b", "x/1", long_name.as_str()] {
            let result = store.save(bad, &values);
            assert!(result.is_err(), "preset name {bad:?} must be rejected");
            if let Err(err) = result {
                assert_eq!(err.exit_code(), 2, "invalid name maps to usage");
            }
        }
        assert!(!dir.path().join("presets").exists());
        Ok(())
    }

    #[test]
    fn corrupted_preset_fails_with_internal_error()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = PresetStore::new(dir.path());
        fs::create_dir_all(store.dir())?;
        fs::write(store.dir().join("bad.json"), b"not json")?;

        let result = store.load("bad");
        assert!(result.is_err(), "corrupt preset must be reported");
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 9);
        }
        Ok(())
    }
}
