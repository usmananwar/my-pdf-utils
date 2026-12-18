//! Reader file formats and magic-byte detection.
//!
//! Detection trusts content over the file name: a PDF header wins, a ZIP
//! container is an ePub when the extension says so and a comic otherwise,
//! and a RAR container is a comic archive. The extension is only a
//! fallback for files whose header cannot be read, so a mislabelled file
//! is never silently treated as another format.

use std::path::Path;

/// Bytes every ZIP container starts with (local file header).
pub const ZIP_MAGIC: &[u8] = b"PK\x03\x04";
/// Bytes of an empty ZIP archive.
pub const ZIP_EMPTY_MAGIC: &[u8] = b"PK\x05\x06";
/// RAR 4 signature.
pub const RAR4_MAGIC: &[u8] = b"Rar!\x1a\x07\x00";
/// RAR 5 signature.
pub const RAR5_MAGIC: &[u8] = b"Rar!\x1a\x07\x01\x00";
/// PDF header prefix.
pub const PDF_MAGIC: &[u8] = b"%PDF-";

/// A document format the reader understands or recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReaderFormat {
    /// PDF document.
    Pdf,
    /// Reflowable ePub book (EPUB 2 or 3).
    Epub,
    /// Comic archive in ZIP form (CBZ).
    ComicZip,
    /// Comic archive in RAR form (CBR).
    ComicRar,
}

impl ReaderFormat {
    /// Short English label for logs and tests.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Epub => "ePub",
            Self::ComicZip => "CBZ",
            Self::ComicRar => "CBR",
        }
    }

    /// Whether opening this format can succeed in this build.
    ///
    /// CBR is openable through a separate bsdtar/libarchive helper; it is
    /// still detected by content so it is never silently treated as ZIP.
    #[must_use]
    pub const fn is_openable(self) -> bool {
        matches!(
            self,
            Self::Pdf | Self::Epub | Self::ComicZip | Self::ComicRar
        )
    }

    /// Extensions mapped to this format (lowercase, without the dot).
    #[must_use]
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Pdf => &["pdf"],
            Self::Epub => &["epub"],
            Self::ComicZip => &["cbz"],
            Self::ComicRar => &["cbr"],
        }
    }
}

/// Whether the bytes start with a ZIP local-file or empty-archive header.
#[must_use]
pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(ZIP_MAGIC) || bytes.starts_with(ZIP_EMPTY_MAGIC)
}

/// Whether the bytes start with a RAR 4 or RAR 5 signature.
#[must_use]
pub fn is_rar(bytes: &[u8]) -> bool {
    bytes.starts_with(RAR4_MAGIC) || bytes.starts_with(RAR5_MAGIC)
}

/// Whether the bytes start with a PDF header.
#[must_use]
pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(PDF_MAGIC)
}

/// Format from the file extension alone (lowercase comparison).
#[must_use]
pub fn format_from_extension(path: &Path) -> Option<ReaderFormat> {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())?;
    [
        ReaderFormat::Pdf,
        ReaderFormat::Epub,
        ReaderFormat::ComicZip,
        ReaderFormat::ComicRar,
    ]
    .into_iter()
    .find(|format| format.extensions().contains(&extension.as_str()))
}

/// Detect the format from the file name and the first bytes of the file.
///
/// Content wins over the extension. A `.cbr` file that happens to be a ZIP
/// archive is reported as [`ReaderFormat::ComicRar`] so the caller can
/// explain the mismatch instead of silently reading it as CBZ.
#[must_use]
pub fn detect_format(path: &Path, head: &[u8]) -> Option<ReaderFormat> {
    let extension = format_from_extension(path);
    if is_pdf(head) {
        return Some(ReaderFormat::Pdf);
    }
    if is_rar(head) {
        return Some(ReaderFormat::ComicRar);
    }
    if is_zip(head) {
        return match extension {
            Some(ReaderFormat::Epub) => Some(ReaderFormat::Epub),
            Some(ReaderFormat::ComicRar) => Some(ReaderFormat::ComicRar),
            _ => Some(ReaderFormat::ComicZip),
        };
    }
    extension
}

#[cfg(test)]
mod tests {
    use super::{
        RAR4_MAGIC, RAR5_MAGIC, ReaderFormat, ZIP_MAGIC, detect_format, format_from_extension,
        is_rar, is_zip,
    };
    use std::path::Path;

    #[test]
    fn extension_mapping_is_case_insensitive() {
        assert_eq!(
            format_from_extension(Path::new("a.PDF")),
            Some(ReaderFormat::Pdf)
        );
        assert_eq!(
            format_from_extension(Path::new("a.ePub")),
            Some(ReaderFormat::Epub)
        );
        assert_eq!(
            format_from_extension(Path::new("a.cbz")),
            Some(ReaderFormat::ComicZip)
        );
        assert_eq!(
            format_from_extension(Path::new("a.cbr")),
            Some(ReaderFormat::ComicRar)
        );
        assert_eq!(format_from_extension(Path::new("a.txt")), None);
        assert_eq!(format_from_extension(Path::new("noext")), None);
    }

    #[test]
    fn pdf_header_wins_over_extension() {
        assert_eq!(
            detect_format(Path::new("mislabelled.cbz"), b"%PDF-1.7\n"),
            Some(ReaderFormat::Pdf)
        );
    }

    #[test]
    fn zip_content_is_epub_only_with_the_epub_extension() {
        assert_eq!(
            detect_format(Path::new("book.epub"), ZIP_MAGIC),
            Some(ReaderFormat::Epub)
        );
        assert_eq!(
            detect_format(Path::new("comic.cbz"), ZIP_MAGIC),
            Some(ReaderFormat::ComicZip)
        );
        assert_eq!(
            detect_format(Path::new("mystery.zip"), ZIP_MAGIC),
            Some(ReaderFormat::ComicZip)
        );
    }

    #[test]
    fn rar_content_is_recognised_for_both_signatures() {
        assert!(is_rar(RAR4_MAGIC));
        assert!(is_rar(RAR5_MAGIC));
        assert_eq!(
            detect_format(Path::new("comic.cbr"), RAR4_MAGIC),
            Some(ReaderFormat::ComicRar)
        );
        assert!(ReaderFormat::ComicRar.is_openable());
    }

    #[test]
    fn zip_named_cbr_stays_cbr_for_an_honest_message() {
        assert_eq!(
            detect_format(Path::new("renamed.cbr"), ZIP_MAGIC),
            Some(ReaderFormat::ComicRar)
        );
    }

    #[test]
    fn empty_input_falls_back_to_extension() {
        assert!(is_zip(ZIP_MAGIC));
        assert_eq!(
            detect_format(Path::new("doc.pdf"), &[]),
            Some(ReaderFormat::Pdf)
        );
        assert_eq!(detect_format(Path::new("blob.bin"), &[]), None);
    }
}
