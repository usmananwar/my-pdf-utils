//! GUI-facing reader controller: one live session per workspace tab plus
//! the persisted session snapshot.
//!
//! The controller is toolkit-independent. The GUI keys sessions by its tab
//! id (a `u64` here so this crate does not depend on the frontend), and asks
//! it to open files, navigate, search, render thumbnails, and produce a
//! snapshot for the settings file. Opening never blocks on anything but the
//! file itself, and every page render is bounded by the engine's size caps.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use mpdfu_engine::RenderedPage;
use mpdfu_runtime::MpdfuError;
use mpdfu_runtime::error::PasswordReason;

use crate::document::ReaderDocument;
use crate::links::{Location, NavigationHistory, ReaderLink};
use crate::outline::OutlineTree;
use crate::pdf::ResolvedLink;
use crate::search::{SearchOptions, SearchResults};
use crate::session::{ReaderSettings, ReaderTabState};
use crate::thumbnails::ThumbnailModel;
use crate::view::{LayoutMode, ViewState, ZoomMode};

/// Low resolution used for sidebar thumbnails.
pub const THUMBNAIL_DPI: f64 = 24.0;
/// Default number of thumbnails rendered per batch.
pub const THUMBNAIL_BATCH: usize = 2;

/// Password prompt state for a protected PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordPrompt {
    /// Whether a password was already tried and rejected.
    pub incorrect: bool,
}

/// Result of an open attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenOutcome {
    /// The document is ready.
    Opened,
    /// A password is needed (or the last one was wrong).
    PasswordRequired {
        /// Whether a previous password failed.
        incorrect: bool,
    },
    /// Opening failed for another reason; the message is user-facing.
    Failed {
        /// Plain-language explanation.
        message: String,
    },
}

/// What following a link asks the frontend to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome {
    /// Jumped inside this document.
    Page(u32),
    /// Open another local document.
    LocalFile {
        /// Resolved path.
        path: PathBuf,
        /// Target page, when known.
        page: Option<u32>,
    },
    /// Hand this address to the OS browser (explicit click only).
    External {
        /// Validated address.
        url: String,
    },
    /// Nothing happened; the reason is shown by the UI.
    Broken {
        /// Plain-language reason.
        reason: String,
    },
}

/// One open document in a tab.
#[derive(Debug)]
pub struct ReaderSession {
    path: PathBuf,
    document: Option<ReaderDocument>,
    view: ViewState,
    search_query: String,
    search_options: SearchOptions,
    search_results: SearchResults,
    outline: OutlineTree,
    collapsed: BTreeSet<usize>,
    links: Vec<ResolvedLink>,
    history: NavigationHistory,
    thumbnails: ThumbnailModel,
    error: Option<String>,
    password: Option<PasswordPrompt>,
    restore: Option<ReaderTabState>,
}

