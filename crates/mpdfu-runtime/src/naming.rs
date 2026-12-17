//! Deterministic output naming and collision policy.
//!
//! Every operation derives its output path as
//! `<input-stem>-<operation-suffix><extension>` — the same input and
//! operation always produce the same path (deterministic across runs).
//! [`NamingOptions`] relocates the output (`--out-dir`), overrides the
//! base stem for multi-input operations such as merge, and opts in to
//! replacing an existing output; by default an existing target is refused
//! with [`MpdfuError::OutputCollision`].
//!
//! Suffix table (input `report.pdf` unless noted):
//!
//! | Operation | Suffix | Example output |
//! | --- | --- | --- |
//! | merge | `-merge` | `report-merge.pdf` |
//! | split (part *n*) | `-split-001` | `report-split-001.pdf` |
//! | extract (part *n*) | `-extract-001` | `report-extract-001.pdf` |
//! | rotate | `-rotate` | `report-rotate.pdf` |
//! | mix | `-mix` | `report-mix.pdf` |
//! | image2pdf | `-image2pdf` | `photo-image2pdf.pdf` (always `.pdf`) |
//! | convert docx | `-docx` | `report-docx.docx` |
//! | convert xlsx | `-xlsx` | `report-xlsx.xlsx` |
//! | convert pptx | `-pptx` | `report-pptx.pptx` |
//! | convert html | `-html` | `report-html.html` |
//! | convert rtf | `-rtf` | `report-rtf.rtf` |
//! | convert txt | `-txt` | `report-txt.txt` |
//! | convert png | `-png` | `report-png.png` |
//! | convert jpg | `-jpg` | `report-jpg.jpg` |
//! | convert tiff | `-tiff` | `report-tiff.tiff` |
//! | convert pdfa | `-pdfa` | `report-pdfa.pdf` |
//! | ocr | `-ocr` | `report-ocr.pdf` |
//! | compress | `-compress` | `report-compress.pdf` |
//! | redact | `-redact` | `report-redact.pdf` |
//! | encrypt | `-encrypt` | `report-encrypt.pdf` |
//! | decrypt | `-decrypt` | `report-decrypt.pdf` |
//! | permissions | `-permissions` | `report-permissions.pdf` |
//! | sign | `-sign` | `report-sign.pdf` |
//! | flatten | `-flatten` | `report-flatten.pdf` |
//! | watermark | `-watermark` | `report-watermark.pdf` |
//! | header-footer | `-header-footer` | `report-header-footer.pdf` |
//! | page-numbers | `-page-numbers` | `report-page-numbers.pdf` |
//! | insert | `-insert` | `report-insert.pdf` |
//!
//! Part indices are zero-padded to three digits (`{:03}`; values of 1000
//! and above simply grow). Non-convert operations keep the input's file
//! extension; `image2pdf` and `ocr` always produce `.pdf`; convert targets
//! use their target extension.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::{MpdfuError, Result};

/// Conversion targets that choose both the suffix and the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConvertTarget {
    /// Word-compatible document (`.docx`).
    Docx,
    /// Spreadsheet (`.xlsx`).
    Xlsx,
    /// Presentation (`.pptx`).
    Pptx,
    /// HTML page (`.html`).
    Html,
    /// Rich text (`.rtf`).
    Rtf,
    /// Plain text (`.txt`).
    Txt,
    /// PNG image (`.png`).
    Png,
    /// JPEG image (`.jpg`).
    Jpg,
    /// TIFF image (`.tiff`).
    Tiff,
    /// Archival PDF/A (`.pdf`).
    Pdfa,
}

impl ConvertTarget {
    /// Target name without the leading dot (also the operation suffix).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
            Self::Pptx => "pptx",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Txt => "txt",
            Self::Png => "png",
            Self::Jpg => "jpg",
            Self::Tiff => "tiff",
            Self::Pdfa => "pdfa",
        }
    }

    /// Target file extension including the leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Docx => ".docx",
            Self::Xlsx => ".xlsx",
            Self::Pptx => ".pptx",
            Self::Html => ".html",
            Self::Rtf => ".rtf",
            Self::Txt => ".txt",
            Self::Png => ".png",
            Self::Jpg => ".jpg",
            Self::Tiff => ".tiff",
            Self::Pdfa => ".pdf",
        }
    }
}

