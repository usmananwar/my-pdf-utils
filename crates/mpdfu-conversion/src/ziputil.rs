use mpdfu_runtime::{MpdfuError, Result};

/// Minimal ZIP writer (stored entries, no compression) for OOXML packages.
#[derive(Debug, Default)]
pub struct ZipWriter {
    entries: Vec<Entry>,
}

#[derive(Debug)]
struct Entry {
    name: String,
    data: Vec<u8>,
    crc: u32,
    offset: u32,
}

impl ZipWriter {
    /// Create an empty ZIP writer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Add a stored file entry.
    pub fn add_file(&mut self, name: impl Into<String>, data: impl Into<Vec<u8>>) -> Result<()> {
        let name = name.into();
        if name.is_empty() || name.contains('\\') {
            return Err(MpdfuError::internal("invalid zip entry name"));
        }
        let data = data.into();
        let crc = crc32(&data);
        let offset = 0;
        self.entries.push(Entry {
            name,
            data,
            crc,
            offset,
        });
        Ok(())
    }

    /// Finish and return ZIP bytes.
    #[allow(
        clippy::unnecessary_wraps,
        reason = "stable fallible API shared by the OOXML exporters"
    )]
    pub fn finish(mut self) -> Result<Vec<u8>> {
        let mut out: Vec<u8> = Vec::new();
        for entry in &mut self.entries {
            entry.offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
            write_local_header(&mut out, entry);
            out.extend_from_slice(&entry.data);
        }
        let central_offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
        for entry in &self.entries {
            write_central_header(&mut out, entry);
        }
        let central_size = u32::try_from(out.len())
            .unwrap_or(u32::MAX)
            .saturating_sub(central_offset);
        let count = u16::try_from(self.entries.len()).unwrap_or(u16::MAX);
        // end of central directory
        out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // start disk
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        Ok(out)
    }
}

fn write_local_header(out: &mut Vec<u8>, entry: &Entry) {
    let name = entry.name.as_bytes();
    out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method store
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0u16.to_le_bytes()); // mod date
    out.extend_from_slice(&entry.crc.to_le_bytes());
    let size = u32::try_from(entry.data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name);
}

fn write_central_header(out: &mut Vec<u8>, entry: &Entry) {
    let name = entry.name.as_bytes();
    let size = u32::try_from(entry.data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version made by
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0u16.to_le_bytes()); // mod date
    out.extend_from_slice(&entry.crc.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra
    out.extend_from_slice(&0u16.to_le_bytes()); // comment
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
    out.extend_from_slice(&entry.offset.to_le_bytes());
    out.extend_from_slice(name);
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC_TABLE[idx];
    }
    !crc
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0u32;
    while i < 256 {
        let mut c = i;
        let mut j = 0;
        while j < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            j += 1;
        }
        table[i as usize] = c;
        i += 1;
    }
    table
};

#[cfg(test)]
mod tests {
    use super::ZipWriter;
    use std::error::Error;

    #[test]
    fn builds_zip() -> Result<(), Box<dyn Error>> {
        let mut z = ZipWriter::new();
        z.add_file("hello.txt", b"hello".to_vec())?;
        let bytes = z.finish()?;
        assert!(bytes.starts_with(b"PK"));
        assert!(bytes.windows(4).any(|w| w == b"PK\x05\x06"));
        Ok(())
    }
}