impl ReaderSession {
    /// A session for `path`, not yet opened.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            view: ViewState::new(0),
            path,
            document: None,
            search_query: String::new(),
            search_options: SearchOptions::default(),
            search_results: SearchResults::new(),
            outline: OutlineTree::default(),
            collapsed: BTreeSet::new(),
            links: Vec::new(),
            history: NavigationHistory::new(1),
            thumbnails: ThumbnailModel::new(0),
            error: None,
            password: None,
            restore: None,
        }
    }

    /// Remember presentation to apply after a successful open (session
    /// restore).
    pub fn set_restore(&mut self, state: Option<ReaderTabState>) {
        self.restore = state;
    }

    /// Document path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The opened document, if any.
    #[must_use]
    pub fn document(&self) -> Option<&ReaderDocument> {
        self.document.as_ref()
    }

    /// The opened document for format-specific work (comic image bytes).
    pub fn document_mut(&mut self) -> Option<&mut ReaderDocument> {
        self.document.as_mut()
    }

    /// Whether a document is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.document.is_some()
    }

    /// View state.
    #[must_use]
    pub fn view(&self) -> &ViewState {
        &self.view
    }

    /// View state for toolbar changes.
    pub fn view_mut(&mut self) -> &mut ViewState {
        &mut self.view
    }

    /// Outline tree.
    #[must_use]
    pub fn outline(&self) -> &OutlineTree {
        &self.outline
    }

    /// Collapsed outline branches (mutable through [`Self::toggle_outline`]).
    #[must_use]
    pub fn collapsed(&self) -> &BTreeSet<usize> {
        &self.collapsed
    }

    /// Expand or collapse one outline branch.
    pub fn toggle_outline(&mut self, node: usize) {
        if !self.collapsed.remove(&node) {
            self.collapsed.insert(node);
        }
    }

    /// Links on the current page.
    #[must_use]
    pub fn links(&self) -> &[ResolvedLink] {
        &self.links
    }

    /// Current search text.
    #[must_use]
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Mutable search text (run [`Self::run_search`] afterwards).
    pub fn search_query_mut(&mut self) -> &mut String {
        &mut self.search_query
    }

    /// Current search options.
    #[must_use]
    pub fn search_options(&self) -> &SearchOptions {
        &self.search_options
    }

    /// Mutable search options (run [`Self::run_search`] afterwards).
    pub fn search_options_mut(&mut self) -> &mut SearchOptions {
        &mut self.search_options
    }

    /// Last search results.
    #[must_use]
    pub fn search_results(&self) -> &SearchResults {
        &self.search_results
    }

    /// Navigation history.
    #[must_use]
    pub fn history(&self) -> &NavigationHistory {
        &self.history
    }

    /// Thumbnail bookkeeping.
    #[must_use]
    pub fn thumbnails(&self) -> &ThumbnailModel {
        &self.thumbnails
    }

    /// Thumbnail bookkeeping for the panel's visible range.
    pub fn thumbnails_mut(&mut self) -> &mut ThumbnailModel {
        &mut self.thumbnails
    }

    /// Last open error, if any.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Password prompt state, if the last open needed a password.
    #[must_use]
    pub fn password_prompt(&self) -> Option<PasswordPrompt> {
        self.password
    }

    /// Number of reading units.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.document.as_ref().map_or(0, ReaderDocument::page_count)
    }

    /// Page size in points for paged documents.
    #[must_use]
    pub fn page_size(&self) -> Option<(f64, f64)> {
        self.document
            .as_ref()
            .and_then(|document| document.page_size(self.view.page()))
    }

    /// Open (or retry) with an optional password. The password is never
    /// stored in the session.
    pub fn open(&mut self, password: Option<&str>) -> OpenOutcome {
        match ReaderDocument::open(&self.path, password) {
            Ok(document) => {
                let page_count = document.page_count();
                self.outline = document.outline();
                self.thumbnails = ThumbnailModel::new(page_count);
                self.view = ViewState::new(page_count);
                self.search_results = SearchResults::new();
                self.history = NavigationHistory::new(1);
                if let Some(restore) = self.restore.take() {
                    self.view.set_page(restore.page);
                    self.view.set_zoom(restore.zoom);
                    self.view.set_layout(restore.layout);
                    while self.view.rotation() != restore.rotation {
                        self.view.rotate_cw();
                    }
                }
                self.document = Some(document);
                self.refresh_links();
                self.error = None;
                self.password = None;
                OpenOutcome::Opened
            }
            Err(error) => {
                let prompt = match &error {
                    MpdfuError::Password { reason, .. } => Some(PasswordPrompt {
                        incorrect: *reason == PasswordReason::Incorrect,
                    }),
                    _ => None,
                };
                self.error = Some(error.to_string());
                self.password = prompt;
                match prompt {
                    Some(prompt) => OpenOutcome::PasswordRequired {
                        incorrect: prompt.incorrect,
                    },
                    None => OpenOutcome::Failed {
                        message: error.to_string(),
                    },
                }
            }
        }
    }

    /// Jump to a page (recorded in history).
    pub fn go_to_page(&mut self, page: usize) {
        self.view.set_page(page);
        self.record_location();
        self.refresh_links();
    }

    /// Next page without a history entry.
    pub fn next_page(&mut self) -> bool {
        let changed = self.view.next_page();
        if changed {
            self.refresh_links();
        }
        changed
    }

    /// Previous page without a history entry.
    pub fn previous_page(&mut self) -> bool {
        let changed = self.view.previous_page();
        if changed {
            self.refresh_links();
        }
        changed
    }

    /// Rotate the view clockwise (view only).
    pub fn rotate_cw(&mut self) {
        self.view.rotate_cw();
    }

    /// Rotate the view counter-clockwise (view only).
    pub fn rotate_ccw(&mut self) {
        self.view.rotate_ccw();
    }

    /// Change zoom mode.
    pub fn set_zoom(&mut self, zoom: ZoomMode) {
        self.view.set_zoom(zoom);
    }

    /// Step the zoom up from the resolved factor.
    pub fn zoom_in(&mut self, effective: f32) {
        self.view.zoom_in(effective);
    }

    /// Step the zoom down from the resolved factor.
    pub fn zoom_out(&mut self, effective: f32) {
        self.view.zoom_out(effective);
    }

    /// Change layout while keeping the position.
    pub fn set_layout(&mut self, layout: LayoutMode) {
        self.view.set_layout(layout);
    }

    /// Re-read links for the current page.
    pub fn refresh_links(&mut self) {
        let page = self.view.page();
        self.links = self
            .document
            .as_ref()
            .map(|document| document.links(page))
            .unwrap_or_default();
    }

    fn record_location(&mut self) {
        let page = u32::try_from(self.view.page()).unwrap_or(u32::MAX);
        self.history
            .record(Location::new(Some(self.path.clone()), page));
    }

    /// Search with the current query and options.
    pub fn run_search(&mut self) {
        let Some(document) = self.document.as_ref() else {
            return;
        };
        self.search_results =
            document.search(&self.search_query, &self.search_options, self.view.page());
    }

    /// Select the next search match and jump to it.
    pub fn search_next(&mut self) -> Option<u32> {
        let page = self.search_results.next_match().map(|item| item.page)?;
        self.jump_to_search_page(page);
        Some(page)
    }

    /// Select the previous search match and jump to it.
    pub fn search_previous(&mut self) -> Option<u32> {
        let page = self.search_results.previous_match().map(|item| item.page)?;
        self.jump_to_search_page(page);
        Some(page)
    }

    fn jump_to_search_page(&mut self, page: u32) {
        if let Ok(page) = usize::try_from(page) {
            if page != self.view.page() {
                self.go_to_page(page);
            }
        }
    }

    /// Follow a link from [`Self::links`].
    pub fn follow_link(&mut self, index: usize) -> LinkOutcome {
        let Some(link) = self.links.get(index).map(|link| link.link.clone()) else {
            return LinkOutcome::Broken {
                reason: "the link no longer exists on this page".to_owned(),
            };
        };
        match link {
            ReaderLink::Page { page } => {
                if let Ok(page) = usize::try_from(page) {
                    self.go_to_page(page);
                }
                LinkOutcome::Page(page)
            }
            ReaderLink::LocalFile { path, page } => LinkOutcome::LocalFile { path, page },
            ReaderLink::External { url } => LinkOutcome::External { url },
            ReaderLink::Broken { reason } => LinkOutcome::Broken { reason },
        }
    }

    /// Step back in history.
    pub fn back(&mut self) -> Option<Location> {
        let location = self.history.back()?;
        self.apply_location(&location);
        Some(location)
    }

    /// Step forward in history.
    pub fn forward(&mut self) -> Option<Location> {
        let location = self.history.forward()?;
        self.apply_location(&location);
        Some(location)
    }

    fn apply_location(&mut self, location: &Location) {
        if let Ok(page) = usize::try_from(location.page) {
            self.view.set_page(page);
            self.refresh_links();
        }
    }

    /// Ask the thumbnail model for the next bounded batch of pages.
    pub fn thumbnail_batch(&mut self) -> Vec<u32> {
        self.thumbnails.request(THUMBNAIL_BATCH)
    }

    /// Render one thumbnail at low resolution and record the result.
    ///
    /// Returns `None` for non-paged documents or render failures (failures
    /// are recorded so the model does not retry forever).
    pub fn render_thumbnail(&mut self, page: u32) -> Option<RenderedPage> {
        let rendered = self.document.as_ref().and_then(|document| {
            usize::try_from(page)
                .ok()
                .and_then(|page| document.render_page(page, THUMBNAIL_DPI).ok())
        });
        if let Some(rendered) = rendered {
            self.thumbnails.mark_ready(page);
            Some(rendered)
        } else {
            self.thumbnails.mark_failed(page);
            None
        }
    }

    /// Snapshot of this tab for session restore.
    #[must_use]
    pub fn snapshot(&self) -> ReaderTabState {
        ReaderTabState {
            path: self.path.clone(),
            page: self.view.page(),
            zoom: self.view.zoom_mode(),
            rotation: self.view.rotation(),
            layout: self.view.layout(),
        }
    }
}

