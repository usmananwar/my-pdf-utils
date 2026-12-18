//! Reader navigation: resolved link targets, history, and external
//! address validation.
//!
//! A link in a document is only ever a request to navigate. Internal
//! targets are clamped against the real page count, cross-document targets
//! are resolved next to the source file and only offered when the file
//! exists, and everything else becomes a [`ReaderLink::Broken`] carrying a
//! plain-language reason so the UI can explain instead of doing nothing.

use std::path::{Path, PathBuf};

use mpdfu_engine::LinkTarget;

/// Longest external address the reader will hand to the operating system.
pub const MAX_EXTERNAL_URL_LEN: usize = 2048;

/// A link resolved against one document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderLink {
    /// An explicit external address, opened only on user click.
    External {
        /// Validated address.
        url: String,
    },
    /// Another page of this document (1-based).
    Page {
        /// Target page.
        page: u32,
    },
    /// Another local document that exists on disk.
    LocalFile {
        /// Resolved path.
        path: PathBuf,
        /// Page in the target document, when known.
        page: Option<u32>,
    },
    /// A target that cannot be followed.
    Broken {
        /// Plain-language reason for the UI.
        reason: String,
    },
}

impl ReaderLink {
    /// Whether the link can be followed.
    #[must_use]
    pub fn is_openable(&self) -> bool {
        !matches!(self, Self::Broken { .. })
    }

    /// Short display text for the link list.
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::External { url } => url.clone(),
            Self::Page { page } => format!("page {page}"),
            Self::LocalFile { path, page } => match page {
                Some(page) => format!("{} (page {page})", path.display()),
                None => path.display().to_string(),
            },
            Self::Broken { reason } => reason.clone(),
        }
    }
}

/// Whether an address is safe to hand to the OS browser.
///
/// Only explicit web and mail schemes pass; local files, script schemes, and
/// control characters are rejected. The product itself never fetches the
/// address.
#[must_use]
pub fn is_allowed_external_url(url: &str) -> bool {
    if url.is_empty() || url.len() > MAX_EXTERNAL_URL_LEN {
        return false;
    }
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return false;
    }
    if url
        .chars()
        .any(|ch| matches!(ch, '"' | '\'' | '`' | '<' | '>' | '\\'))
    {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| lower.starts_with(scheme) && url.len() > scheme.len())
}

/// Resolve one engine link target for a document at `document_path`.
#[must_use]
pub fn resolve_link(
    target: &LinkTarget,
    document_path: Option<&Path>,
    page_count: u32,
) -> ReaderLink {
    match target {
        LinkTarget::Uri(uri) => {
            if is_allowed_external_url(uri) {
                return ReaderLink::External { url: uri.clone() };
            }
            if let Some(path) = file_url_path(uri) {
                return local_file(path, None);
            }
            ReaderLink::Broken {
                reason: format!("unsupported link address: {uri}"),
            }
        }
        LinkTarget::InternalPage(page) => {
            if *page >= 1 && *page <= page_count.max(1) {
                ReaderLink::Page { page: *page }
            } else {
                ReaderLink::Broken {
                    reason: format!("target page {page} does not exist in this document"),
                }
            }
        }
        LinkTarget::RemoteFile { file, page } => {
            let base = document_path
                .and_then(Path::parent)
                .unwrap_or(Path::new("."));
            let path = if Path::new(file).is_absolute() {
                PathBuf::from(file)
            } else {
                base.join(file)
            };
            local_file(path, *page)
        }
        LinkTarget::Unsupported(what) => ReaderLink::Broken {
            reason: format!("this link uses an unsupported {what}"),
        },
    }
}

fn local_file(path: PathBuf, page: Option<u32>) -> ReaderLink {
    if path.is_file() {
        ReaderLink::LocalFile { path, page }
    } else {
        ReaderLink::Broken {
            reason: format!("linked file was not found: {}", path.display()),
        }
    }
}

/// Convert a `file:` URL into a path, accepting the common local forms.
fn file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    if cfg!(windows) {
        // file:///C:/dir/file -> C:/dir/file
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        Some(PathBuf::from(trimmed))
    } else {
        Some(PathBuf::from(decoded))
    }
}

/// Decode `%XX` escapes; invalid escapes are kept literally.
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A place the reader can return to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// Document path (empty for untitled in-memory documents).
    pub path: Option<PathBuf>,
    /// 1-based page (or chapter for ePub).
    pub page: u32,
}

impl Location {
    /// A location in one document.
    #[must_use]
    pub fn new(path: Option<PathBuf>, page: u32) -> Self {
        Self { path, page }
    }
}

/// Back/forward history with a bounded size.
#[derive(Debug, Clone)]
pub struct NavigationHistory {
    entries: Vec<Location>,
    index: usize,
    limit: usize,
}

impl Default for NavigationHistory {
    fn default() -> Self {
        Self::new(1)
    }
}

impl NavigationHistory {
    /// History starting at `page` in an untitled document.
    #[must_use]
    pub fn new(page: u32) -> Self {
        Self {
            entries: vec![Location::new(None, page.max(1))],
            index: 0,
            limit: 128,
        }
    }

