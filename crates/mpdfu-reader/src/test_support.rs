//! Generated, copyright-free PDF fixtures for the reader's unit tests.
//!
//! Only compiled for tests. Documents are assembled from raw PDF objects with
//! `lopdf`; no binary fixture is committed and no third-party document is
//! embedded. Helpers avoid `unwrap`/`expect` (workspace lints deny them).

#![allow(missing_docs)]
#![allow(
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "linear PDF fixture assembly mirrors the object graph"
)]

use std::error::Error;
use std::fmt::Write as _;

use lopdf::{Dictionary, Document, Object, Stream};

pub type TestResult<T> = Result<T, Box<dyn Error>>;

fn dict(entries: &[(&str, Object)]) -> Dictionary {
    let mut dict = Dictionary::new();
    for (key, value) in entries {
        dict.set(*key, value.clone());
    }
    dict
}

fn name(text: &str) -> Object {
    Object::Name(text.as_bytes().to_vec())
}

fn literal(text: &str) -> Object {
    Object::string_literal(text)
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// A small PDF whose pages each show one line of selectable text.
pub fn text_document(texts: &[&str]) -> TestResult<mpdfu_engine::Document> {
    let mut doc = build(texts, &[], false);
    let bytes = to_bytes(&mut doc)?;
    Ok(mpdfu_engine::Document::open_from_bytes(&bytes, None)?)
}

/// A two-page PDF with an outline and URI plus internal link annotations
/// on page 1.
pub fn outline_document() -> TestResult<mpdfu_engine::Document> {
    let mut doc = build(
        &["First page with link text", "Second page target"],
        &[("Chapter One", 1, 1)],
        true,
    );
    let bytes = to_bytes(&mut doc)?;
    Ok(mpdfu_engine::Document::open_from_bytes(&bytes, None)?)
}

fn build(texts: &[&str], outlines: &[(&str, u32, u32)], with_links: bool) -> Document {
    let mut doc = Document::with_version("1.7");
    let font_id = doc.add_object(dict(&[
        ("Type", name("Font")),
        ("Subtype", name("Type1")),
        ("BaseFont", name("Helvetica")),
        ("Encoding", name("WinAnsiEncoding")),
    ]));
    let pages_id = doc.new_object_id();
    doc.objects.insert(pages_id, Object::Null);
    let mut page_ids = Vec::new();
    for text in texts {
        let mut ops = String::new();
        let _ = writeln!(ops, "BT /F1 24 Tf 100 700 Td ({}) Tj ET", escape(text));
        let content_id = doc.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            ops.into_bytes(),
        )));
        let page_id = doc.new_object_id();
        let page = dict(&[
            ("Type", name("Page")),
            ("Parent", Object::Reference(pages_id)),
            ("Contents", Object::Reference(content_id)),
            (
                "MediaBox",
                Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
            ),
            (
                "Resources",
                dict(&[("Font", dict(&[("F1", Object::Reference(font_id))]).into())]).into(),
            ),
        ]);
        doc.objects.insert(page_id, Object::Dictionary(page));
        page_ids.push(page_id);
    }
    if with_links && page_ids.len() >= 2 {
        let first = page_ids[0];
        let second = page_ids[1];
        if let Ok(page) = doc.get_dictionary_mut(first) {
            page.set(
                "Annots",
                Object::Array(vec![
                    Object::Dictionary(dict(&[
                        ("Type", name("Annot")),
                        ("Subtype", name("Link")),
                        (
                            "Rect",
                            Object::Array(vec![100.into(), 650.into(), 300.into(), 670.into()]),
                        ),
                        (
                            "A",
                            dict(&[
                                ("S", name("URI")),
                                ("URI", literal("https://example.invalid/reader-link")),
                            ])
                            .into(),
                        ),
                    ])),
                    Object::Dictionary(dict(&[
                        ("Type", name("Annot")),
                        ("Subtype", name("Link")),
                        (
                            "Rect",
                            Object::Array(vec![100.into(), 600.into(), 300.into(), 620.into()]),
                        ),
                        (
                            "Dest",
                            Object::Array(vec![Object::Reference(second), name("Fit")]),
                        ),
                    ])),
                ]),
            );
        }
    }
    let kids: Vec<Object> = page_ids.iter().map(|id| Object::Reference(*id)).collect();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dict(&[
            ("Type", name("Pages")),
            ("Kids", Object::Array(kids)),
            (
                "Count",
                Object::Integer(i64::try_from(page_ids.len()).unwrap_or(i64::MAX)),
            ),
        ])),
    );

    let mut catalog = dict(&[
        ("Type", name("Catalog")),
        ("Pages", Object::Reference(pages_id)),
    ]);
    if !outlines.is_empty() {
        let outlines_id = build_outlines(&mut doc, outlines, &page_ids);
        catalog.set("Outlines", Object::Reference(outlines_id));
    }
    let catalog_id = doc.add_object(Object::Dictionary(catalog));
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc
}

