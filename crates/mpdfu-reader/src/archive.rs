//! Bounded ZIP container reading shared by the ePub and comic readers.
//!
//! Only what a reader needs is implemented: the central directory is parsed
//! once, entries are read on demand into memory, and every limit is
//! explicit (archive size, entry count, per-entry size, total bytes).
//! Encrypted entries are refused by name - no password is ever tried - and
//! local headers are checked against the central directory so a crafted
//! archive cannot present different names in different places.
//!
//! Supported compression: stored and deflate (the formats ePub and comic
//! archives use). Anything else is reported when that entry is read. ZIP64
//! is refused with a clear message; the reader's own size caps make it
//! unnecessary.

use std::io::Read;

use mpdfu_runtime::{MpdfuError, Result};

/// Largest archive file the reader accepts (256 MiB).
pub const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest number of entries in one archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 8192;
/// Largest uncompressed size of one entry (64 MiB).
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// Largest total uncompressed bytes read from one archive (512 MiB).
pub const MAX_TOTAL_READ: u64 = 512 * 1024 * 1024;

const LOCAL_HEADER: &[u8] = b"PK\x03\x04";
const CENTRAL_HEADER: &[u8] = b"PK\x01\x02";
const END_OF_CENTRAL: &[u8] = b"PK\x05\x06";
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_STRONG_ENCRYPTION: u16 = 0x0040;

pub(crate) fn unsupported(detail: impl Into<String>) -> MpdfuError {
    MpdfuError::unsupported(detail)
}

/// Message used for every protected archive, without hinting at bypasses.
pub(crate) fn protected_archive_message() -> &'static str {
    "this archive is password-protected or encrypted; the reader does not attempt passwords or decryption. Open an unprotected copy instead."
}

/// One entry from the central directory.
#[derive(Debug, Clone)]
struct ZipEntry {
    name: String,
    method: u16,
    flags: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_offset: u64,
}

impl ZipEntry {
    fn is_encrypted(&self) -> bool {
        self.flags & (FLAG_ENCRYPTED | FLAG_STRONG_ENCRYPTION) != 0
    }
}

/// One bounded in-memory ZIP archive.
pub(crate) struct Archive {
    bytes: Vec<u8>,
    entries: Vec<ZipEntry>,
    total_read: u64,
}

impl Archive {
    /// Open `bytes`, validating the central directory and every bound.
    pub(crate) fn open(bytes: Vec<u8>) -> Result<Self> {
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ARCHIVE_BYTES {
            return Err(unsupported(format!(
                "the archive is larger than the {} MiB reader limit",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            )));
        }
        let entries = parse_central_directory(&bytes)?;
        if entries.len() > MAX_ARCHIVE_ENTRIES {
            return Err(unsupported(format!(
                "the archive has more than {MAX_ARCHIVE_ENTRIES} entries"
            )));
        }
        Ok(Self {
            bytes,
            entries,
            total_read: 0,
        })
    }