/// Operations with deterministic output suffixes (see the module docs for
/// the full suffix table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    /// Merge several inputs into one document.
    Merge,
    /// Split into indexed parts (`part` is zero-padded to three digits).
    Split {
        /// One-based part number.
        part: u32,
    },
    /// Extract a range into an indexed series (`part` zero-padded).
    Extract {
        /// Series position, zero-padded to three digits.
        part: u32,
    },
    /// Rotate pages.
    Rotate,
    /// Mix/reorder pages.
    Mix,
    /// Convert an image file to PDF.
    Image2Pdf,
    /// Convert to another document format.
    Convert(ConvertTarget),
    /// Run OCR.
    Ocr,
    /// Compress/reduce size.
    Compress,
    /// Redact content.
    Redact,
    /// Encrypt with a password.
    Encrypt,
    /// Decrypt with a password.
    Decrypt,
    /// Change permissions.
    Permissions,
    /// Sign cryptographically.
    Sign,
    /// Flatten form fields.
    Flatten,
    /// Apply a watermark.
    Watermark,
    /// Edit header and footer.
    HeaderFooter,
    /// Add page numbers.
    PageNumbers,
    /// Insert pages from another document.
    Insert,
}

impl Operation {
    /// Operation suffix appended to the stem, including the zero-padded
    /// part index for [`Operation::Split`] and [`Operation::Extract`].
    #[must_use]
    pub fn suffix(&self) -> String {
        match self {
            Self::Merge => "merge".to_owned(),
            Self::Split { part } => format!("split-{part:03}"),
            Self::Extract { part } => format!("extract-{part:03}"),
            Self::Rotate => "rotate".to_owned(),
            Self::Mix => "mix".to_owned(),
            Self::Image2Pdf => "image2pdf".to_owned(),
            Self::Convert(target) => target.as_str().to_owned(),
            Self::Ocr => "ocr".to_owned(),
            Self::Compress => "compress".to_owned(),
            Self::Redact => "redact".to_owned(),
            Self::Encrypt => "encrypt".to_owned(),
            Self::Decrypt => "decrypt".to_owned(),
            Self::Permissions => "permissions".to_owned(),
            Self::Sign => "sign".to_owned(),
            Self::Flatten => "flatten".to_owned(),
            Self::Watermark => "watermark".to_owned(),
            Self::HeaderFooter => "header-footer".to_owned(),
            Self::PageNumbers => "page-numbers".to_owned(),
            Self::Insert => "insert".to_owned(),
        }
    }

    /// Output extension (including the leading dot) this operation
    /// produces for `input`.
    ///
    /// Convert targets, `image2pdf` and `ocr` choose `.pdf` themselves
    /// (OCR output is always a PDF, even for image inputs); every other
    /// operation keeps the input's extension.
    ///
    /// # Errors
    /// Returns an error when the input has no file extension to reuse.
    pub fn extension(&self, input: &Path) -> Result<String> {
        match self {
            Self::Convert(target) => Ok(target.extension().to_owned()),
            Self::Image2Pdf | Self::Ocr => Ok(".pdf".to_owned()),
            _ => input
                .extension()
                .map(|ext| format!(".{}", ext.to_string_lossy()))
                .ok_or_else(|| {
                    MpdfuError::usage(format!(
                        "input '{}' has no file extension; cannot derive an output name",
                        input.display()
                    ))
                }),
        }
    }
}

fn build_path(stem: &OsStr, extension: &str, suffix: &str, dir: &Path) -> PathBuf {
    let mut name = stem.to_os_string();
    name.push("-");
    name.push(suffix);
    name.push(extension);
    dir.join(name)
}

fn derive(
    input: &Path,
    operation: Operation,
    base_stem: Option<&str>,
    out_dir: Option<&Path>,
) -> Result<PathBuf> {
    let owned;
    let stem: &OsStr = match base_stem {
        Some("") => {
            return Err(MpdfuError::usage("output stem must not be empty"));
        }
        Some(stem) => {
            owned = OsString::from(stem);
            &owned
        }
        None => input.file_stem().ok_or_else(|| {
            MpdfuError::usage(format!(
                "input '{}' has no file name to derive an output from",
                input.display()
            ))
        })?,
    };
    let extension = operation.extension(input)?;
    let suffix = operation.suffix();
    let dir = out_dir
        .or_else(|| input.parent())
        .unwrap_or_else(|| Path::new(""));
    Ok(build_path(stem, &extension, &suffix, dir))
}