/// Settings plus one session per open workspace tab.
#[derive(Debug)]
pub struct ReaderController {
    sessions: BTreeMap<u64, ReaderSession>,
    settings: ReaderSettings,
    dirty: bool,
}

impl ReaderController {
    /// Controller starting from a persisted snapshot.
    #[must_use]
    pub fn new(settings: ReaderSettings) -> Self {
        Self {
            sessions: BTreeMap::new(),
            settings: settings.sanitized(),
            dirty: false,
        }
    }

    /// Persisted settings (restore toggle and last tabs).
    #[must_use]
    pub fn settings(&self) -> &ReaderSettings {
        &self.settings
    }

    /// Whether the snapshot changed since it was last taken.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Turn session restore on or off.
    pub fn set_restore_enabled(&mut self, enabled: bool) {
        if self.settings.restore_enabled != enabled {
            self.settings.restore_enabled = enabled;
            self.dirty = true;
        }
    }

    /// Forget remembered tabs.
    pub fn clear_session(&mut self) {
        self.settings.tabs.clear();
        self.settings.active = None;
        self.dirty = true;
    }

    /// Paths the last session had open, for restore.
    #[must_use]
    pub fn restore_paths(&self) -> Vec<PathBuf> {
        if self.settings.restore_enabled {
            self.settings.paths()
        } else {
            Vec::new()
        }
    }

