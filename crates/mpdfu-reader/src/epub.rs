//! Reflowable ePub reader (EPUB 3 with common EPUB 2 compatibility).
//!
//! Books are plain ZIP containers: `META-INF/container.xml` names the
//! package document, the package lists the spine (reading order) and a
//! table of contents (EPUB 3 navigation document or EPUB 2 NCX). Chapters
//! are reduced to readable text for the reading view and text search.
//!
//! Protection is detected, never bypassed: encrypted ZIP entries,
//! `META-INF/encryption.xml` entries that cover anything but fonts, and
//! rights files are rejected with a clear message. No key is derived
//! and no decryption is attempted. Font obfuscation alone is not DRM (the
//! text stays readable), so books that only obfuscate embedded fonts are
//! accepted and the fonts are simply not used.

use std::path::Path;

use mpdfu_runtime::{MpdfuError, Result};
use quick_xml::Reader as XmlReader;
use quick_xml::XmlVersion;
use quick_xml::events::Event;

use crate::archive::{Archive, protected_archive_message, unsupported};
use crate::search::{SearchMatch, SearchOptions, SearchResults, find_matches, snippet};

/// Largest text kept per chapter (4 MiB of characters).
pub const MAX_CHAPTER_CHARS: usize = 4 * 1024 * 1024;
/// Largest number of chapters read from one spine.
pub const MAX_CHAPTERS: usize = 4096;

/// One readable chapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpubChapter {
    /// Archive path of the source document.
    pub path: String,
    /// Display title (from the TOC when it matches, else a number).
    pub title: String,
    /// Plain reading text.
    pub text: String,
}

/// One table-of-contents entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpubTocEntry {
    /// Label as written in the book.
    pub label: String,
    /// Nesting level, starting at 1.
    pub level: u32,
    /// 0-based chapter index when the target is a spine chapter.
    pub chapter: Option<usize>,
}

/// An opened ePub book.
#[derive(Debug)]
pub struct EpubReader {
    title: String,
    version: String,
    chapters: Vec<EpubChapter>,
    toc: Vec<EpubTocEntry>,
}