/// Deterministic output path `<input-stem>-<suffix><ext>`, placed next to
/// `input` or inside `out_dir`.
///
/// Pure derivation: no filesystem access, no collision check (use
/// [`plan`] for both).
///
/// # Errors
/// Returns an error when the input has no file name or no extension to
/// derive from.
pub fn output_path(input: &Path, operation: &Operation, out_dir: Option<&Path>) -> Result<PathBuf> {
    derive(input, *operation, None, out_dir)
}

/// Deterministic output path from an explicit base stem and extension
/// (for multi-input operations such as merge where no single input names
/// the result). With no `out_dir` the path is relative to the current
/// directory.
///
/// # Errors
/// Returns an error when `base_stem` or `extension` is empty.
pub fn output_path_with_base(
    base_stem: &str,
    extension: &str,
    operation: &Operation,
    out_dir: Option<&Path>,
) -> Result<PathBuf> {
    if base_stem.is_empty() {
        return Err(MpdfuError::usage("output stem must not be empty"));
    }
    let extension = extension.trim_start_matches('.');
    if extension.is_empty() {
        return Err(MpdfuError::usage("output extension must not be empty"));
    }
    let suffix = operation.suffix();
    let dir = out_dir.unwrap_or_else(|| Path::new(""));
    Ok(build_path(
        OsStr::new(base_stem),
        &format!(".{extension}"),
        &suffix,
        dir,
    ))
}

/// Enforce the collision policy for `path`: without `overwrite`, an
/// existing target fails with [`MpdfuError::OutputCollision`].
///
/// Returns the path unchanged when it is safe to write.
///
/// # Errors
/// - [`MpdfuError::OutputCollision`] when the target exists and
///   `overwrite` is `false`.
/// - [`MpdfuError::Io`] when existence cannot be determined.
pub fn ensure_writable(path: &Path, overwrite: bool) -> Result<PathBuf> {
    if !overwrite {
        match path.try_exists() {
            Ok(true) => return Err(MpdfuError::output_collision(path)),
            Ok(false) => {}
            Err(err) => return Err(MpdfuError::Io(err)),
        }
    }
    Ok(path.to_path_buf())
}

/// Options controlling [`plan`].
#[derive(Debug, Clone, Default)]
pub struct NamingOptions {
    /// Relocate the output into this directory (the `--out-dir` helper).
    pub out_dir: Option<PathBuf>,
    /// Explicit base stem replacing the input's stem (merge and other
    /// multi-input operations).
    pub base_stem: Option<String>,
    /// Allow replacing an existing output file.
    pub overwrite: bool,
}

impl NamingOptions {
    /// Default options: beside the input, input's stem, no overwrite.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Relocate the output into `dir`.
    #[must_use]
    pub fn out_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.out_dir = Some(dir.into());
        self
    }

    /// Use an explicit base stem instead of the input's stem.
    #[must_use]
    pub fn base_stem(mut self, stem: impl Into<String>) -> Self {
        self.base_stem = Some(stem.into());
        self
    }

    /// Allow replacing an existing output file.
    #[must_use]
    pub fn overwrite(mut self) -> Self {
        self.overwrite = true;
        self
    }
}

/// Plan the deterministic output for `input` and `operation`, then apply
/// the collision policy.
///
/// This is the frontends' one-stop helper: derivation (honouring
/// [`NamingOptions::out_dir`] and [`NamingOptions::base_stem`]) followed
/// by [`ensure_writable`].
///
/// # Errors
/// - [`MpdfuError::OutputCollision`] when the output exists and
///   `options.overwrite` is `false`.
/// - [`MpdfuError::InvalidInput`] when the input cannot name an output.
pub fn plan(input: &Path, operation: &Operation, options: &NamingOptions) -> Result<PathBuf> {
    let path = derive(
        input,
        *operation,
        options.base_stem.as_deref(),
        options.out_dir.as_deref(),
    )?;
    ensure_writable(&path, options.overwrite)
}

