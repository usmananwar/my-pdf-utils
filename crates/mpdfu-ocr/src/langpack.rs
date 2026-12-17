//! Offline, per-user language-pack management.
//!
//! Packs are ordinary `*.traineddata` files copied from a user-supplied local
//! directory into `<config-dir>/tessdata`. Nothing is downloaded: this module
//! has no network client and never invokes the helper for installation. Every
//! file is validated (name, minimum size, and the Tesseracttraineddata
//! header) before it is copied atomically.

use std::path::{Path, PathBuf};

use mpdfu_runtime::atomic_io::{WriteOptions, write_atomic_with};
use mpdfu_runtime::config::AppDirs;
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

/// Directory name of the local language-pack store under the config dir.
pub const TESSDATA_DIR_NAME: &str = "tessdata";
/// File extension of a Tesseract language model.
pub const TRAINEDDATA_EXTENSION: &str = "traineddata";
/// Magic header of a traineddata file (little-endian 24).
const TRAINEDDATA_MAGIC: [u8; 4] = [0x18, 0x00, 0x00, 0x00];
/// Smallest plausible traineddata file.
const MIN_TRAINEDDATA_BYTES: usize = 1024;

/// One installed language pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LangpackInfo {
    /// Language code (file stem).
    pub code: String,
    /// Absolute or relative path of the file.
    pub path: PathBuf,
    /// File size in bytes.
    pub bytes: u64,
    /// SHA-256 of the file, lowercase hex.
    pub sha256: String,
}

/// Summary of an install operation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LangpackInstall {
    /// Packs copied or replaced.
    pub installed: Vec<String>,
    /// Packs skipped because their code was not selected.
    pub skipped: Vec<String>,
}

/// Per-user language-pack store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LangpackStore {
    dir: PathBuf,
}

impl LangpackStore {
    /// Build a store for `config_dir`, or the environment config dir when
    /// `None`. Tests pass an explicit temporary directory.
    #[must_use]
    pub fn new(config_dir: Option<&Path>) -> Self {
        let base = match config_dir {
            Some(dir) => dir.to_path_buf(),
            None => AppDirs::from_env().config_dir().to_path_buf(),
        };
        Self {
            dir: base.join(TESSDATA_DIR_NAME),
        }
    }

    /// Directory holding the packs.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Install local packs from `source`.
    ///
    /// When `languages` is empty every valid `*.traineddata` file in `source`
    /// is installed. Invalid files are rejected before any write, so a bad
    /// source directory cannot leave a partially installed pack.
    ///
    /// # Errors
    /// Usage error for a missing source or invalid pack; I/O error for a
    /// failed copy.
    pub fn install(&self, source: &Path, languages: &[String]) -> Result<LangpackInstall> {
        if !source.is_dir() {
            return Err(MpdfuError::usage(format!(
                "language-pack source '{}' is not a local directory",
                source.display()
            )));
        }
        let entries =
            std::fs::read_dir(source).map_err(|err| MpdfuError::input_io(source, &err))?;
        let mut selected: Vec<(PathBuf, String)> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|err| MpdfuError::input_io(source, &err))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(code) = name.strip_suffix(".traineddata").map(str::to_owned) else {
                continue;
            };
            validate_code(&code)?;
            if !languages.is_empty() && !languages.iter().any(|item| item == &code) {
                skipped.push(code);
                continue;
            }
            let bytes = std::fs::read(&path).map_err(|err| MpdfuError::input_io(&path, &err))?;
            validate_traineddata(&bytes, &path)?;
            selected.push((path, code));
        }
        if languages.is_empty() && selected.is_empty() {
            return Err(MpdfuError::usage(format!(
                "no valid *.traineddata packs were found in '{}'",
                source.display()
            )));
        }
        std::fs::create_dir_all(&self.dir)?;
        let mut installed = Vec::new();
        for (path, code) in selected {
            let bytes = std::fs::read(&path).map_err(|err| MpdfuError::input_io(&path, &err))?;
            let target = self.dir.join(format!("{code}.{TRAINEDDATA_EXTENSION}"));
            write_atomic_with(&target, &bytes, &WriteOptions::default().overwrite())?;
            installed.push(code);
        }
        for code in languages {
            if !installed.contains(code)
                && !self
                    .dir
                    .join(format!("{code}.{TRAINEDDATA_EXTENSION}"))
                    .is_file()
            {
                skipped.push(code.clone());
            }
        }
        installed.sort_unstable();
        skipped.sort_unstable();
        Ok(LangpackInstall { installed, skipped })
    }

    /// List installed packs, sorted by code, with checksums.
    ///
    /// # Errors
    /// I/O error when the store exists but cannot be read.
    pub fn list(&self) -> Result<Vec<LangpackInfo>> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(err) => return Err(MpdfuError::Io(err)),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(code) = name.strip_suffix(".traineddata") else {
                continue;
            };
            let bytes = std::fs::read(&path)?;
            if validate_traineddata(&bytes, &path).is_err() {
                continue;
            }
            out.push(LangpackInfo {
                code: code.to_owned(),
                sha256: crate::helper::sha256_file(&path)?,
                bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                path,
            });
        }
        out.sort_by(|a, b| a.code.cmp(&b.code));
        Ok(out)
    }

    /// Remove the named packs. Removing a pack that is not installed is a
    /// no-op. Returns the number of files removed.
    ///
    /// # Errors
    /// Usage error for an invalid language code; I/O error for a failed
    /// removal.
    pub fn remove(&self, codes: &[String]) -> Result<usize> {
        let mut removed = 0usize;
        for code in codes {
            validate_code(code)?;
            let path = self.dir.join(format!("{code}.{TRAINEDDATA_EXTENSION}"));
            match std::fs::remove_file(&path) {
                Ok(()) => removed = removed.saturating_add(1),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(MpdfuError::Io(err)),
            }
        }
        Ok(removed)
    }
}

fn validate_code(code: &str) -> Result<()> {
    let valid = !code.is_empty()
        && code.len() <= 32
        && code
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if valid {
        Ok(())
    } else {
        Err(MpdfuError::usage(format!(
            "invalid language-pack code '{code}': use up to 32 letters, digits, '-' or '_'"
        )))
    }
}

/// Validate a `.traineddata` file without executing it.
///
/// # Errors
/// Usage error when the file is too small or has the wrong header.
pub fn validate_traineddata(bytes: &[u8], path: &Path) -> Result<()> {
    if bytes.len() < MIN_TRAINEDDATA_BYTES || bytes.get(..4) != Some(TRAINEDDATA_MAGIC.as_slice()) {
        return Err(MpdfuError::usage(format!(
            "'{}' is not a valid traineddata language pack (bad header or too small)",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{TRAINEDDATA_MAGIC, validate_traineddata};

    #[test]
    fn traineddata_validation_checks_header_and_size() {
        let path = std::path::Path::new("sample.traineddata");
        let mut bytes = vec![0_u8; 2048];
        bytes[..4].copy_from_slice(&TRAINEDDATA_MAGIC);
        assert!(validate_traineddata(&bytes, path).is_ok());
        assert!(validate_traineddata(&bytes[..10], path).is_err());
        let mut bad = bytes.clone();
        bad[0] = 0xff;
        assert!(validate_traineddata(&bad, path).is_err());
    }
}