fn build_outlines(
    doc: &mut Document,
    outlines: &[(&str, u32, u32)],
    page_ids: &[lopdf::ObjectId],
) -> lopdf::ObjectId {
    let root_id = doc.new_object_id();
    let item_ids: Vec<lopdf::ObjectId> = outlines.iter().map(|_| doc.new_object_id()).collect();
    for (position, (title, level, page)) in outlines.iter().enumerate() {
        let target = page
            .checked_sub(1)
            .and_then(|index| page_ids.get(index as usize).copied());
        let Some(target) = target else {
            continue;
        };
        let mut item = dict(&[
            ("Title", lopdf::text_string(title)),
            ("Parent", Object::Reference(root_id)),
            (
                "Dest",
                Object::Array(vec![Object::Reference(target), name("Fit")]),
            ),
        ]);
        if *level > 1 {
            item.set("C", Object::Array(vec![1.into(), 0.into(), 0.into()]));
        }
        if position > 0 {
            item.set("Prev", Object::Reference(item_ids[position - 1]));
        }
        if let Some(next) = item_ids.get(position + 1) {
            item.set("Next", Object::Reference(*next));
        }
        doc.objects
            .insert(item_ids[position], Object::Dictionary(item));
    }
    let first = item_ids.first().copied();
    let last = item_ids.last().copied();
    let mut root = dict(&[
        ("Type", name("Outlines")),
        (
            "Count",
            Object::Integer(i64::try_from(item_ids.len()).unwrap_or(i64::MAX)),
        ),
    ]);
    if let (Some(first), Some(last)) = (first, last) {
        root.set("First", Object::Reference(first));
        root.set("Last", Object::Reference(last));
    }
    doc.objects.insert(root_id, Object::Dictionary(root));
    root_id
}

/// Serialise a fixture document.
pub fn to_bytes(doc: &mut Document) -> TestResult<Vec<u8>> {
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes)?;
    Ok(bytes)
}

/// Compression used by the generated ZIP fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureCompression {
    /// No compression.
    Stored,
    /// Deflate compression.
    Deflated,
}

/// Build a ZIP archive from named entries (stored, deterministic).
pub fn zip_bytes(entries: &[(&str, &[u8])]) -> TestResult<Vec<u8>> {
    zip_bytes_with(entries, FixtureCompression::Stored)
}

/// Build a ZIP archive from named entries with the given compression.
pub fn zip_bytes_with(
    entries: &[(&str, &[u8])],
    compression: FixtureCompression,
) -> TestResult<Vec<u8>> {
    let mixed: Vec<(&str, &[u8], FixtureCompression)> = entries
        .iter()
        .map(|(name, data)| (*name, *data, compression))
        .collect();
    zip_bytes_mixed(&mixed)
}

/// Build a ZIP archive with per-entry compression.
pub fn zip_bytes_mixed(entries: &[(&str, &[u8], FixtureCompression)]) -> TestResult<Vec<u8>> {
    use std::io::Write as _;

    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut count: u16 = 0;
    for (name, data, compression) in entries {
        let offset = u32::try_from(out.len())?;
        let (method, payload) = match compression {
            FixtureCompression::Stored => (0_u16, (*data).to_vec()),
            FixtureCompression::Deflated => {
                let mut encoder =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(data)?;
                (8_u16, encoder.finish()?)
            }
        };
        let crc = crate::archive::crc32(data);
        let compressed = u32::try_from(payload.len())?;
        let uncompressed = u32::try_from(data.len())?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())?;
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0x21_u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&compressed.to_le_bytes());
        out.extend_from_slice(&uncompressed.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&payload);

        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&20_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0x21_u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&compressed.to_le_bytes());
        central.extend_from_slice(&uncompressed.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u16.to_le_bytes());
        central.extend_from_slice(&0_u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
        count = count.saturating_add(1);
    }
    let central_offset = u32::try_from(out.len())?;
    let central_size = u32::try_from(central.len())?;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    Ok(out)
}

