//! Comic archive reader for CBZ (ZIP) and CBR (RAR) files.
//!
//! Pages are image entries in natural file-name order (`page2` before
//! `page10`). Images are decoded by the GUI; this crate only reads the bytes
//! on demand, so a large comic does not load into memory at once.
//!
//! CBZ stays a self-contained ZIP reader. CBR is read through a separate
//! bsdtar/libarchive executable (BSD-2-Clause) that lists entries and writes
//! one image page at a time to stdout: no archive entry is ever extracted to
//! the filesystem, so path traversal and link entries cannot affect the
//! product. A naming mismatch (`.cbr` containing ZIP, `.cbz` containing RAR)
//! is reported instead of silently changing formats.

use std::cmp::Ordering;
use std::path::Path;

use mpdfu_runtime::{MpdfuError, Result};

use crate::archive::{Archive, protected_archive_message, unsupported};
use crate::cbr::{CbrArchive, discover_helper};
use crate::format::{ReaderFormat, detect_format, is_rar, is_zip};

/// Image extensions the comic reader exposes (decodable by the GUI).
pub const COMIC_IMAGE_EXTENSIONS: &[&str] =
    &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff"];
/// Largest number of comic pages considered.
pub const MAX_COMIC_PAGES: usize = 5000;

/// Whether a file name looks like a comic page image.
#[must_use]
pub fn is_comic_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let extension = lower.rsplit_once('.').map(|(_, extension)| extension);
    extension.is_some_and(|extension| COMIC_IMAGE_EXTENSIONS.contains(&extension))
}

/// Natural ordering: digit runs compare by value, everything else
/// case-insensitively.
#[must_use]
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    let mut i = 0;
    let mut j = 0;
    while i < left_bytes.len() && j < right_bytes.len() {
        let left_digit = left_bytes[i].is_ascii_digit();
        let right_digit = right_bytes[j].is_ascii_digit();
        if left_digit && right_digit {
            let left_start = i;
            while i < left_bytes.len() && left_bytes[i].is_ascii_digit() {
                i += 1;
            }
            let right_start = j;
            while j < right_bytes.len() && right_bytes[j].is_ascii_digit() {
                j += 1;
            }
            let left_run = &left[left_start..i];
            let right_run = &right[right_start..j];
            let left_trimmed = left_run.trim_start_matches('0');
            let right_trimmed = right_run.trim_start_matches('0');
            let by_length = left_trimmed.len().cmp(&right_trimmed.len());
            if by_length != Ordering::Equal {
                return by_length;
            }
            let by_value = left_trimmed.cmp(right_trimmed);
            if by_value != Ordering::Equal {
                return by_value;
            }
        } else {
            let left_char = left[i..].chars().next().unwrap_or('\u{0}');
            let right_char = right[j..].chars().next().unwrap_or('\u{0}');
            let by_char = left_char.to_lowercase().cmp(right_char.to_lowercase());
            if by_char != Ordering::Equal {
                return by_char;
            }
            i += left_char.len_utf8();
            j += right_char.len_utf8();
        }
    }
    (left_bytes.len() - i).cmp(&(right_bytes.len() - j))
}

/// How the comic's image pages are stored.
#[derive(Debug)]
enum ComicSource {
    /// CBZ: a bounded, in-memory ZIP archive.
    Zip(Archive),
    /// CBR: a RAR archive read on demand through the local helper.
    Rar(CbrArchive),
}

impl ComicSource {
    fn format(&self) -> ReaderFormat {
        match self {
            Self::Zip(_) => ReaderFormat::ComicZip,
            Self::Rar(_) => ReaderFormat::ComicRar,
        }
    }

    fn page_bytes(&mut self, index: usize, name: Option<&str>) -> Result<Vec<u8>> {
        match self {
            Self::Rar(archive) => archive.page_bytes(index),
            Self::Zip(archive) => {
                let Some(name) = name else {
                    return Err(MpdfuError::usage("comic page name is missing"));
                };
                archive.read(name)
            }
        }
    }
}