#[cfg(test)]
mod tests {
    use super::{
        ConvertTarget, NamingOptions, Operation, ensure_writable, output_path,
        output_path_with_base, plan,
    };
    use std::path::{Path, PathBuf};

    fn all_operations() -> Vec<(Operation, &'static str)> {
        vec![
            (Operation::Merge, "merge"),
            (Operation::Split { part: 1 }, "split-001"),
            (Operation::Extract { part: 1 }, "extract-001"),
            (Operation::Rotate, "rotate"),
            (Operation::Mix, "mix"),
            (Operation::Image2Pdf, "image2pdf"),
            (Operation::Convert(ConvertTarget::Docx), "docx"),
            (Operation::Convert(ConvertTarget::Xlsx), "xlsx"),
            (Operation::Convert(ConvertTarget::Pptx), "pptx"),
            (Operation::Convert(ConvertTarget::Html), "html"),
            (Operation::Convert(ConvertTarget::Rtf), "rtf"),
            (Operation::Convert(ConvertTarget::Txt), "txt"),
            (Operation::Convert(ConvertTarget::Png), "png"),
            (Operation::Convert(ConvertTarget::Jpg), "jpg"),
            (Operation::Convert(ConvertTarget::Tiff), "tiff"),
            (Operation::Convert(ConvertTarget::Pdfa), "pdfa"),
            (Operation::Ocr, "ocr"),
            (Operation::Compress, "compress"),
            (Operation::Redact, "redact"),
            (Operation::Encrypt, "encrypt"),
            (Operation::Decrypt, "decrypt"),
            (Operation::Permissions, "permissions"),
            (Operation::Sign, "sign"),
            (Operation::Flatten, "flatten"),
            (Operation::Watermark, "watermark"),
            (Operation::HeaderFooter, "header-footer"),
            (Operation::PageNumbers, "page-numbers"),
            (Operation::Insert, "insert"),
        ]
    }

    #[test]
    fn every_operation_has_its_documented_suffix() {
        for (operation, expected) in all_operations() {
            assert_eq!(operation.suffix(), expected, "operation {operation:?}");
        }
        assert_eq!(all_operations().len(), 28, "table must cover all variants");
    }

    #[test]
    fn part_indices_are_zero_padded_to_three_digits() {
        assert_eq!(Operation::Split { part: 1 }.suffix(), "split-001");
        assert_eq!(Operation::Split { part: 42 }.suffix(), "split-042");
        assert_eq!(Operation::Split { part: 999 }.suffix(), "split-999");
        assert_eq!(Operation::Split { part: 1000 }.suffix(), "split-1000");
        assert_eq!(Operation::Extract { part: 7 }.suffix(), "extract-007");
        assert_eq!(Operation::Extract { part: 0 }.suffix(), "extract-000");
    }