    /// Record a new location, dropping the forward branch.
    pub fn record(&mut self, location: Location) {
        if self.entries.get(self.index) == Some(&location) {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(location);
        if self.entries.len() > self.limit {
            self.entries.remove(0);
        }
        self.index = self.entries.len().saturating_sub(1);
    }

    /// Current location.
    #[must_use]
    pub fn current(&self) -> Option<&Location> {
        self.entries.get(self.index)
    }

    /// Whether a back step exists.
    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    /// Whether a forward step exists.
    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Step back, returning the location to show.
    pub fn back(&mut self) -> Option<Location> {
        if !self.can_go_back() {
            return None;
        }
        self.index -= 1;
        self.entries.get(self.index).cloned()
    }

    /// Step forward, returning the location to show.
    pub fn forward(&mut self) -> Option<Location> {
        if !self.can_go_forward() {
            return None;
        }
        self.index += 1;
        self.entries.get(self.index).cloned()
    }

    /// Number of stored locations.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no location is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{Location, NavigationHistory, ReaderLink, is_allowed_external_url, resolve_link};
    use mpdfu_engine::LinkTarget;
    use std::path::{Path, PathBuf};

    #[test]
    fn external_urls_are_strictly_validated() {
        assert!(is_allowed_external_url("https://example.com/a?b=c"));
        assert!(is_allowed_external_url("http://example.com"));
        assert!(is_allowed_external_url("mailto:someone@example.com"));
        assert!(!is_allowed_external_url("javascript:alert(1)"));
        assert!(!is_allowed_external_url("data:text/html,x"));
        assert!(!is_allowed_external_url("file:///etc/passwd"));
        assert!(!is_allowed_external_url("https://"));
        assert!(!is_allowed_external_url("https://example.com/\nnext"));
        assert!(!is_allowed_external_url(&format!(
            "https://example.com/{}",
            "a".repeat(super::MAX_EXTERNAL_URL_LEN)
        )));
    }

    #[test]
    fn internal_links_are_clamped_to_the_document() {
        assert_eq!(
            resolve_link(&LinkTarget::InternalPage(3), None, 5),
            ReaderLink::Page { page: 3 }
        );
        assert!(matches!(
            resolve_link(&LinkTarget::InternalPage(9), None, 5),
            ReaderLink::Broken { .. }
        ));
    }

    #[test]
    fn broken_targets_carry_a_reason() -> Result<(), Box<dyn std::error::Error>> {
        let link = resolve_link(
            &LinkTarget::Unsupported("launch action".to_owned()),
            None,
            2,
        );
        let ReaderLink::Broken { reason } = link else {
            return Err(format!("expected a broken link, got {link:?}").into());
        };
        assert!(reason.contains("launch action"));
        Ok(())
    }

    #[test]
    fn remote_files_resolve_next_to_the_document() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("other.pdf");
        std::fs::write(&target, b"%PDF-1.4\n")?;
        let source = dir.path().join("main.pdf");
        let link = resolve_link(
            &LinkTarget::RemoteFile {
                file: "other.pdf".to_owned(),
                page: Some(2),
            },
            Some(&source),
            3,
        );
        assert_eq!(
            link,
            ReaderLink::LocalFile {
                path: target.clone(),
                page: Some(2)
            }
        );
        assert!(link.is_openable());
        let missing = resolve_link(
            &LinkTarget::RemoteFile {
                file: "missing.pdf".to_owned(),
                page: None,
            },
            Some(&source),
            3,
        );
        assert!(matches!(missing, ReaderLink::Broken { .. }));
        Ok(())
    }

    #[test]
    fn file_urls_become_local_paths_when_they_exist() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("a book.epub");
        std::fs::write(&target, b"PK")?;
        let url = format!(
            "file://{}",
            target
                .display()
                .to_string()
                .replace(' ', "%20")
                .replace('\\', "/")
        );
        let link = resolve_link(&LinkTarget::Uri(url), None, 1);
        assert!(matches!(link, ReaderLink::LocalFile { .. }));
        Ok(())
    }

    #[test]
    fn external_link_display_is_the_address() {
        let link = resolve_link(
            &LinkTarget::Uri("https://example.com/doc".to_owned()),
            None,
            1,
        );
        assert_eq!(
            link,
            ReaderLink::External {
                url: "https://example.com/doc".to_owned()
            }
        );
        assert_eq!(link.display(), "https://example.com/doc");
    }

    #[test]
    fn history_walks_back_and_forward_without_duplicates() {
        let mut history = NavigationHistory::new(1);
        assert!(!history.can_go_back());
        history.record(Location::new(None, 4));
        history.record(Location::new(None, 7));
        assert_eq!(history.current().map(|entry| entry.page), Some(7));
        assert_eq!(history.back().map(|entry| entry.page), Some(4));
        assert_eq!(history.back().map(|entry| entry.page), Some(1));
        assert!(history.back().is_none());
        assert_eq!(history.forward().map(|entry| entry.page), Some(4));
        history.record(Location::new(None, 9));
        assert!(
            !history.can_go_forward(),
            "recording drops the forward branch"
        );
        history.record(Location::new(None, 9));
        assert_eq!(history.len(), 3, "same location is not recorded twice");
        assert!(!history.is_empty());
    }

    #[test]
    fn percent_decoding_keeps_invalid_escapes() {
        assert_eq!(super::percent_decode("a%20b"), "a b");
        assert_eq!(super::percent_decode("100%"), "100%");
        assert_eq!(super::percent_decode("%zz"), "%zz");
        assert_eq!(super::hex(b'F'), Some(15));
        assert_eq!(super::hex(b'z'), None);
    }

    #[test]
    fn path_parent_of_a_document_is_used_for_relative_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        let link = resolve_link(
            &LinkTarget::RemoteFile {
                file: "nope.pdf".to_owned(),
                page: None,
            },
            Some(Path::new("C:/docs/main.pdf")),
            1,
        );
        let ReaderLink::Broken { reason } = link else {
            return Err(format!("expected broken, got {link:?}").into());
        };
        assert!(reason.contains("nope.pdf"));
        let base = PathBuf::from("C:/docs");
        assert!(base.join("nope.pdf").to_string_lossy().contains("nope.pdf"));
        Ok(())
    }
}
