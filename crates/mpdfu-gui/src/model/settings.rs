//! Per-user GUI settings persisted as JSON in the runtime config directory.
//!
//! The shared runtime [`mpdfu_runtime::config::Config`] type is owned by the
//! runtime crate and holds frontend-neutral settings, so the GUI keeps its own
//! small `gui-settings.json` next to `config.json`. It still uses the runtime
//! foundations for everything that matters: [`mpdfu_runtime::config::AppDirs`]
//! decides the location and [`mpdfu_runtime::atomic_io`] performs the write,
//! so a crash can never leave a half-written settings file behind.

use std::path::{Path, PathBuf};

use mpdfu_runtime::Result;
use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use serde::{Deserialize, Serialize};

/// File name of the GUI settings inside the config directory.
pub const SETTINGS_FILE_NAME: &str = "gui-settings.json";

/// Theme preference, persisted across runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the operating-system preference.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl ThemeMode {
    /// All modes, in menu order.
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::System, Self::Light, Self::Dark]
    }

    /// Whether this preference results in dark visuals, given the OS theme.
    #[must_use]
    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    /// Cycle to the next mode (for the toggle shortcut).
    #[must_use]
    pub fn toggled(self, currently_dark: bool) -> Self {
        if currently_dark {
            Self::Light
        } else {
            Self::Dark
        }
    }
}

/// Persisted GUI settings. Unknown fields are ignored and missing fields use
/// defaults, so older and newer files never break start-up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiSettings {
    /// Whether the first-run welcome was dismissed.
    pub welcome_dismissed: bool,
    /// Theme preference.
    pub theme: ThemeMode,
    /// Last directory used by the in-app file picker.
    pub last_directory: Option<PathBuf>,
    /// Last reader session snapshot (tabs, per-tab page/zoom/mode), as JSON
    /// owned by the reader domain. `None` until the reader saves one.
    pub reader_session: Option<String>,
}

/// Owner of one `gui-settings.json` file.
#[derive(Debug)]
pub struct SettingsStore {
    dir: PathBuf,
    settings: GuiSettings,
}

impl SettingsStore {
    /// Load settings from `dir`, falling back to defaults when the file is
    /// missing or unreadable.
    #[must_use]
    pub fn load(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let settings = std::fs::read(dir.join(SETTINGS_FILE_NAME))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { dir, settings }
    }

    /// Directory holding the settings file.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The current settings.
    #[must_use]
    pub fn settings(&self) -> &GuiSettings {
        &self.settings
    }

    /// Mutable access; call [`SettingsStore::save`] afterwards to persist.
    pub fn settings_mut(&mut self) -> &mut GuiSettings {
        &mut self.settings
    }

    /// Persist the current settings atomically (replacing the old file).
    ///
    /// # Errors
    /// Returns an error when the directory or file cannot be written.
    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let bytes = serde_json::to_vec_pretty(&self.settings).map_err(|error| {
            // i18n-exempt: internal error detail stored in MpdfuError.
            mpdfu_runtime::MpdfuError::internal(format!(
                "could not serialize GUI settings: {error}"
            ))
        })?;
        write_atomic_with(
            &self.dir.join(SETTINGS_FILE_NAME),
            &bytes,
            &WriteOptions::default().overwrite(),
        )
    }

    /// Dismiss the first-run welcome and persist it.
    ///
    /// # Errors
    /// Returns an error when the settings file cannot be written.
    pub fn dismiss_welcome(&mut self) -> Result<()> {
        self.settings.welcome_dismissed = true;
        self.save()
    }

    /// Change the theme preference and persist it.
    ///
    /// # Errors
    /// Returns an error when the settings file cannot be written.
    pub fn set_theme(&mut self, theme: ThemeMode) -> Result<()> {
        self.settings.theme = theme;
        self.save()
    }

    /// Remember the last picker directory and persist it.
    ///
    /// # Errors
    /// Returns an error when the settings file cannot be written.
    pub fn set_last_directory(&mut self, directory: impl Into<PathBuf>) -> Result<()> {
        self.settings.last_directory = Some(directory.into());
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::{GuiSettings, SETTINGS_FILE_NAME, SettingsStore, ThemeMode};

    #[test]
    fn defaults_when_missing() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = SettingsStore::load(dir.path());
        assert_eq!(store.settings(), &GuiSettings::default());
        assert!(!store.settings().welcome_dismissed);
        assert_eq!(store.settings().theme, ThemeMode::System);
        Ok(())
    }

    #[test]
    fn roundtrip_through_disk() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut store = SettingsStore::load(dir.path());
        store.dismiss_welcome()?;
        store.set_theme(ThemeMode::Dark)?;
        store.set_last_directory("/docs")?;
        store.settings_mut().reader_session = Some("{\"version\":1}".to_owned());
        store.save()?;
        assert!(dir.path().join(SETTINGS_FILE_NAME).is_file());

        let reloaded = SettingsStore::load(dir.path());
        assert!(reloaded.settings().welcome_dismissed);
        assert_eq!(reloaded.settings().theme, ThemeMode::Dark);
        assert_eq!(
            reloaded.settings().last_directory,
            Some(std::path::PathBuf::from("/docs"))
        );
        assert_eq!(
            reloaded.settings().reader_session.as_deref(),
            Some("{\"version\":1}")
        );
        Ok(())
    }

    #[test]
    fn corrupted_file_falls_back_to_defaults() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join(SETTINGS_FILE_NAME), b"{ not json")?;
        let store = SettingsStore::load(dir.path());
        assert_eq!(store.settings(), &GuiSettings::default());
        Ok(())
    }

    #[test]
    fn unknown_fields_are_ignored() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join(SETTINGS_FILE_NAME),
            br#"{"welcome_dismissed": true, "future_option": 7}"#,
        )?;
        let store = SettingsStore::load(dir.path());
        assert!(store.settings().welcome_dismissed);
        assert_eq!(store.settings().theme, ThemeMode::System);
        Ok(())
    }

    #[test]
    fn theme_mode_resolution_and_toggle() {
        assert!(ThemeMode::System.is_dark(true));
        assert!(!ThemeMode::System.is_dark(false));
        assert!(!ThemeMode::Light.is_dark(true));
        assert!(ThemeMode::Dark.is_dark(false));
        assert_eq!(ThemeMode::System.toggled(true), ThemeMode::Light);
        assert_eq!(ThemeMode::System.toggled(false), ThemeMode::Dark);
        assert_eq!(ThemeMode::all().len(), 3);
    }
}
