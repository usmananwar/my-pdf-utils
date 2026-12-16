//! Supported file types and deterministic open-order planning.
//!
//! Files arrive from the picker, drag-and-drop, the command line, or recent
//! history. [`plan_open`] turns such a list into a deterministic plan: the
//! caller's order is preserved, duplicates keep their first position,
//! unsupported entries and missing files are reported separately, and a
//! `.csv` path list is expanded in place by [`expand_file_lists`].
//!
//! No UI strings live here; the shell renders the plan through the string
//! bundle.

use std::fs;
use std::path::{Path, PathBuf};

use mpdfu_runtime::{MpdfuError, Result};

/// Extension of PDF documents.
pub const PDF_EXTENSION: &str = "pdf";
/// Extension of comma-separated path lists.
pub const CSV_EXTENSION: &str = "csv";

/// Extensions the shell knows how to open, in picker order.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[PDF_EXTENSION, CSV_EXTENSION];

/// Lowercase extension of `path`, if it has one.
#[must_use]
pub fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
}

/// Whether the shell recognises `path` as openable.
#[must_use]
pub fn is_supported(path: &Path) -> bool {
    extension_of(path).is_some_and(|extension| SUPPORTED_EXTENSIONS.contains(&extension.as_str()))
}

/// Whether `path` is a path list that expands into several documents.
#[must_use]
pub fn is_file_list(path: &Path) -> bool {
    extension_of(path).as_deref() == Some(CSV_EXTENSION)
}

/// Deterministic classification of a requested file list.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OpenPlan {
    /// Files to open, in first-seen order.
    pub open: Vec<PathBuf>,
    /// Files that already have a tab, in first-seen order.
    pub already_open: Vec<PathBuf>,
    /// Files whose extension the shell does not support.
    pub unsupported: Vec<PathBuf>,
    /// Files that do not exist.
    pub missing: Vec<PathBuf>,
}

impl OpenPlan {
    /// Whether the plan opens nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }
}

/// Classify `paths` for opening.
///
/// `already_open` and `exists` are injected so the plan is pure and testable;
/// production passes the tab set and the filesystem.
#[must_use]
pub fn plan_open(
    paths: &[PathBuf],
    already_open: impl Fn(&Path) -> bool,
    exists: impl Fn(&Path) -> bool,
) -> OpenPlan {
    let mut plan = OpenPlan::default();
    let mut seen: Vec<&Path> = Vec::new();
    for path in paths {
        if seen.contains(&path.as_path()) {
            continue;
        }
        seen.push(path);
        if !exists(path) {
            plan.missing.push(path.clone());
        } else if !is_supported(path) {
            plan.unsupported.push(path.clone());
        } else if already_open(path) {
            plan.already_open.push(path.clone());
        } else {
            plan.open.push(path.clone());
        }
    }
    plan
}

/// A path list that could not be read.
#[derive(Debug)]
pub struct FileListError {
    /// The list file.
    pub path: PathBuf,
    /// Why it failed.
    pub error: MpdfuError,
}

/// Expand `.csv` path lists in `paths`, in place.
///
/// Each list contributes its entries at the list's position, in file order.
/// Non-list paths pass through unchanged. Empty lines and lines starting
/// with `#` are skipped; a single leading column is used, so a list may be a
/// plain one-path-per-line file or a CSV whose first column is the path.
/// Relative entries resolve against the list file's directory.
///
/// # Errors
/// Read failures are returned per list instead of aborting the whole drop;
/// the successfully expanded paths are still returned.
#[must_use]
pub fn expand_file_lists(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<FileListError>) {
    let mut expanded = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        if is_file_list(path) {
            match read_path_list(path) {
                Ok(entries) => expanded.extend(entries),
                Err(error) => errors.push(FileListError {
                    path: path.clone(),
                    error,
                }),
            }
        } else {
            expanded.push(path.clone());
        }
    }
    (expanded, errors)
}