/// An opened comic archive (CBZ or CBR).
pub struct ComicReader {
    source: ComicSource,
    pages: Vec<String>,
    title: String,
}

impl std::fmt::Debug for ComicReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComicReader")
            .field("format", &self.source.format())
            .field("source", &self.source)
            .field("pages", &self.pages.len())
            .field("title", &self.title)
            .finish()
    }
}

impl ComicReader {
    /// Open a comic file by content. ZIP content opens as CBZ; RAR content
    /// opens as CBR through the local helper.
    ///
    /// # Errors
    /// Missing/unreadable input (exit 3); protected archive or unsupported
    /// RAR content (exit 5).
    pub fn open(path: &Path) -> Result<Self> {
        // Only the leading bytes are needed for detection: RAR stays on disk
        // and is read by the helper, one page at a time.
        let mut file = std::fs::File::open(path).map_err(|err| MpdfuError::input_io(path, &err))?;
        let mut head = [0_u8; 16];
        let mut read = 0_usize;
        while read < head.len() {
            match std::io::Read::read(&mut file, &mut head[read..]) {
                Ok(0) => break,
                Ok(count) => read += count,
                Err(err) => return Err(MpdfuError::input_io(path, &err)),
            }
        }
        let head = &head[..read];
        let title = path.file_stem().map_or_else(
            || "Comic".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        match detect_format(path, head) {
            Some(ReaderFormat::ComicRar) => {
                if is_zip(head) {
                    return Err(unsupported(
                        "this file has a .cbr extension but contains a ZIP archive; rename it to .cbz to open it. It is not read as CBR.",
                    ));
                }
                if !is_rar(head) {
                    return Err(unsupported(
                        "this file has a .cbr extension but no RAR signature; it is not a readable comic archive",
                    ));
                }
                if format_from_extension_is_cbz(path) {
                    return Err(unsupported(
                        "this file has a .cbz extension but contains a RAR archive; rename it to .cbr to open it. It is not read as CBZ.",
                    ));
                }
                let helper = discover_helper()?;
                let archive = CbrArchive::open(path, Box::new(helper))?;
                let pages = archive.pages().to_vec();
                Ok(Self {
                    source: ComicSource::Rar(archive),
                    pages,
                    title,
                })
            }
            Some(ReaderFormat::ComicZip) => {
                let bytes = std::fs::read(path).map_err(|err| MpdfuError::input_io(path, &err))?;
                Self::from_bytes(bytes, &title, path)
            }
            _ => Err(unsupported("this file is not a comic archive")),
        }
    }

    /// Open a comic from memory (ZIP content only). CBR needs a file path so
    /// the separate helper can read the archive without copying it.
    ///
    /// # Errors
    /// Protected archive, unsupported RAR content, or invalid ZIP.
    pub fn from_bytes(bytes: Vec<u8>, title: &str, path: &Path) -> Result<Self> {
        let head = bytes.get(..16).unwrap_or(&bytes);
        match detect_format(path, head) {
            Some(ReaderFormat::ComicZip) => {}
            Some(ReaderFormat::ComicRar) => {
                if is_zip(head) {
                    return Err(unsupported(
                        "this file has a .cbr extension but contains a ZIP archive; rename it to .cbz to open it. It is not read as CBR.",
                    ));
                }
                if format_from_extension_is_cbz(path) {
                    return Err(unsupported(
                        "this file has a .cbz extension but contains a RAR archive; rename it to .cbr to open it. It is not read as CBZ.",
                    ));
                }
                return Err(unsupported(
                    "CBR archives must be opened from a file path so the local archive helper can read them without copying",
                ));
            }
            _ => {
                return Err(unsupported(
                    "this file is not a comic archive (expected a CBZ/ZIP or CBR/RAR archive)",
                ));
            }
        }
        let archive = Archive::open(bytes)?;
        if let Some(encrypted) = archive.encrypted_entries().first() {
            return Err(unsupported(format!(
                "{} (encrypted entry: {encrypted})",
                protected_archive_message()
            )));
        }
        let mut names: Vec<String> = archive
            .names()
            .into_iter()
            .filter(|name| is_comic_image(name))
            .collect();
        names.sort_by(|left, right| natural_cmp(left, right));
        if names.len() > MAX_COMIC_PAGES {
            names.truncate(MAX_COMIC_PAGES);
        }
        if names.is_empty() {
            return Err(unsupported(
                "this comic archive contains no page images (PNG, JPEG, GIF, WebP, BMP, or TIFF)",
            ));
        }
        Ok(Self {
            source: ComicSource::Zip(archive),
            pages: names,
            title: title.to_owned(),
        })
    }

    /// Comic archive format.
    #[must_use]
    pub fn format(&self) -> ReaderFormat {
        self.source.format()
    }

    /// Display title (file stem unless the caller passed one).
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Number of page images.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Archive entry name of one 0-based page.
    #[must_use]
    pub fn page_name(&self, index: usize) -> Option<&str> {
        self.pages.get(index).map(String::as_str)
    }

    /// Page entry names in reading order.
    #[must_use]
    pub fn page_names(&self) -> &[String] {
        &self.pages
    }

    /// Read the image bytes of one 0-based page (bounded by archive limits).
    ///
    /// # Errors
    /// Usage error for an out-of-range page; protected, corrupt, or oversized
    /// entry errors otherwise.
    pub fn page_bytes(&mut self, index: usize) -> Result<Vec<u8>> {
        if index >= self.pages.len() {
            return Err(MpdfuError::usage(format!(
                "comic page {index} is out of range; the archive has {} page(s)",
                self.pages.len()
            )));
        }
        let name = self.pages.get(index).map(String::as_str);
        self.source.page_bytes(index, name)
    }
}

fn format_from_extension_is_cbz(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cbz"))
}

#[cfg(test)]
mod tests {
    use super::{ComicReader, is_comic_image, natural_cmp};
    use crate::format::ReaderFormat;
    use image::GenericImageView as _;
    use std::path::Path;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn cbz() -> TestResult<Vec<u8>> {
        crate::test_support::zip_bytes(&[
            ("page-10.png", b"ten"),
            ("page-2.png", b"two"),
            ("page-1.png", b"one"),
            ("ComicInfo.xml", b"<ComicInfo/>"),
        ])
    }