/// Two-chapter ePub fixture; `with_drm` adds a content-encryption entry.
pub fn epub_fixture(with_drm: bool) -> TestResult<Vec<u8>> {
    let container = "<?xml version=\"1.0\"?><container xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" version=\"1.0\"><rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>";
    let opf = "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"id\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Generated Fixture Book</dc:title><dc:language>en</dc:language><dc:identifier id=\"id\">fixture</dc:identifier></metadata><manifest><item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/><item id=\"c1\" href=\"chapter1.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"c2\" href=\"chapter2.xhtml\" media-type=\"application/xhtml+xml\"/></manifest><spine><itemref idref=\"c1\"/><itemref idref=\"c2\"/></spine></package>";
    let nav = "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Nav</title></head><body><nav epub:type=\"toc\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><ol><li><a href=\"chapter1.xhtml\">First Chapter</a></li><li><a href=\"chapter2.xhtml\">Second Chapter</a></li></ol></nav></body></html>";
    let chapter1 = "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>One</title></head><body><h1>First Chapter</h1><p>Alpha text with needle.</p></body></html>";
    let chapter2 = "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Two</title></head><body><h1>Second Chapter</h1><p>Beta text without the word.</p></body></html>";
    let mut owned: Vec<(String, Vec<u8>)> = vec![
        ("mimetype".to_owned(), b"application/epub+zip".to_vec()),
        (
            "META-INF/container.xml".to_owned(),
            container.as_bytes().to_vec(),
        ),
        ("OEBPS/content.opf".to_owned(), opf.as_bytes().to_vec()),
        ("OEBPS/nav.xhtml".to_owned(), nav.as_bytes().to_vec()),
        (
            "OEBPS/chapter1.xhtml".to_owned(),
            chapter1.as_bytes().to_vec(),
        ),
        (
            "OEBPS/chapter2.xhtml".to_owned(),
            chapter2.as_bytes().to_vec(),
        ),
    ];
    if with_drm {
        let encryption = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#aes128-cbc\"/><enc:CipherData><enc:CipherReference URI=\"OEBPS/chapter1.xhtml\"/></enc:CipherData></enc:EncryptedData></encryption>";
        owned.push((
            "META-INF/encryption.xml".to_owned(),
            encryption.as_bytes().to_vec(),
        ));
    }
    let borrowed: Vec<(&str, &[u8])> = owned
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    zip_bytes_with(&borrowed, FixtureCompression::Deflated)
}

/// Two-page CBZ fixture with placeholder image bytes.
pub fn cbz_fixture() -> TestResult<Vec<u8>> {
    zip_bytes(&[
        ("page-01.png", b"first page image"),
        ("page-02.png", b"second page image"),
    ])
}

/// Tiny, deterministic PNG with one solid colour (generated, not committed).
pub fn png_bytes(width: u32, height: u32, rgb: [u8; 3]) -> TestResult<Vec<u8>> {
    use std::io::Write as _;

    let mut raw = Vec::with_capacity((width as usize + 1) * height as usize);
    for _ in 0..height {
        raw.extend(std::iter::once(0_u8));
        for _ in 0..width {
            raw.extend_from_slice(&rgb);
        }
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw)?;
    let compressed = encoder.finish()?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut out, *b"IHDR", &ihdr);
    png_chunk(&mut out, *b"IDAT", &compressed);
    png_chunk(&mut out, *b"IEND", &[]);
    Ok(out)
}

fn png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let checksum = crate::archive::crc32(&[kind.as_slice(), data].concat());
    out.extend_from_slice(&checksum.to_be_bytes());
}

/// Base-128 variable-length integer used by RAR5 headers.
#[allow(
    clippy::cast_possible_truncation,
    reason = "each encoded byte holds exactly seven bits of the value"
)]
fn rar5_vint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

