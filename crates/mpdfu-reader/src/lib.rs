//! Reader domain: viewing, navigation, search, links, printing, and session
//! restore for PDF, ePub, and comic documents.
//!
//! The domain owns toolkit-independent models and controllers; the GUI
//! (`mpdfu-gui`) renders them and the shell aggregates [`REGISTRATION`].
//! This crate depends only on `mpdfu-engine` and `mpdfu-runtime`.
//!
//! Supported inputs (all local, all offline):
//!
//! - **PDF 1.0-2.0** through the shared engine, including password-protected
//!   files (the caller supplies the password; nothing is stored).
//! - **Unprotected reflowable ePub** (EPUB 3 with common EPUB 2 support):
//!   chapter/TOC navigation, reading text, and search. DRM-protected books
//!   are rejected with a clear message and no decryption attempt.
//! - **CBZ comics** (ZIP archives of images) and **CBR comics** (RAR 4/RAR 5)
//!   in natural page order. CBR is read through a separate bsdtar/libarchive
//!   helper (BSD-2-Clause) that streams one page at a time to stdout; nothing
//!   is extracted to disk, and protected archives are refused without any
//!   password attempt.
//!
//! Rendering is bounded by the engine's size caps; thumbnails are generated
//! in small batches so large documents never block on all pages at once.
//! Printing prepares a page-ranged PDF and hands it to the OS print path;
//! external links are opened in the OS browser only on an explicit click.
//!
//! See `docs/reader.md` for the user-facing guide and limits.

pub mod cbr;
pub mod comic;
pub mod controller;
pub mod document;
pub mod epub;
pub mod format;
pub mod links;
pub mod outline;
pub mod pdf;
pub mod platform;
pub mod print;
pub mod search;
pub mod session;
pub mod thumbnails;
pub mod view;

mod archive;

#[cfg(test)]
mod test_support;

pub use comic::ComicReader;
pub use controller::{
    LinkOutcome, OpenOutcome, PasswordPrompt, ReaderController, ReaderSession, THUMBNAIL_BATCH,
    THUMBNAIL_DPI,
};
pub use document::ReaderDocument;
pub use epub::{EpubChapter, EpubReader, EpubTocEntry, xhtml_text};
pub use format::{ReaderFormat, detect_format, format_from_extension};
pub use links::{Location, NavigationHistory, ReaderLink, is_allowed_external_url, resolve_link};
pub use mpdfu_engine::{LinkTarget, PageLink, PageTextLine};
pub use outline::{OutlineNode, OutlineTree};
pub use pdf::{PdfReader, ResolvedLink};
pub use platform::{CommandSpec, Platform, open_external, print_command};
pub use print::{
    MAX_PRINT_PAGES, PageRange, PreparedPrint, PrintOrientation, PrintPaper, PrintPlan,
    PrintTicket, prepare_pdf, write_print_file,
};
pub use search::{MAX_SEARCH_MATCHES, SearchMatch, SearchOptions, SearchResults, find_matches};
pub use session::{
    MAX_SESSION_TABS, ReaderSettings, ReaderTabState, SESSION_FILE_NAME, SessionStore,
};
pub use thumbnails::ThumbnailModel;
pub use view::{LayoutMode, ViewRotation, ViewState, ZoomMode, effective_zoom};

use mpdfu_runtime::{DomainRegistration, ScreenSpec};

/// CLI verbs registered by this domain (none: the reader is GUI-only).
pub const COMMANDS: &[mpdfu_runtime::CommandSpec] = &[];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "reader",
    title: "Reader",
    about: "View PDF, ePub, CBZ, and CBR comics with search, links, and printing",
}];

/// Registration consumed by the GUI frontend.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "reader",
    commands: COMMANDS,
    screens: SCREENS,
};

#[cfg(test)]
mod tests {
    use super::{COMMANDS, REGISTRATION, SCREENS};

    #[test]
    fn registration_declares_the_reader_screen() {
        assert_eq!(REGISTRATION.domain, "reader");
        assert_eq!(REGISTRATION.screens, SCREENS);
        assert_eq!(REGISTRATION.commands, COMMANDS);
        assert_eq!(SCREENS.len(), 1);
        assert_eq!(SCREENS[0].id, "reader");
        assert!(SCREENS[0].about.contains("PDF"));
    }
}