impl EpubReader {
    /// Open an unprotected ePub file.
    ///
    /// # Errors
    /// Missing/unreadable input (exit 3); protected or malformed books
    /// (exit 5) with a message that never suggests bypassing protection.
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).map_err(|err| MpdfuError::input_io(path, &err))?;
        let fallback_title = path.file_stem().map_or_else(
            || "ePub".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        Self::from_bytes(bytes, &fallback_title)
    }

    /// Open an ePub from memory.
    ///
    /// # Errors
    /// Same as [`EpubReader::open`] without the file-read case.
    #[allow(
        clippy::too_many_lines,
        reason = "opening is one linear pipeline: container, package, spine, TOC mapping"
    )]
    pub fn from_bytes(bytes: Vec<u8>, fallback_title: &str) -> Result<Self> {
        let mut archive = Archive::open(bytes)?;
        let names = archive.names();
        if let Some(encrypted) = archive.encrypted_entries().first() {
            return Err(unsupported(format!(
                "{} (encrypted entry: {encrypted})",
                protected_archive_message()
            )));
        }
        if names.iter().any(|name| name == "META-INF/rights.xml") {
            return Err(unsupported(protected_epub_message()));
        }
        if names.iter().any(|name| name == "META-INF/encryption.xml") {
            let xml = archive.read("META-INF/encryption.xml")?;
            let report = encryption_report(&xml);
            if report.covers_non_font_content {
                return Err(unsupported(protected_epub_message()));
            }
        }
        if names.iter().any(|name| name == "mimetype") {
            let mime = archive.read("mimetype")?;
            let mime = String::from_utf8_lossy(&mime);
            if mime.trim() != "application/epub+zip" {
                return Err(unsupported(format!(
                    "this file is not an ePub: the container declares '{}'",
                    mime.trim()
                )));
            }
        }
        let container = archive
            .read("META-INF/container.xml")
            .map_err(|_| unsupported("this ePub has no META-INF/container.xml package pointer"))?;
        let opf_path = parse_container(&container)?;
        let opf_dir = parent_dir(&opf_path);
        let opf = archive.read(&opf_path)?;
        let package = parse_package(&opf)?;

        let mut chapters: Vec<EpubChapter> = Vec::new();
        for idref in &package.spine {
            if chapters.len() >= MAX_CHAPTERS {
                break;
            }
            let Some(item) = package.items.iter().find(|item| &item.id == idref) else {
                continue;
            };
            if !is_content_document(item) {
                continue;
            }
            let (path, _) = resolve_href(&opf_dir, &item.href);
            let Ok(bytes) = archive.read(&path) else {
                continue;
            };
            let text = xhtml_text(&bytes);
            if text.trim().is_empty() {
                continue;
            }
            let number = chapters.len() + 1;
            chapters.push(EpubChapter {
                path,
                title: format!("Chapter {number}"),
                text,
            });
        }
        if chapters.is_empty() {
            return Err(unsupported(
                "this ePub contains no readable text chapters (it may be image-only)",
            ));
        }

        let toc = parse_toc(&mut archive, &package, &opf_dir);
        let mut toc = toc;
        for entry in &mut toc {
            if let Some(path) = &entry.path {
                entry.chapter = chapters.iter().position(|chapter| &chapter.path == path);
            }
        }
        for entry in &toc {
            if let (Some(chapter), false) = (entry.chapter, entry.label.trim().is_empty()) {
                if let Some(target) = chapters.get_mut(chapter) {
                    if target.title.starts_with("Chapter ") {
                        entry.label.trim().clone_into(&mut target.title);
                    }
                }
            }
        }
        let toc = toc
            .into_iter()
            .map(|entry| EpubTocEntry {
                label: entry.label,
                level: entry.level,
                chapter: entry.chapter,
            })
            .collect();
        let title = if package.title.trim().is_empty() {
            fallback_title.to_owned()
        } else {
            package.title
        };
        Ok(Self {
            title,
            version: package.version,
            chapters,
            toc,
        })
    }

    /// Book title from the package metadata.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Package version string (for example `3.0`).
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Reading-order chapters.
    #[must_use]
    pub fn chapters(&self) -> &[EpubChapter] {
        &self.chapters
    }

    /// Number of chapters (the reader's "pages").
    #[must_use]
    pub fn chapter_count(&self) -> usize {
        self.chapters.len()
    }

    /// Text of one 0-based chapter.
    #[must_use]
    pub fn chapter_text(&self, index: usize) -> Option<&str> {
        self.chapters
            .get(index)
            .map(|chapter| chapter.text.as_str())
    }

    /// Table of contents.
    #[must_use]
    pub fn toc(&self) -> &[EpubTocEntry] {
        &self.toc
    }

    /// Search chapters, or only `current_chapter` (1-based) when the options
    /// ask for it.
    #[must_use]
    pub fn search(
        &self,
        query: &str,
        options: &SearchOptions,
        current_chapter: usize,
    ) -> SearchResults {
        let mut results = SearchResults::new();
        if query.is_empty() {
            return results;
        }
        let current = current_chapter.clamp(1, self.chapters.len().max(1));
        let indices: Vec<usize> = if options.current_page_only {
            vec![current - 1]
        } else {
            (0..self.chapters.len()).collect()
        };
        'chapters: for index in indices {
            let Some(chapter) = self.chapters.get(index) else {
                continue;
            };
            for item in find_matches(&chapter.text, query, options) {
                let page = u32::try_from(index + 1).unwrap_or(u32::MAX);
                if !results.push(SearchMatch {
                    page,
                    rect: None,
                    snippet: snippet(&chapter.text, item.start, item.end, 40),
                }) {
                    break 'chapters;
                }
            }
        }
        results
    }
}

fn protected_epub_message() -> &'static str {
    "this ePub is protected by DRM or content encryption; the reader does not remove protection and made no decryption attempt. Open an unprotected copy instead."
}

/// What an `encryption.xml` covers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct EncryptionReport {
    covers_non_font_content: bool,
}