/// Read one `.csv` path list.
///
/// # Errors
/// Returns an error when the file cannot be read or is not valid UTF-8.
pub fn read_path_list(list_path: &Path) -> Result<Vec<PathBuf>> {
    let text =
        fs::read_to_string(list_path).map_err(|error| MpdfuError::input_io(list_path, &error))?;
    let base = list_path.parent().unwrap_or_else(|| Path::new(""));
    let mut paths = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let first = line.split(',').next().unwrap_or(line).trim();
        let first = first.trim_matches('"').trim();
        if first.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(first);
        paths.push(if candidate.is_absolute() {
            candidate
        } else {
            base.join(candidate)
        });
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::{
        SUPPORTED_EXTENSIONS, expand_file_lists, extension_of, is_file_list, is_supported,
        plan_open, read_path_list,
    };
    use std::fs;
    use std::path::{Path, PathBuf};

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn extensions_are_classified_case_insensitively() {
        assert!(is_supported(Path::new("/docs/a.pdf")));
        assert!(is_supported(Path::new("/docs/A.PDF")));
        assert!(is_supported(Path::new("/docs/list.CSV")));
        assert!(!is_supported(Path::new("/docs/a.txt")));
        assert!(!is_supported(Path::new("/docs/noext")));
        assert_eq!(extension_of(Path::new("a.PdF")), Some("pdf".to_owned()));
        assert_eq!(extension_of(Path::new("a")), None);
        assert_eq!(SUPPORTED_EXTENSIONS.len(), 2);
        assert!(is_file_list(Path::new("list.csv")));
        assert!(!is_file_list(Path::new("doc.pdf")));
    }

    #[test]
    fn plan_preserves_order_and_dedupes() {
        let requested = paths(&["/docs/z.pdf", "/docs/a.pdf", "/docs/z.pdf", "/docs/m.pdf"]);
        let plan = plan_open(&requested, |_| false, |_| true);
        assert_eq!(
            plan.open,
            paths(&["/docs/z.pdf", "/docs/a.pdf", "/docs/m.pdf"])
        );
        assert!(plan.already_open.is_empty());
        assert!(plan.missing.is_empty());
        assert!(plan.unsupported.is_empty());
        assert!(!plan.is_empty());
    }

    #[test]
    fn plan_separates_unsupported_missing_and_open() {
        let requested = paths(&[
            "/docs/ok.pdf",
            "/docs/bad.txt",
            "/docs/gone.pdf",
            "/docs/open.pdf",
            "/docs/ok.pdf",
        ]);
        let plan = plan_open(
            &requested,
            |path| path == Path::new("/docs/open.pdf"),
            |path| path != Path::new("/docs/gone.pdf"),
        );
        assert_eq!(plan.open, paths(&["/docs/ok.pdf"]));
        assert_eq!(plan.unsupported, paths(&["/docs/bad.txt"]));
        assert_eq!(plan.missing, paths(&["/docs/gone.pdf"]));
        assert_eq!(plan.already_open, paths(&["/docs/open.pdf"]));
    }

    #[test]
    fn path_lists_expand_in_place_and_in_order()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let list = dir.path().join("list.csv");
        fs::write(
            &list,
            "# comment\n\nfirst.pdf,\"ignored, second column\"\n../outside.pdf\n",
        )?;
        let direct = dir.path().join("direct.pdf");
        let requested = vec![direct.clone(), list.clone()];
        let (expanded, errors) = expand_file_lists(&requested);
        assert!(errors.is_empty());
        assert_eq!(
            expanded,
            vec![
                direct,
                dir.path().join("first.pdf"),
                dir.path().join("../outside.pdf"),
            ]
        );
        Ok(())
    }

    #[test]
    fn missing_list_reports_an_error_but_keeps_other_paths()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let direct = dir.path().join("direct.pdf");
        let missing = dir.path().join("missing.csv");
        let (expanded, errors) = expand_file_lists(&[direct.clone(), missing.clone()]);
        assert_eq!(expanded, vec![direct]);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, missing);
        assert_eq!(errors[0].error.exit_code(), 3);
        Ok(())
    }

    #[test]
    fn path_list_parsing_handles_quotes_and_absolute_paths()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let list = dir.path().join("list.csv");
        let absolute = if cfg!(windows) {
            "C:\\docs\\abs.pdf"
        } else {
            "/docs/abs.pdf"
        };
        fs::write(&list, format!(" \"quoted.pdf\" \n{absolute}\n"))?;
        let entries = read_path_list(&list)?;
        assert_eq!(
            entries,
            vec![dir.path().join("quoted.pdf"), PathBuf::from(absolute)]
        );
        Ok(())
    }
}