    #[test]
    fn output_path_uses_stem_suffix_and_extension()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let input = Path::new("/in/report.pdf");
        assert_eq!(
            output_path(input, &Operation::Rotate, None)?,
            PathBuf::from("/in/report-rotate.pdf")
        );
        assert_eq!(
            output_path(input, &Operation::Split { part: 3 }, None)?,
            PathBuf::from("/in/report-split-003.pdf")
        );
        assert_eq!(
            output_path(input, &Operation::Convert(ConvertTarget::Docx), None)?,
            PathBuf::from("/in/report-docx.docx")
        );
        assert_eq!(
            output_path(input, &Operation::Convert(ConvertTarget::Pdfa), None)?,
            PathBuf::from("/in/report-pdfa.pdf")
        );
        assert_eq!(
            output_path(Path::new("/in/photo.jpg"), &Operation::Image2Pdf, None)?,
            PathBuf::from("/in/photo-image2pdf.pdf")
        );
        Ok(())
    }

    #[test]
    fn ocr_output_is_always_a_pdf_for_image_inputs()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        for (input, expected) in [
            ("/in/photo.png", "/in/photo-ocr.pdf"),
            ("/in/scan.jpg", "/in/scan-ocr.pdf"),
            ("/in/page.tiff", "/in/page-ocr.pdf"),
            ("/in/doc.pdf", "/in/doc-ocr.pdf"),
        ] {
            assert_eq!(
                output_path(Path::new(input), &Operation::Ocr, None)?,
                PathBuf::from(expected),
                "OCR of {input} must be named {expected}"
            );
        }
        Ok(())
    }

    #[test]
    fn out_dir_relocates_the_output() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let input = Path::new("/in/report.pdf");
        let moved = output_path(input, &Operation::Compress, Some(Path::new("/out")))?;
        assert_eq!(moved, PathBuf::from("/out/report-compress.pdf"));
        // The name itself is unchanged by relocation.
        let beside = output_path(input, &Operation::Compress, None)?;
        assert_eq!(moved.file_name(), beside.file_name());
        Ok(())
    }

    #[test]
    fn base_stem_overrides_the_input_stem() -> std::result::Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            output_path_with_base("final", ".pdf", &Operation::Merge, None)?,
            PathBuf::from("final-merge.pdf")
        );
        // Extension with or without the leading dot normalises the same.
        assert_eq!(
            output_path_with_base("final", "pdf", &Operation::Merge, None)?,
            PathBuf::from("final-merge.pdf")
        );
        assert_eq!(
            output_path_with_base(
                "part-set",
                ".pdf",
                &Operation::Split { part: 12 },
                Some(Path::new("/out"))
            )?,
            PathBuf::from("/out/part-set-split-012.pdf")
        );
        Ok(())
    }

    #[test]
    fn invalid_base_inputs_are_usage_errors() {
        for result in [
            output_path_with_base("", ".pdf", &Operation::Merge, None),
            output_path_with_base("x", "", &Operation::Merge, None),
            output_path(Path::new("README"), &Operation::Rotate, None),
            output_path(Path::new("/"), &Operation::Rotate, None),
        ] {
            assert!(result.is_err(), "expected an error");
            if let Err(err) = result {
                assert_eq!(err.exit_code(), 2, "usage errors map to exit 2");
            }
        }
    }

    #[test]
    fn collisions_are_refused_unless_overwrite_is_set()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("report.pdf");
        std::fs::write(&input, b"%PDF")?;
        let existing = dir.path().join("report-rotate.pdf");
        std::fs::write(&existing, b"old output")?;

        let options = NamingOptions::new();
        let refused = plan(&input, &Operation::Rotate, &options);
        assert!(refused.is_err(), "existing output must be refused");
        if let Err(err) = refused {
            assert_eq!(err.exit_code(), 6, "collision maps to exit 6");
            assert!(err.to_string().contains("report-rotate.pdf"));
            assert!(err.to_string().contains("Next:"));
        }
        // The existing output is untouched.
        assert_eq!(std::fs::read(&existing)?, b"old output");

        let allowed = plan(&input, &Operation::Rotate, &options.clone().overwrite())?;
        assert_eq!(allowed, existing);

        // ensure_writable agrees with plan.
        assert!(ensure_writable(&existing, false).is_err());
        assert_eq!(ensure_writable(&existing, true)?, existing);
        Ok(())
    }

    #[test]
    fn naming_is_deterministic_across_repeats()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let input = Path::new("/in/report.pdf");
        let first = output_path(input, &Operation::Watermark, None)?;
        for _ in 0..5 {
            let again = output_path(input, &Operation::Watermark, None)?;
            assert_eq!(again, first, "same input must always derive same path");
        }
        Ok(())
    }

    #[test]
    fn plan_applies_out_dir_and_base_stem() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("report.pdf");
        std::fs::write(&input, b"%PDF")?;
        let out = dir.path().join("outputs");

        let options = NamingOptions::new().out_dir(&out).base_stem("quarterly");
        let planned = plan(&input, &Operation::Merge, &options)?;
        assert_eq!(
            planned,
            out.join("quarterly-merge.pdf"),
            "relocated with explicit stem"
        );
        Ok(())
    }

    #[test]
    fn convert_targets_choose_their_extension() {
        let input = Path::new("/in/report.pdf");
        assert_eq!(
            Operation::Convert(ConvertTarget::Jpg)
                .extension(input)
                .unwrap_or_default(),
            ".jpg"
        );
        assert_eq!(
            Operation::Image2Pdf
                .extension(Path::new("/in/photo.png"))
                .unwrap_or_default(),
            ".pdf"
        );
        assert_eq!(
            Operation::Rotate.extension(input).unwrap_or_default(),
            ".pdf"
        );
        assert!(Operation::Rotate.extension(Path::new("noext")).is_err());
    }
}