fn encryption_report(xml: &[u8]) -> EncryptionReport {
    let mut report = EncryptionReport::default();
    let mut reader = XmlReader::from_reader(xml);
    let mut buffer = Vec::new();
    let mut saw_encrypted_data = false;
    let mut saw_reference = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element) | Event::Empty(element)) => {
                let name = element.local_name();
                let name = name.as_ref().to_ascii_lowercase();
                if name == b"encrypteddata" {
                    saw_encrypted_data = true;
                }
                if name == b"cipherreference" {
                    saw_reference = true;
                    let mut uri: Option<String> = None;
                    for attribute in element.attributes().with_checks(false).flatten() {
                        if attribute
                            .key
                            .local_name()
                            .as_ref()
                            .eq_ignore_ascii_case(b"uri")
                            && let Ok(value) = attribute.normalized_value(XmlVersion::Implicit1_0)
                        {
                            uri = Some(value.into_owned());
                        }
                    }
                    let is_font = uri.as_deref().is_some_and(is_font_resource);
                    if !is_font {
                        report.covers_non_font_content = true;
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => {
                // Unreadable encryption metadata is treated as protected.
                report.covers_non_font_content = true;
                break;
            }
        }
        buffer.clear();
    }
    if saw_encrypted_data && !saw_reference {
        report.covers_non_font_content = true;
    }
    report
}

fn is_font_resource(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    [".otf", ".ttf", ".ttc", ".woff", ".woff2"]
        .iter()
        .any(|extension| lower.ends_with(extension) || lower.contains(&format!("{extension}?")))
}

/// Package-document facts needed to open the book.
#[derive(Debug, Default)]
struct Package {
    title: String,
    version: String,
    items: Vec<ManifestItem>,
    spine: Vec<String>,
    toc_id: Option<String>,
}