    /// Open a document for a workspace tab, applying remembered state when
    /// the path is in the session snapshot.
    pub fn open_for_tab(&mut self, tab: u64, path: &Path, password: Option<&str>) -> OpenOutcome {
        let entry = self
            .sessions
            .entry(tab)
            .or_insert_with(|| ReaderSession::new(path));
        if entry.path() != path {
            *entry = ReaderSession::new(path);
        }
        if !entry.is_open() {
            entry.set_restore(self.settings.tab_for(path).cloned());
        }
        let outcome = entry.open(password);
        if outcome == OpenOutcome::Opened {
            self.dirty = true;
        }
        outcome
    }

    /// Session of one tab.
    #[must_use]
    pub fn session(&self, tab: u64) -> Option<&ReaderSession> {
        self.sessions.get(&tab)
    }

    /// Session of one tab for interaction.
    pub fn session_mut(&mut self, tab: u64) -> Option<&mut ReaderSession> {
        self.sessions.get_mut(&tab)
    }

    /// Drop a closed tab's session.
    pub fn close_tab(&mut self, tab: u64) -> bool {
        let removed = self.sessions.remove(&tab).is_some();
        if removed {
            self.dirty = true;
        }
        removed
    }

    /// Build the snapshot to persist, marking this controller clean.
    ///
    /// Remembered tabs that were not reopened this run stay remembered (as
    /// long as their file still exists), live sessions replace their old
    /// entries, and the active tab is recorded by index.
    pub fn take_snapshot(&mut self, active_tab: Option<u64>) -> ReaderSettings {
        let active_path = active_tab
            .and_then(|tab| self.sessions.get(&tab))
            .filter(|session| session.is_open())
            .map(|session| session.path.clone());
        let mut tabs: Vec<ReaderTabState> = Vec::new();
        let mut active = None;
        for remembered in &self.settings.tabs {
            let live = self
                .sessions
                .values()
                .find(|session| session.is_open() && session.path() == remembered.path);
            match live {
                Some(session) => {
                    if active_path.as_deref() == Some(session.path()) {
                        active = Some(tabs.len());
                    }
                    tabs.push(session.snapshot());
                }
                None => {
                    if remembered.path.is_file() {
                        tabs.push(remembered.clone());
                    }
                }
            }
        }
        for (tab, session) in &self.sessions {
            if !session.is_open() || tabs.iter().any(|entry| entry.path == session.path()) {
                continue;
            }
            if Some(*tab) == active_tab {
                active = Some(tabs.len());
            }
            tabs.push(session.snapshot());
        }
        tabs.truncate(crate::session::MAX_SESSION_TABS);
        self.settings.tabs = tabs;
        self.settings.active = active;
        self.settings.version = crate::session::SESSION_VERSION;
        self.dirty = false;
        self.settings.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{LinkOutcome, OpenOutcome, ReaderController, ReaderSession, THUMBNAIL_BATCH};
    use crate::search::SearchOptions;
    use crate::session::ReaderSettings;
    use crate::view::{LayoutMode, ViewRotation, ZoomMode};
    use std::path::PathBuf;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn write_pdf(dir: &std::path::Path, name: &str) -> TestResult<PathBuf> {
        let mut doc = crate::test_support::outline_document()?;
        let bytes = doc.to_bytes()?;
        let path = dir.join(name);
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    #[test]
    fn opens_navigates_and_rotates_without_touching_the_file() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path(), "doc.pdf")?;
        let before = std::fs::read(&path)?;
        let mut session = ReaderSession::new(&path);
        assert_eq!(session.open(None), OpenOutcome::Opened);
        assert!(session.is_open());
        assert_eq!(session.page_count(), 2);
        assert!(session.next_page());
        assert_eq!(session.view().page(), 2);
        assert!(!session.next_page());
        assert!(session.previous_page());
        session.rotate_cw();
        session.set_zoom(ZoomMode::FitWidth);
        session.set_layout(LayoutMode::Continuous);
        assert_eq!(session.view().rotation(), ViewRotation::Cw90);
        assert_eq!(
            std::fs::read(&path)?,
            before,
            "viewing must not modify the file"
        );
        assert!(session.page_size().is_some());
        Ok(())
    }