    #[test]
    fn pages_are_sorted_naturally_and_non_images_skipped() -> TestResult<()> {
        let mut reader = ComicReader::from_bytes(cbz()?, "Generated", Path::new("comic.cbz"))?;
        assert_eq!(reader.title(), "Generated");
        assert_eq!(reader.format(), ReaderFormat::ComicZip);
        assert_eq!(reader.page_count(), 3);
        assert_eq!(
            reader.page_names(),
            &["page-1.png", "page-2.png", "page-10.png"]
        );
        assert_eq!(reader.page_bytes(1)?, b"two");
        assert!(reader.page_bytes(9).is_err());
        assert_eq!(reader.page_name(0), Some("page-1.png"));
        Ok(())
    }

    #[test]
    fn rar_signature_without_rar_data_is_rejected() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("broken.cbr");
        let mut bytes = b"Rar!\x1a\x07\x00".to_vec();
        bytes.extend_from_slice(&[0_u8; 32]);
        std::fs::write(&path, bytes)?;
        let error = ComicReader::open(&path)
            .map(|_| ())
            .err()
            .ok_or("expected a corrupt RAR error")?
            .to_string();
        assert!(error.contains("RAR"), "message: {error}");
        Ok(())
    }

    #[test]
    fn zip_content_with_cbr_extension_is_not_silently_accepted() -> TestResult<()> {
        let error = ComicReader::from_bytes(cbz()?, "Generated", Path::new("renamed.cbr"))
            .map(|_| ())
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(error.contains(".cbz"), "message: {error}");
        Ok(())
    }