#[derive(Debug)]
struct ManifestItem {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

fn parse_container(bytes: &[u8]) -> Result<String> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element) | Event::Empty(element)) => {
                if element
                    .local_name()
                    .as_ref()
                    .eq_ignore_ascii_case(b"rootfile")
                {
                    for attribute in element.attributes().with_checks(false).flatten() {
                        if attribute.key.local_name().as_ref() == b"full-path" {
                            let value = attribute
                                .normalized_value(XmlVersion::Implicit1_0)
                                .map_err(|_| {
                                    unsupported(
                                        "the ePub container has an unreadable rootfile path",
                                    )
                                })?;
                            return Ok(value.into_owned());
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => {
                return Err(unsupported(format!(
                    "the ePub container is malformed: {err}"
                )));
            }
        }
        buffer.clear();
    }
    Err(unsupported(
        "the ePub container does not name a package document",
    ))
}

fn attribute(element: &quick_xml::events::BytesStart<'_>, name: &[u8]) -> Option<String> {
    for attribute in element.attributes().with_checks(false).flatten() {
        if attribute.key.local_name().as_ref() == name
            && let Ok(value) = attribute.normalized_value(XmlVersion::Implicit1_0)
        {
            return Some(value.into_owned());
        }
    }
    None
}

fn parse_package(bytes: &[u8]) -> Result<Package> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buffer = Vec::new();
    let mut package = Package::default();
    let mut in_title = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => {
                let name = element.local_name();
                match name.as_ref() {
                    b"package" => {
                        package.version =
                            attribute(&element, b"version").unwrap_or_else(|| "2.0".to_owned());
                    }
                    b"title" => in_title = true,
                    b"spine" => {
                        package.toc_id = attribute(&element, b"toc");
                    }
                    b"item" => {
                        package.items.push(ManifestItem {
                            id: attribute(&element, b"id").unwrap_or_default(),
                            href: attribute(&element, b"href").unwrap_or_default(),
                            media_type: attribute(&element, b"media-type").unwrap_or_default(),
                            properties: attribute(&element, b"properties").unwrap_or_default(),
                        });
                    }
                    b"itemref" => {
                        if let Some(idref) = attribute(&element, b"idref") {
                            package.spine.push(idref);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(element)) => {
                let name = element.local_name();
                match name.as_ref() {
                    b"item" => {
                        package.items.push(ManifestItem {
                            id: attribute(&element, b"id").unwrap_or_default(),
                            href: attribute(&element, b"href").unwrap_or_default(),
                            media_type: attribute(&element, b"media-type").unwrap_or_default(),
                            properties: attribute(&element, b"properties").unwrap_or_default(),
                        });
                    }
                    b"itemref" => {
                        if let Some(idref) = attribute(&element, b"idref") {
                            package.spine.push(idref);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(text)) if in_title => {
                if let Ok(text) = text.xml_content(XmlVersion::Implicit1_0) {
                    package.title.push_str(text.trim());
                }
            }
            Ok(Event::End(element)) => {
                if element.local_name().as_ref() == b"title" {
                    in_title = false;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(err) => {
                return Err(unsupported(format!(
                    "the ePub package document is malformed: {err}"
                )));
            }
        }
        buffer.clear();
    }
    if package.items.is_empty() || package.spine.is_empty() {
        return Err(unsupported(
            "the ePub package document lists no spine content",
        ));
    }
    Ok(package)
}

fn is_content_document(item: &ManifestItem) -> bool {
    matches!(
        item.media_type.as_str(),
        "application/xhtml+xml" | "text/html" | "application/xml"
    ) || item.href.to_ascii_lowercase().ends_with(".xhtml")
        || item.href.to_ascii_lowercase().ends_with(".html")
        || item.href.to_ascii_lowercase().ends_with(".htm")
}

fn parse_toc(archive: &mut Archive, package: &Package, opf_dir: &str) -> Vec<TocLink> {
    if let Some(nav) = package.items.iter().find(|item| {
        item.properties
            .split_whitespace()
            .any(|value| value == "nav")
    }) {
        let (path, _) = resolve_href(opf_dir, &nav.href);
        if let Ok(bytes) = archive.read(&path) {
            let nav_dir = parent_dir(&path);
            let mut entries = parse_nav(&bytes);
            for entry in &mut entries {
                if let Some(href) = &entry.href {
                    let (target, _) = resolve_href(&nav_dir, href);
                    entry.path = Some(target);
                }
            }
            return entries;
        }
    }
    let ncx = package.items.iter().find(|item| {
        item.media_type == "application/x-dtbncx+xml"
            || package.toc_id.as_deref() == Some(item.id.as_str())
            || item.href.to_ascii_lowercase().ends_with(".ncx")
    });
    let Some(ncx) = ncx else {
        return Vec::new();
    };
    let (path, _) = resolve_href(opf_dir, &ncx.href);
    let ncx_dir = parent_dir(&path);
    match archive.read(&path) {
        Ok(bytes) => {
            let mut entries = parse_ncx(&bytes);
            for entry in &mut entries {
                if let Some(href) = &entry.href {
                    let (target, _) = resolve_href(&ncx_dir, href);
                    entry.path = Some(target);
                }
            }
            entries
        }
        Err(_) => Vec::new(),
    }
}

/// One TOC link before path resolution.
#[derive(Debug, Clone, Default)]
struct TocLink {
    label: String,
    href: Option<String>,
    level: u32,
    path: Option<String>,
    chapter: Option<usize>,
}

fn parse_nav(bytes: &[u8]) -> Vec<TocLink> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buffer = Vec::new();
    let mut entries = Vec::new();
    let mut nav_depth = 0u32;
    let mut list_depth = 0u32;
    let mut anchor: Option<(String, String)> = None;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                b"nav" => nav_depth = nav_depth.saturating_add(1),
                b"ol" if nav_depth > 0 => list_depth = list_depth.saturating_add(1),
                b"a" if nav_depth > 0 => {
                    anchor = Some((
                        attribute(&element, b"href").unwrap_or_default(),
                        String::new(),
                    ));
                }
                _ => {}
            },
            Ok(Event::Text(text)) => {
                if let Some((_, label)) = anchor.as_mut() {
                    if let Ok(value) = text.xml_content(XmlVersion::Implicit1_0) {
                        label.push_str(&value);
                    }
                }
            }
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                b"nav" => nav_depth = nav_depth.saturating_sub(1),
                b"ol" => list_depth = list_depth.saturating_sub(1),
                b"a" => {
                    if let Some((href, label)) = anchor.take() {
                        let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !label.is_empty() {
                            entries.push(TocLink {
                                label,
                                href: Some(href),
                                level: list_depth.max(1),
                                ..TocLink::default()
                            });
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        buffer.clear();
    }
    entries
}

fn parse_ncx(bytes: &[u8]) -> Vec<TocLink> {
    let mut reader = XmlReader::from_reader(bytes);
    let mut buffer = Vec::new();
    let mut entries = Vec::new();
    let mut depth = 0u32;
    let mut labels: Vec<String> = Vec::new();
    let mut in_label = false;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => {
                let name = element.local_name();
                if name.as_ref().eq_ignore_ascii_case(b"navPoint") {
                    depth = depth.saturating_add(1);
                    labels.push(String::new());
                } else if name.as_ref().eq_ignore_ascii_case(b"navLabel") {
                    in_label = true;
                } else if name.as_ref().eq_ignore_ascii_case(b"content") {
                    append_ncx_content(&element, &labels, depth, &mut entries);
                }
            }
            Ok(Event::Empty(element))
                if element
                    .local_name()
                    .as_ref()
                    .eq_ignore_ascii_case(b"content") =>
            {
                append_ncx_content(&element, &labels, depth, &mut entries);
            }
            Ok(Event::Text(text)) => {
                if in_label {
                    if let (Some(label), Ok(value)) =
                        (labels.last_mut(), text.xml_content(XmlVersion::Implicit1_0))
                    {
                        label.push_str(&value);
                    }
                }
            }
            Ok(Event::End(element)) => {
                let name = element.local_name();
                if name.as_ref().eq_ignore_ascii_case(b"navPoint") {
                    depth = depth.saturating_sub(1);
                    labels.pop();
                } else if name.as_ref().eq_ignore_ascii_case(b"navLabel") {
                    in_label = false;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        buffer.clear();
    }
    entries
}

fn append_ncx_content(
    element: &quick_xml::events::BytesStart<'_>,
    labels: &[String],
    depth: u32,
    entries: &mut Vec<TocLink>,
) {
    let Some(src) = attribute(element, b"src") else {
        return;
    };
    let label = labels
        .last()
        .map_or("", String::as_str)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !label.is_empty() {
        entries.push(TocLink {
            label,
            href: Some(src),
            level: depth.max(1),
            ..TocLink::default()
        });
    }
}

/// Reduce one XHTML document to plain reading text.
#[must_use]
pub fn xhtml_text(bytes: &[u8]) -> String {
    let mut reader = XmlReader::from_reader(bytes);
    reader.config_mut().check_end_names = false;
    let mut buffer = Vec::new();
    let mut raw = String::new();
    let mut skip_depth = 0u32;
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(Event::Start(element)) => {
                let name = element.local_name().as_ref().to_ascii_lowercase();
                if matches!(name.as_slice(), b"head" | b"script" | b"style") {
                    skip_depth = skip_depth.saturating_add(1);
                } else if is_block(&name) {
                    raw.push('\n');
                }
            }
            Ok(Event::Empty(element)) => {
                let name = element.local_name().as_ref().to_ascii_lowercase();
                if matches!(name.as_slice(), b"br" | b"hr") {
                    raw.push('\n');
                }
            }
            Ok(Event::Text(text)) => {
                if skip_depth == 0 {
                    if let Ok(value) = text.xml_content(XmlVersion::Implicit1_0) {
                        raw.push_str(&value);
                    } else {
                        raw.push_str(&String::from_utf8_lossy(text.as_ref()));
                    }
                }
            }
            Ok(Event::CData(text)) => {
                if skip_depth == 0 {
                    raw.push_str(&String::from_utf8_lossy(text.as_ref()));
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                if skip_depth == 0 {
                    match reference.resolve_char_ref() {
                        Ok(Some(ch)) => raw.push(ch),
                        _ => {
                            if let Ok(name) = reference.decode() {
                                raw.push(match name.as_ref() {
                                    "amp" => '&',
                                    "lt" => '<',
                                    "gt" => '>',
                                    "quot" => '"',
                                    "apos" => '\'',
                                    _ => ' ',
                                });
                            }
                        }
                    }
                }
            }
            Ok(Event::End(element)) => {
                let name = element.local_name().as_ref().to_ascii_lowercase();
                if matches!(name.as_slice(), b"head" | b"script" | b"style") {
                    skip_depth = skip_depth.saturating_sub(1);
                } else if is_block(&name) {
                    raw.push('\n');
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        buffer.clear();
    }
    let normalized = normalize_text(&raw);
    truncate_chars(&normalized, MAX_CHAPTER_CHARS)
}

fn is_block(name: &[u8]) -> bool {
    matches!(
        name,
        b"p" | b"div"
            | b"br"
            | b"li"
            | b"ul"
            | b"ol"
            | b"tr"
            | b"td"
            | b"th"
            | b"table"
            | b"section"
            | b"article"
            | b"blockquote"
            | b"pre"
            | b"h1"
            | b"h2"
            | b"h3"
            | b"h4"
            | b"h5"
            | b"h6"
            | b"body"
            | b"html"
    )
}

/// Collapse whitespace, keeping paragraph breaks.
fn normalize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_break = false;
    for line in raw.split('\n') {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.is_empty() {
            if !out.is_empty() {
                pending_break = true;
            }
            continue;
        }
        if pending_break || !out.is_empty() {
            out.push('\n');
        }
        pending_break = false;
        out.push_str(&words.join(" "));
    }
    out
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

/// Split a path into its parent directory (empty for a root file).
fn parent_dir(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.to_owned())
        .unwrap_or_default()
}

/// Resolve `href` (percent-encoded, possibly relative) against a directory
/// inside the archive. Returns `(archive path, fragment)`.
fn resolve_href(base_dir: &str, href: &str) -> (String, Option<String>) {
    let (path_part, fragment) = match href.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment.to_owned())),
        None => (href, None),
    };
    let decoded = crate::links::percent_decode(path_part);
    let joined = if let Some(rest) = decoded.strip_prefix('/') {
        rest.to_owned()
    } else if base_dir.is_empty() {
        decoded
    } else {
        format!("{base_dir}/{decoded}")
    };
    (normalize_path(&joined), fragment)
}

fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::{EpubReader, normalize_path, parse_ncx, xhtml_text};
    use crate::search::SearchOptions;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;
    use std::fmt::Write as _;

    fn container() -> String {
        "<?xml version=\"1.0\"?><container xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" version=\"1.0\"><rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>".to_owned()
    }

    fn package(chapters: &[(&str, &str)], with_nav: bool) -> String {
        let mut manifest = String::new();
        let mut spine = String::new();
        if with_nav {
            manifest.push_str(
                "<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>",
            );
        }
        for (index, (href, _)) in chapters.iter().enumerate() {
            let _ = write!(
                manifest,
                "<item id=\"c{index}\" href=\"{href}\" media-type=\"application/xhtml+xml\"/>"
            );
            let _ = write!(spine, "<itemref idref=\"c{index}\"/>");
        }
        format!(
            "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"id\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Generated Book</dc:title><dc:language>en</dc:language><dc:identifier id=\"id\">fixture</dc:identifier></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"
        )
    }

    fn nav(chapters: &[(&str, &str)]) -> String {
        let mut items = String::new();
        for (href, title) in chapters {
            let _ = write!(items, "<li><a href=\"{href}\">{title}</a></li>");
        }
        format!(
            "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Nav</title></head><body><nav epub:type=\"toc\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><ol>{items}</ol></nav></body></html>"
        )
    }

    fn chapter(title: &str, body: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>{title}</title><style>p {{ color: red; }}</style></head><body><h1>{title}</h1><p>{body}</p><script>ignore me</script></body></html>"
        )
    }

    fn epub_bytes(
        chapters: &[(&str, &str, &str)],
        with_nav: bool,
        extra: &[(&str, &[u8])],
    ) -> TestResult<Vec<u8>> {
        let chapter_refs: Vec<(&str, &str)> = chapters
            .iter()
            .map(|(href, title, _)| (*href, *title))
            .collect();
        let mut owned: Vec<(String, Vec<u8>)> = vec![
            ("mimetype".to_owned(), b"application/epub+zip".to_vec()),
            (
                "META-INF/container.xml".to_owned(),
                container().into_bytes(),
            ),
            (
                "OEBPS/content.opf".to_owned(),
                package(&chapter_refs, with_nav).into_bytes(),
            ),
        ];
        if with_nav {
            owned.push((
                "OEBPS/nav.xhtml".to_owned(),
                nav(&chapter_refs).into_bytes(),
            ));
        }
        for (href, title, body) in chapters {
            owned.push((format!("OEBPS/{href}"), chapter(title, body).into_bytes()));
        }
        for (name, data) in extra {
            owned.push(((*name).to_owned(), data.to_vec()));
        }
        let borrowed: Vec<(&str, &[u8])> = owned
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice()))
            .collect();
        crate::test_support::zip_bytes_with(
            &borrowed,
            crate::test_support::FixtureCompression::Deflated,
        )
    }

    fn epub2_ncx_bytes() -> TestResult<Vec<u8>> {
        let package = "<?xml version=\"1.0\"?><package xmlns=\"http://www.idpf.org/2007/opf\" version=\"2.0\" unique-identifier=\"book-id\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Generated EPUB 2</dc:title><dc:identifier id=\"book-id\">fixture</dc:identifier></metadata><manifest><item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/><item id=\"chapter-one\" href=\"Text/one.xhtml\" media-type=\"application/xhtml+xml\"/><item id=\"chapter-two\" href=\"Text/two.xhtml\" media-type=\"application/xhtml+xml\"/></manifest><spine toc=\"ncx\"><itemref idref=\"chapter-one\"/><itemref idref=\"chapter-two\"/></spine></package>";
        let ncx = "<?xml version=\"1.0\"?><ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\"><navMap><navPoint id=\"one\" playOrder=\"1\"><navLabel><text>First chapter</text></navLabel><content src=\"Text/one.xhtml#start\"/><navPoint id=\"two\" playOrder=\"2\"><navLabel><text>Nested chapter</text></navLabel><content src=\"Text/two.xhtml#details\"/></navPoint></navPoint></navMap></ncx>";
        let one = chapter("First chapter", "The opening page has an amber lantern.");
        let two = chapter(
            "Nested chapter",
            "The nested chapter reveals a quiet harbor.",
        );
        let container = container();
        let files = [
            ("mimetype", b"application/epub+zip".as_slice()),
            ("META-INF/container.xml", container.as_bytes()),
            ("OEBPS/content.opf", package.as_bytes()),
            ("OEBPS/toc.ncx", ncx.as_bytes()),
            ("OEBPS/Text/one.xhtml", one.as_bytes()),
            ("OEBPS/Text/two.xhtml", two.as_bytes()),
        ];
        crate::test_support::zip_bytes_with(
            &files,
            crate::test_support::FixtureCompression::Deflated,
        )
    }

    #[test]
    fn opens_a_generated_epub3_with_nav() -> TestResult<()> {
        let bytes = epub_bytes(
            &[
                ("chapter1.xhtml", "One", "First chapter text."),
                ("chapter2.xhtml", "Two", "Second chapter text."),
            ],
            true,
            &[],
        )?;
        let reader = EpubReader::from_bytes(bytes, "fallback")?;
        assert_eq!(reader.title(), "Generated Book");
        assert_eq!(reader.version(), "3.0");
        assert_eq!(reader.chapter_count(), 2);
        assert!(
            reader
                .chapter_text(0)
                .is_some_and(|text| text.contains("First chapter"))
        );
        let toc = reader.toc();
        assert_eq!(toc.len(), 2);
        assert_eq!(toc[0].chapter, Some(0));
        assert_eq!(reader.chapters()[0].title, "One");
        Ok(())
    }

    #[test]
    fn opens_epub2_with_standard_nested_ncx() -> TestResult<()> {
        let reader = EpubReader::from_bytes(epub2_ncx_bytes()?, "fallback")?;
        assert_eq!(reader.title(), "Generated EPUB 2");
        assert_eq!(reader.version(), "2.0");
        assert_eq!(reader.chapter_count(), 2);
        assert_eq!(reader.chapters()[0].title, "First chapter");
        assert!(
            reader
                .chapter_text(0)
                .is_some_and(|text| text.contains("amber lantern"))
        );
        assert_eq!(
            reader
                .toc()
                .iter()
                .map(|entry| (entry.label.as_str(), entry.level, entry.chapter))
                .collect::<Vec<_>>(),
            [
                ("First chapter", 1, Some(0)),
                ("Nested chapter", 2, Some(1))
            ]
        );
        let matches = reader.search("quiet harbor", &SearchOptions::default(), 1);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches.matches()[0].page, 2);
        Ok(())
    }

    #[test]
    fn malformed_ncx_keeps_complete_entries_without_panicking() {
        let entries = parse_ncx(
            b"<ncx><navMap><navPoint><navLabel><text>Kept entry</text></navLabel><content src=\"chapter.xhtml#part\"/></navPoint><broken></ncx>",
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "Kept entry");
        assert_eq!(entries[0].href.as_deref(), Some("chapter.xhtml#part"));
    }

    #[test]
    fn opens_an_epub_without_nav_via_spine() -> TestResult<()> {
        let bytes = epub_bytes(&[("c1.xhtml", "Only", "Only chapter.")], false, &[])?;
        let reader = EpubReader::from_bytes(bytes, "fallback")?;
        assert_eq!(reader.chapter_count(), 1);
        assert!(reader.toc().is_empty());
        assert_eq!(reader.chapters()[0].title, "Chapter 1");
        Ok(())
    }

    #[test]
    fn search_options_work_across_chapters() -> TestResult<()> {
        let bytes = epub_bytes(
            &[
                ("c1.xhtml", "One", "The Needle is here."),
                ("c2.xhtml", "Two", "Another needle and NEEDLE."),
            ],
            true,
            &[],
        )?;
        let reader = EpubReader::from_bytes(bytes, "fallback")?;
        let all = reader.search("needle", &SearchOptions::default(), 1);
        assert_eq!(all.len(), 3);
        let current = reader.search(
            "needle",
            &SearchOptions {
                current_page_only: true,
                ..SearchOptions::default()
            },
            2,
        );
        assert_eq!(current.len(), 2);
        let exact = reader.search(
            "Needle",
            &SearchOptions {
                case_sensitive: true,
                ..SearchOptions::default()
            },
            1,
        );
        assert_eq!(exact.len(), 1);
        Ok(())
    }

    #[test]
    fn drm_encryption_is_rejected_without_decryption() -> TestResult<()> {
        let encryption = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#aes128-cbc\"/><enc:CipherData><enc:CipherReference URI=\"OEBPS/chapter1.xhtml\"/></enc:CipherData></enc:EncryptedData></encryption>";
        let bytes = epub_bytes(
            &[("chapter1.xhtml", "One", "Secret text.")],
            true,
            &[("META-INF/encryption.xml", encryption.as_bytes())],
        )?;
        let error = EpubReader::from_bytes(bytes, "fallback");
        assert!(error.is_err());
        let message = error
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(message.contains("protected"), "message: {message}");
        assert!(!message.to_ascii_lowercase().contains("crack"));
        Ok(())
    }

    #[test]
    fn font_obfuscation_alone_is_not_drm() -> TestResult<()> {
        let encryption = "<?xml version=\"1.0\"?><encryption xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\" xmlns:enc=\"http://www.w3.org/2001/04/xmlenc#\"><enc:EncryptedData><enc:EncryptionMethod Algorithm=\"http://www.idpf.org/2008/embedding\"/><enc:CipherData><enc:CipherReference URI=\"OEBPS/fonts/body.otf\"/></enc:CipherData></enc:EncryptedData></encryption>";
        let bytes = epub_bytes(
            &[("chapter1.xhtml", "One", "Readable text.")],
            true,
            &[("META-INF/encryption.xml", encryption.as_bytes())],
        )?;
        let reader = EpubReader::from_bytes(bytes, "fallback")?;
        assert_eq!(reader.chapter_count(), 1);
        Ok(())
    }

    #[test]
    fn rights_file_is_rejected() -> TestResult<()> {
        let bytes = epub_bytes(
            &[("chapter1.xhtml", "One", "Text.")],
            true,
            &[("META-INF/rights.xml", b"<rights/>")],
        )?;
        assert!(EpubReader::from_bytes(bytes, "fallback").is_err());
        Ok(())
    }

    #[test]
    fn not_an_epub_is_rejected() {
        assert!(EpubReader::from_bytes(b"not a zip".to_vec(), "x").is_err());
        let zip = crate::test_support::zip_bytes(&[("hello.txt", b"hi")]).unwrap_or_default();
        assert!(EpubReader::from_bytes(zip, "x").is_err());
    }

    #[test]
    fn xhtml_text_extracts_readable_content() {
        let html = b"<html><head><title>Hidden</title><style>p{}</style></head><body><h1>Heading</h1><p>Hello &amp; world</p><p>Second</p><script>bad()</script></body></html>";
        let text = xhtml_text(html);
        assert!(text.contains("Heading"));
        assert!(text.contains("Hello & world"));
        assert!(text.contains("Second"));
        assert!(!text.contains("Hidden"));
        assert!(!text.contains("bad()"));
        assert!(!text.contains("p{}"));
        assert!(text.lines().count() >= 3);
    }

    #[test]
    fn malformed_xhtml_still_yields_text() {
        let text = xhtml_text(b"<html><body><p>unclosed");
        assert!(text.contains("unclosed"));
    }

    #[test]
    fn paths_normalise_dot_segments() {
        assert_eq!(normalize_path("a/./b/../c"), "a/c");
        assert_eq!(normalize_path("/a//b"), "a/b");
        assert_eq!(normalize_path("../../x"), "x");
    }

    #[test]
    fn chapter_text_out_of_range_is_none() -> TestResult<()> {
        let bytes = epub_bytes(&[("c1.xhtml", "One", "Text.")], true, &[])?;
        let reader = EpubReader::from_bytes(bytes, "fallback")?;
        assert!(reader.chapter_text(1).is_none());
        Ok(())
    }
}