    /// File entry names (directories skipped), in archive order.
    pub(crate) fn names(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| !entry.name.ends_with('/'))
            .map(|entry| entry.name.clone())
            .collect()
    }

    /// Names of entries that are encrypted, if any.
    pub(crate) fn encrypted_entries(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| entry.is_encrypted())
            .map(|entry| entry.name.clone())
            .collect()
    }

    /// Read one entry by name with the per-entry and total limits applied.
    pub(crate) fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
            .ok_or_else(|| unsupported(format!("the archive has no entry named '{name}'")))?;
        self.read_entry(&entry)
    }

    fn read_entry(&mut self, entry: &ZipEntry) -> Result<Vec<u8>> {
        if entry.is_encrypted() {
            return Err(unsupported(protected_archive_message()));
        }
        if entry.uncompressed_size > MAX_ENTRY_BYTES {
            return Err(unsupported(format!(
                "the archive entry '{}' is larger than the {} MiB limit",
                entry.name,
                MAX_ENTRY_BYTES / (1024 * 1024)
            )));
        }
        let data = self.entry_data(entry)?;
        let bytes = match entry.method {
            METHOD_STORED => data.to_vec(),
            METHOD_DEFLATE => {
                let mut decoder = flate2::read::DeflateDecoder::new(data);
                let mut out = Vec::new();
                decoder
                    .by_ref()
                    .take(MAX_ENTRY_BYTES.saturating_add(1))
                    .read_to_end(&mut out)
                    .map_err(MpdfuError::Io)?;
                out
            }
            other => {
                return Err(unsupported(format!(
                    "the archive entry '{}' uses unsupported compression method {other}",
                    entry.name
                )));
            }
        };
        let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if length > MAX_ENTRY_BYTES {
            return Err(unsupported(format!(
                "the archive entry '{}' expands past the {} MiB limit",
                entry.name,
                MAX_ENTRY_BYTES / (1024 * 1024)
            )));
        }
        if length != entry.uncompressed_size {
            return Err(unsupported(format!(
                "the archive entry '{}' has an inconsistent size",
                entry.name
            )));
        }
        if crc32(&bytes) != entry.crc32 {
            return Err(unsupported(format!(
                "the archive entry '{}' failed its checksum",
                entry.name
            )));
        }
        self.total_read = self.total_read.saturating_add(length);
        if self.total_read > MAX_TOTAL_READ {
            return Err(unsupported(
                "the archive expands past the reader's total size limit",
            ));
        }
        Ok(bytes)
    }

    /// Validated compressed data slice for one entry.
    fn entry_data<'a>(&'a self, entry: &ZipEntry) -> Result<&'a [u8]> {
        let offset = usize::try_from(entry.local_offset)
            .map_err(|_| unsupported("the archive offset does not fit this platform"))?;
        let header = self
            .bytes
            .get(offset..offset.saturating_add(30))
            .ok_or_else(|| unsupported("the archive entry header is out of bounds"))?;
        if !header.starts_with(LOCAL_HEADER) {
            return Err(unsupported("the archive entry has no local header"));
        }
        let name_length = usize::from(u16::from_le_bytes([header[26], header[27]]));
        let extra_length = usize::from(u16::from_le_bytes([header[28], header[29]]));
        let local_name = self
            .bytes
            .get(offset + 30..offset + 30 + name_length)
            .ok_or_else(|| unsupported("the archive entry name is out of bounds"))?;
        if local_name != entry.name.as_bytes() {
            return Err(unsupported(
                "the archive entry name differs between its local header and the central directory",
            ));
        }
        let start = offset + 30 + name_length + extra_length;
        let compressed = usize::try_from(entry.compressed_size)
            .map_err(|_| unsupported("the archive entry size does not fit this platform"))?;
        self.bytes
            .get(start..start.saturating_add(compressed))
            .ok_or_else(|| unsupported("the archive entry data is out of bounds"))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archive")
            .field("entries", &self.entries.len())
            .field("total_read", &self.total_read)
            .finish_non_exhaustive()
    }
}

/// Parse the end-of-central-directory record and every central entry.
fn parse_central_directory(bytes: &[u8]) -> Result<Vec<ZipEntry>> {
    let eocd = find_end_record(bytes)
        .ok_or_else(|| unsupported("the file is not a readable ZIP archive (no end record)"))?;
    let record = bytes
        .get(eocd..eocd.saturating_add(22))
        .ok_or_else(|| unsupported("the ZIP end record is truncated"))?;
    let disk = u16::from_le_bytes([record[4], record[5]]);
    let central_disk = u16::from_le_bytes([record[6], record[7]]);
    let entries_on_disk = u16::from_le_bytes([record[8], record[9]]);
    let entries = u16::from_le_bytes([record[10], record[11]]);
    let central_size = u32::from_le_bytes([record[12], record[13], record[14], record[15]]);
    let central_offset = u32::from_le_bytes([record[16], record[17], record[18], record[19]]);
    if disk != 0 || central_disk != 0 || entries_on_disk != entries {
        return Err(unsupported(
            "multi-volume ZIP archives are not supported by the reader",
        ));
    }
    if entries == u16::MAX || central_size == u32::MAX || central_offset == u32::MAX {
        return Err(unsupported(
            "ZIP64 archives are not supported by the reader (the size limits make them unnecessary)",
        ));
    }
    let mut position = usize::try_from(central_offset)
        .map_err(|_| unsupported("the ZIP central directory offset does not fit this platform"))?;
    let mut out = Vec::with_capacity(usize::from(entries));
    for _ in 0..entries {
        let header = bytes
            .get(position..position.saturating_add(46))
            .ok_or_else(|| unsupported("the ZIP central directory is truncated"))?;
        if !header.starts_with(CENTRAL_HEADER) {
            return Err(unsupported("the ZIP central directory entry is malformed"));
        }
        let flags = u16::from_le_bytes([header[8], header[9]]);
        let method = u16::from_le_bytes([header[10], header[11]]);
        let crc = u32::from_le_bytes([header[16], header[17], header[18], header[19]]);
        let compressed_size = u32::from_le_bytes([header[20], header[21], header[22], header[23]]);
        let uncompressed_size =
            u32::from_le_bytes([header[24], header[25], header[26], header[27]]);
        let name_length = usize::from(u16::from_le_bytes([header[28], header[29]]));
        let extra_length = usize::from(u16::from_le_bytes([header[30], header[31]]));
        let comment_length = usize::from(u16::from_le_bytes([header[32], header[33]]));
        let local_offset = u32::from_le_bytes([header[42], header[43], header[44], header[45]]);
        if name_length == 0 || name_length > 4096 {
            return Err(unsupported("a ZIP entry has an invalid name length"));
        }
        let name_bytes = bytes
            .get(position + 46..position + 46 + name_length)
            .ok_or_else(|| unsupported("the ZIP entry name is truncated"))?;
        if name_bytes.contains(&0) {
            return Err(unsupported("a ZIP entry name contains a NUL byte"));
        }
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        if compressed_size == u32::MAX || uncompressed_size == u32::MAX {
            return Err(unsupported(
                "ZIP64 entry sizes are not supported by the reader",
            ));
        }
        out.push(ZipEntry {
            name,
            method,
            flags,
            crc32: crc,
            compressed_size: u64::from(compressed_size),
            uncompressed_size: u64::from(uncompressed_size),
            local_offset: u64::from(local_offset),
        });
        position = position
            .saturating_add(46)
            .saturating_add(name_length)
            .saturating_add(extra_length)
            .saturating_add(comment_length);
    }
    Ok(out)
}