    #[test]
    fn rar_content_with_cbz_extension_is_not_silently_accepted() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("renamed.cbz");
        std::fs::write(&path, crate::test_support::rar4_fixture()?)?;
        let error = ComicReader::open(&path)
            .map(|_| ())
            .err()
            .ok_or("expected a naming mismatch error")?
            .to_string();
        assert!(error.contains(".cbr"), "message: {error}");
        Ok(())
    }

    #[test]
    fn non_comic_inputs_are_rejected() {
        assert!(ComicReader::from_bytes(b"%PDF-1.7\n".to_vec(), "x", Path::new("a.pdf")).is_err());
        let empty_zip = crate::test_support::zip_bytes(&[("notes.txt", b"hi")]).unwrap_or_default();
        assert!(ComicReader::from_bytes(empty_zip, "x", Path::new("empty.cbz")).is_err());
    }

    /// Set the ZIP encryption bit in local and central headers.
    fn mark_encrypted(bytes: &mut [u8]) {
        let mut index = 0;
        while index + 9 <= bytes.len() {
            if bytes[index..].starts_with(b"PK\x03\x04") {
                bytes[index + 6] |= 1;
            } else if bytes[index..].starts_with(b"PK\x01\x02") {
                bytes[index + 8] |= 1;
            }
            index += 1;
        }
    }

    #[test]
    fn protected_archives_are_rejected() -> TestResult<()> {
        let mut bytes = cbz()?;
        mark_encrypted(&mut bytes);
        let error = ComicReader::from_bytes(bytes, "Generated", Path::new("comic.cbz"))
            .map(|_| ())
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(
            error.to_ascii_lowercase().contains("protected"),
            "message: {error}"
        );
        Ok(())
    }

    #[test]
    fn image_extension_detection() {
        assert!(is_comic_image("A.PNG"));
        assert!(is_comic_image("dir/b.jpeg"));
        assert!(!is_comic_image("ComicInfo.xml"));
        assert!(!is_comic_image("noextension"));
    }

    #[test]
    fn natural_order_compares_numbers_by_value() {
        assert_eq!(
            natural_cmp("page2.png", "page10.png"),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            natural_cmp("page02.png", "page2.png"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            natural_cmp("Page3.png", "page3.png"),
            std::cmp::Ordering::Equal
        );
        assert_eq!(natural_cmp("a", "b"), std::cmp::Ordering::Less);
        assert_eq!(natural_cmp("b", "a"), std::cmp::Ordering::Greater);
        assert_eq!(natural_cmp("a1", "a1x"), std::cmp::Ordering::Less);
    }

    #[test]
    fn debug_output_lists_the_page_count() -> TestResult<()> {
        let reader = ComicReader::from_bytes(cbz()?, "Generated", Path::new("comic.cbz"))?;
        let text = format!("{reader:?}");
        assert!(text.contains("ComicReader"));
        assert!(text.contains('3'));
        Ok(())
    }

    fn real_cbr_test(version: u8) -> TestResult<()> {
        let bytes = if version == 4 {
            crate::test_support::rar4_fixture()?
        } else {
            crate::test_support::rar5_fixture()?
        };
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(format!("generated-{version}.cbr"));
        std::fs::write(&path, bytes)?;
        let mut reader = ComicReader::open(&path)?;
        assert_eq!(reader.format(), ReaderFormat::ComicRar);
        assert_eq!(reader.page_count(), 3);
        assert_eq!(
            reader.page_names(),
            &["page-1.png", "page-2.png", "page-10.png"]
        );
        for index in 0..reader.page_count() {
            let bytes = reader.page_bytes(index)?;
            let image = image::load_from_memory(&bytes)?;
            assert_eq!(image.dimensions(), (2, 2));
        }
        assert!(reader.page_bytes(9).is_err());
        Ok(())
    }

    #[test]
    fn rar4_comic_opens_and_pages_navigate_through_bsdtar() -> TestResult<()> {
        real_cbr_test(4)
    }

    #[test]
    fn rar5_comic_opens_and_pages_navigate_through_bsdtar() -> TestResult<()> {
        real_cbr_test(5)
    }
}