    #[test]
    fn opens_a_cbr_comic_and_navigates_its_pages() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("comic.cbr");
        std::fs::write(&path, crate::test_support::rar4_fixture()?)?;
        let mut session = ReaderSession::new(&path);
        assert_eq!(session.open(None), OpenOutcome::Opened);
        assert_eq!(session.page_count(), 3);
        assert!(session.next_page());
        assert_eq!(session.view().page(), 2);
        let bytes = session
            .document_mut()
            .and_then(|document| document.comic_page_bytes(1).ok())
            .ok_or("expected a decoded comic page")?;
        assert!(!bytes.is_empty());
        Ok(())
    }

    #[test]
    fn password_prompt_progresses_required_wrong_then_ok() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let mut doc = crate::test_support::text_document(&["protected"])?;
        let bytes = crate::test_support::encrypted_bytes(&mut doc, "correct-horse")?;
        let path = dir.path().join("protected.pdf");
        std::fs::write(&path, bytes)?;
        let mut session = ReaderSession::new(&path);
        assert_eq!(
            session.open(None),
            OpenOutcome::PasswordRequired { incorrect: false }
        );
        assert_eq!(
            session.open(Some("wrong")),
            OpenOutcome::PasswordRequired { incorrect: true }
        );
        assert!(
            session
                .password_prompt()
                .is_some_and(|prompt| prompt.incorrect)
        );
        assert_eq!(session.open(Some("correct-horse")), OpenOutcome::Opened);
        assert!(session.password_prompt().is_none());
        assert!(session.error().is_none());
        Ok(())
    }

    #[test]
    fn search_honours_options_and_navigates_matches() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path(), "doc.pdf")?;
        let mut session = ReaderSession::new(&path);
        assert_eq!(session.open(None), OpenOutcome::Opened);
        session.search_query_mut().push_str("page");
        *session.search_options_mut() = SearchOptions::default();
        session.run_search();
        assert_eq!(session.search_results().len(), 2);
        assert_eq!(session.search_next(), Some(2));
        assert_eq!(session.view().page(), 2);
        assert_eq!(session.search_previous(), Some(1));
        assert_eq!(session.view().page(), 1);
        *session.search_options_mut() = SearchOptions {
            case_sensitive: true,
            ..SearchOptions::default()
        };
        session.search_query_mut().clear();
        session.search_query_mut().push_str("PAGE");
        session.run_search();
        assert_eq!(session.search_results().len(), 0);
        Ok(())
    }

    #[test]
    fn links_navigate_internally_and_report_external_targets() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path(), "doc.pdf")?;
        let mut session = ReaderSession::new(&path);
        assert_eq!(session.open(None), OpenOutcome::Opened);
        assert!(!session.links().is_empty());
        let outcomes: Vec<LinkOutcome> = (0..session.links().len())
            .map(|index| session.follow_link(index))
            .collect();
        assert!(
            outcomes
                .iter()
                .any(|outcome| matches!(outcome, LinkOutcome::Page(2)))
        );
        assert!(outcomes.iter().any(|outcome| matches!(outcome, LinkOutcome::External { url } if url.starts_with("https://"))));
        assert_eq!(session.view().page(), 2);
        assert!(session.history().can_go_back());
        let back = session.back();
        assert_eq!(back.map(|location| location.page), Some(1));
        assert_eq!(session.view().page(), 1);
        assert!(session.forward().is_some());
        assert!(matches!(
            session.follow_link(999),
            LinkOutcome::Broken { .. }
        ));
        Ok(())
    }

    #[test]
    fn thumbnail_batches_are_bounded() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path(), "doc.pdf")?;
        let mut session = ReaderSession::new(&path);
        assert_eq!(session.open(None), OpenOutcome::Opened);
        let batch = session.thumbnail_batch();
        assert_eq!(batch.len(), THUMBNAIL_BATCH.min(2));
        for page in batch {
            assert!(session.render_thumbnail(page).is_some());
        }
        assert!(session.thumbnails().ready_count() >= 1);
        Ok(())
    }

    #[test]
    fn thumbnails_stay_bounded_on_a_2000_page_document() -> TestResult<()> {
        let texts: Vec<String> = (1..=2000).map(|index| format!("page {index}")).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let document = crate::test_support::text_document(&refs)?;
        let reader = crate::pdf::PdfReader::from_document(document);
        assert_eq!(reader.page_count(), 2000);
        let mut model = crate::thumbnails::ThumbnailModel::new(2000);
        model.set_visible(999, 1009);
        let batch = model.request(THUMBNAIL_BATCH);
        assert_eq!(batch, vec![999, 1000], "only the visible pages, bounded");
        for page in batch {
            let rendered = reader.render(page, super::THUMBNAIL_DPI)?;
            assert!(rendered.pixel_count() > 0);
            model.mark_ready(page);
        }
        assert!(model.progress() < 0.01, "two of two thousand pages");
        let next = model.request(THUMBNAIL_BATCH);
        assert_eq!(next, vec![1001, 1002]);
        assert!(!model.is_complete());
        Ok(())
    }

    #[test]
    fn session_restore_reapplies_page_zoom_rotation_and_layout() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path(), "doc.pdf")?;
        let mut settings = ReaderSettings::default();
        let mut tab = crate::session::ReaderTabState::new(&path);
        tab.page = 2;
        tab.zoom = ZoomMode::Percent(200);
        tab.rotation = ViewRotation::Cw180;
        tab.layout = LayoutMode::Fullscreen;
        settings.tabs.push(tab);
        settings.active = Some(0);
        let mut controller = ReaderController::new(settings);
        assert_eq!(controller.open_for_tab(7, &path, None), OpenOutcome::Opened);
        let session = controller.session(7).ok_or("session")?;
        assert_eq!(session.view().page(), 2);
        assert_eq!(session.view().zoom_mode(), ZoomMode::Percent(200));
        assert_eq!(session.view().rotation(), ViewRotation::Cw180);
        assert_eq!(session.view().layout(), LayoutMode::Fullscreen);
        let snapshot = controller.take_snapshot(Some(7));
        assert_eq!(snapshot.tabs.len(), 1);
        assert_eq!(snapshot.active, Some(0));
        assert!(!controller.is_dirty());
        Ok(())
    }

    #[test]
    fn snapshot_keeps_unvisited_restored_tabs() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let first = write_pdf(dir.path(), "first.pdf")?;
        let second = write_pdf(dir.path(), "second.pdf")?;
        let mut settings = ReaderSettings::default();
        settings
            .tabs
            .push(crate::session::ReaderTabState::new(&first));
        settings
            .tabs
            .push(crate::session::ReaderTabState::new(&second));
        settings.active = Some(1);
        let mut controller = ReaderController::new(settings);
        assert_eq!(
            controller.open_for_tab(1, &first, None),
            OpenOutcome::Opened
        );
        let snapshot = controller.take_snapshot(Some(1));
        assert_eq!(snapshot.tabs.len(), 2, "the unvisited tab stays remembered");
        assert_eq!(snapshot.paths(), vec![first, second]);
        assert_eq!(snapshot.active, Some(0));
        Ok(())
    }

    #[test]
    fn controller_tracks_tabs_and_restore_toggle() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = write_pdf(dir.path(), "doc.pdf")?;
        let mut controller = ReaderController::new(ReaderSettings::default());
        assert!(controller.restore_paths().is_empty());
        assert_eq!(controller.open_for_tab(1, &path, None), OpenOutcome::Opened);
        assert!(controller.session(1).is_some());
        let snapshot = controller.take_snapshot(Some(1));
        assert_eq!(snapshot.paths(), vec![path.clone()]);
        controller.set_restore_enabled(false);
        assert!(controller.restore_paths().is_empty());
        assert!(controller.close_tab(1));
        assert!(!controller.close_tab(1));
        controller.clear_session();
        assert!(controller.settings().tabs.is_empty());
        Ok(())
    }

    #[test]
    fn failed_open_reports_a_message() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("broken.pdf");
        std::fs::write(&path, b"not a pdf")?;
        let mut session = ReaderSession::new(&path);
        match session.open(None) {
            OpenOutcome::Failed { message } => assert!(!message.is_empty()),
            other => return Err(format!("expected failure, got {other:?}").into()),
        }
        assert!(session.error().is_some());
        assert!(session.document().is_none());
        Ok(())
    }
}