/// Offset of the end-of-central-directory signature (last one wins, as the
/// record is within the last 64 KiB + 22 bytes).
fn find_end_record(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let last = bytes.len().saturating_sub(22);
    let first = last.saturating_sub(u16::MAX.into());
    (first..=last)
        .rev()
        .find(|offset| bytes.get(*offset..offset + 4) == Some(END_OF_CENTRAL))
}

/// CRC-32 (IEEE) checksum used by ZIP entries.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    use std::sync::OnceLock;
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0_u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = u32::try_from(index).unwrap_or(0);
            for _ in 0..8 {
                value = if value & 1 == 1 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        table
    });
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in bytes {
        let index = usize::try_from((crc ^ u32::from(*byte)) & 0xFF).unwrap_or(0);
        let value = table.get(index).copied().unwrap_or(0);
        crc = value ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::Archive;
    use crate::test_support::{FixtureCompression, zip_bytes, zip_bytes_with};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[test]
    fn opens_and_reads_stored_entries() -> TestResult<()> {
        let bytes = zip_bytes(&[("a.txt", b"hello"), ("dir/b.bin", b"xy")])?;
        let mut archive = Archive::open(bytes)?;
        assert_eq!(archive.len(), 2);
        let names = archive.names();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"a.txt".to_owned()));
        assert_eq!(archive.read("a.txt")?, b"hello");
        assert_eq!(archive.read("dir/b.bin")?, b"xy");
        assert!(archive.read("missing.txt").is_err());
        assert_eq!(archive.encrypted_entries().len(), 0);
        Ok(())
    }

    #[test]
    fn reads_deflated_entries() -> TestResult<()> {
        let payload = b"repeated text repeated text repeated text".repeat(20);
        let bytes = zip_bytes_with(
            &[("chapter.xhtml", payload.as_slice())],
            FixtureCompression::Deflated,
        )?;
        let mut archive = Archive::open(bytes)?;
        assert_eq!(archive.read("chapter.xhtml")?, payload);
        Ok(())
    }

    #[test]
    fn rejects_non_zip_bytes() {
        assert!(Archive::open(b"not a zip".to_vec()).is_err());
        assert!(Archive::open(Vec::new()).is_err());
        assert!(Archive::open(b"PK\x03\x04".to_vec()).is_err());
    }

    #[test]
    fn rejects_truncated_and_tampered_archives() -> TestResult<()> {
        let bytes = zip_bytes(&[("a.txt", b"hello")])?;
        let truncated = bytes
            .get(..bytes.len().saturating_sub(10))
            .unwrap_or(&[])
            .to_vec();
        assert!(Archive::open(truncated).is_err());
        let mut tampered = bytes.clone();
        if let Some(byte) = tampered.get_mut(40) {
            *byte ^= 0xFF;
        }
        let opened = Archive::open(tampered);
        if let Ok(mut archive) = opened {
            assert!(
                archive.read("a.txt").is_err(),
                "checksum must catch corruption"
            );
        }
        Ok(())
    }

    #[test]
    fn crc32_matches_known_values() {
        assert_eq!(super::crc32(b""), 0);
        assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(super::crc32(b"hello"), 0x3610_A686);
    }

    #[test]
    fn debug_output_is_bounded() -> TestResult<()> {
        let bytes = zip_bytes(&[("a.txt", b"hello")])?;
        let archive = Archive::open(bytes)?;
        let text = format!("{archive:?}");
        assert!(text.contains("Archive"));
        assert!(text.contains("entries"));
        Ok(())
    }
}