fn rar4_block(kind: u8, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(body.len() + 7);
    full.push(kind);
    full.extend_from_slice(&flags.to_le_bytes());
    let size = u16::try_from(body.len() + 7).unwrap_or(u16::MAX);
    full.extend_from_slice(&size.to_le_bytes());
    full.extend_from_slice(body);
    let checksum = (crate::archive::crc32(&full) & 0xFFFF) as u16;
    let mut out = Vec::with_capacity(full.len() + 2);
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(&full);
    out
}

/// Deterministic stored-mode RAR4 fixture with real image entries.
pub fn rar4_fixture() -> TestResult<Vec<u8>> {
    let mut out = b"Rar!\x1a\x07\x00".to_vec();
    out.extend_from_slice(&rar4_block(0x73, 0, &[0_u8; 6]));
    for (name, data) in rar_pages()? {
        let name = name.as_bytes();
        let mut body = Vec::new();
        let size = u32::try_from(data.len())?;
        body.extend_from_slice(&size.to_le_bytes());
        body.extend_from_slice(&size.to_le_bytes());
        body.push(3); // Unix host OS.
        body.extend_from_slice(&crate::archive::crc32(&data).to_le_bytes());
        body.extend_from_slice(&0_u32.to_le_bytes()); // Fixed timestamp.
        body.extend_from_slice(&[20, 0x30]); // Unpack version, stored method.
        body.extend_from_slice(&u16::try_from(name.len())?.to_le_bytes());
        body.extend_from_slice(&0o644_u32.to_le_bytes());
        body.extend_from_slice(name);
        out.extend_from_slice(&rar4_block(0x74, 0, &body));
        out.extend_from_slice(&data);
    }
    out.extend_from_slice(&rar4_block(0x7B, 0x4000, &[]));
    Ok(out)
}

fn rar5_header(kind: u64, flags: u64, body: &[u8]) -> Vec<u8> {
    let mut payload = rar5_vint(kind);
    payload.extend_from_slice(&rar5_vint(flags));
    payload.extend_from_slice(body);
    let size = rar5_vint(payload.len() as u64);
    let checksum = crate::archive::crc32(&[size.as_slice(), payload.as_slice()].concat());
    let mut out = Vec::with_capacity(checksum.to_le_bytes().len() + size.len() + payload.len());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(&size);
    out.extend_from_slice(&payload);
    out
}

/// Deterministic stored-mode RAR5 fixture with real image entries.
pub fn rar5_fixture() -> TestResult<Vec<u8>> {
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    out.extend_from_slice(&rar5_header(1, 0, &rar5_vint(0)));
    for (name, data) in rar_pages()? {
        let name = name.as_bytes();
        let mut body = rar5_vint(data.len() as u64);
        body.extend_from_slice(&rar5_vint(0x04)); // CRC32 present.
        body.extend_from_slice(&rar5_vint(data.len() as u64));
        body.extend_from_slice(&rar5_vint(0o644)); // Unix mode.
        body.extend_from_slice(&crate::archive::crc32(&data).to_le_bytes());
        body.extend_from_slice(&rar5_vint(0)); // Stored, dictionary 128 KiB.
        body.extend_from_slice(&rar5_vint(1)); // Unix host OS.
        body.extend_from_slice(&rar5_vint(name.len() as u64));
        body.extend_from_slice(name);
        out.extend_from_slice(&rar5_header(2, 0x02, &body));
        out.extend_from_slice(&data);
    }
    out.extend_from_slice(&rar5_header(5, 0, &[]));
    Ok(out)
}

fn rar_pages() -> TestResult<Vec<(&'static str, Vec<u8>)>> {
    Ok(vec![
        ("page-1.png", png_bytes(2, 2, [255, 0, 0])?),
        ("page-10.png", png_bytes(2, 2, [0, 255, 0])?),
        ("page-2.png", png_bytes(2, 2, [0, 0, 255])?),
        ("notes.txt", b"not an image".to_vec()),
    ])
}

/// Serialise a fixture and encrypt it with the engine's standard handler.
pub fn encrypted_bytes(
    doc: &mut mpdfu_engine::Document,
    user_password: &str,
) -> TestResult<Vec<u8>> {
    use mpdfu_engine::EncryptionWriteOptions;
    use mpdfu_runtime::key_store::Secret;
    let options = EncryptionWriteOptions::new(
        Secret::new(user_password.as_bytes().to_vec()),
        Secret::new(b"owner-password".to_vec()),
    );
    Ok(doc.to_encrypted_bytes(&options)?)
}
