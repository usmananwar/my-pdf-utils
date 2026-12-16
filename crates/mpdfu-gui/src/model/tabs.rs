//! Multi-document tab workspace model, independent of any UI toolkit.
//!
//! [`TabSet`] owns the ordered list of open documents and their per-tab view
//! state (page, zoom, mode, modified flag). Closing a tab with unsaved
//! changes never discards silently: [`TabSet::close`] returns
//! [`CloseOutcome::NeedsConfirmation`] and the caller decides, which keeps the
//! confirmation policy testable without a window.

use std::path::{Path, PathBuf};

/// Stable identifier of one open tab, unique for the lifetime of a
/// [`TabSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(u64);

impl TabId {
    /// The raw numeric value (useful for logs and test diagnostics).
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Rebuild an id from its raw value (test and diagnostic support).
    #[cfg(test)]
    pub(crate) const fn from_raw_for_test(raw: u64) -> Self {
        Self(raw)
    }
}

/// How a tab is labelled.
///
/// The model stores no display strings: the UI renders
/// [`TabTitle::File`] as-is and [`TabTitle::Untitled`] through the
/// "Untitled {number}" resource string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabTitle {
    /// The document has a file name.
    File(String),
    /// A new document with no file yet; carries its 1-based number.
    Untitled(u64),
}

impl TabTitle {
    /// File name for named documents.
    #[must_use]
    pub fn file_name(&self) -> Option<&str> {
        match self {
            Self::File(name) => Some(name),
            Self::Untitled(_) => None,
        }
    }

    /// Number for untitled documents.
    #[must_use]
    pub fn untitled_number(&self) -> Option<u64> {
        match self {
            Self::File(_) => None,
            Self::Untitled(number) => Some(*number),
        }
    }
}

/// Per-tab interaction mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ViewMode {
    /// Reading and navigating.
    #[default]
    Read,
    /// Adding annotations.
    Annotate,
    /// Editing content.
    Edit,
    /// Filling forms.
    Form,
}

impl ViewMode {
    /// All modes, in selector order.
    #[must_use]
    pub const fn all() -> [Self; 4] {
        [Self::Read, Self::Annotate, Self::Edit, Self::Form]
    }
}

/// Loading state of the document behind a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DocumentState {
    /// Nothing is rendered yet; the tab shows the shell placeholder.
    #[default]
    Placeholder,
    /// A document was opened successfully.
    Loaded,
    /// Opening failed (for example the file disappeared).
    Failed,
}

/// One open document tab and its view state.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentTab {
    id: TabId,
    path: Option<PathBuf>,
    title: TabTitle,
    page: usize,
    page_count: usize,
    zoom: f32,
    mode: ViewMode,
    modified: bool,
    state: DocumentState,
}

impl DocumentTab {
    /// Stable tab identifier.
    #[must_use]
    pub fn id(&self) -> TabId {
        self.id
    }

    /// Backing file, if the tab was opened from a path.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Label source for the UI.
    #[must_use]
    pub fn title(&self) -> &TabTitle {
        &self.title
    }

    /// 1-based current page.
    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    /// Total page count (`0` until a real document is loaded).
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// Zoom factor (`1.0` = 100%).
    #[must_use]
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Interaction mode.
    #[must_use]
    pub fn mode(&self) -> ViewMode {
        self.mode
    }

    /// Whether the tab has unsaved changes.
    #[must_use]
    pub fn modified(&self) -> bool {
        self.modified
    }

    /// Loading state.
    #[must_use]
    pub fn state(&self) -> DocumentState {
        self.state
    }

    /// Zoom as a percentage for display.
    #[must_use]
    pub fn zoom_percent(&self) -> f32 {
        self.zoom * 100.0
    }
}

/// What happened when a tab was asked to close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseOutcome {
    /// The tab closed without prompting.
    Closed {
        /// Tab that became active afterwards, if any.
        next_active: Option<TabId>,
    },
    /// The tab has unsaved changes and needs explicit confirmation.
    NeedsConfirmation {
        /// Tab that would close.
        id: TabId,
        /// Its label, for the confirmation dialog.
        title: TabTitle,
    },
    /// No such tab.
    NotFound,
}

/// Split of the other tabs into "close now" and "ask first".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloseOthersPlan {
    /// Tabs without unsaved changes.
    pub closable: Vec<TabId>,
    /// Tabs with unsaved changes.
    pub needs_confirmation: Vec<TabId>,
}

impl CloseOthersPlan {
    /// Whether there is nothing to close.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.closable.is_empty() && self.needs_confirmation.is_empty()
    }
}

/// Result of opening a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    /// A new tab was created.
    Created(TabId),
    /// The file was already open; its tab was activated.
    Focused(TabId),
}

impl OpenOutcome {
    /// The affected tab.
    #[must_use]
    pub fn tab(self) -> TabId {
        match self {
            Self::Created(id) | Self::Focused(id) => id,
        }
    }
}

/// Ordered set of open tabs with one active tab.
#[derive(Debug, Default)]
pub struct TabSet {
    tabs: Vec<DocumentTab>,
    active: Option<TabId>,
    next_id: u64,
    untitled_count: u64,
}

impl TabSet {
    /// An empty tab set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Tabs in display order.
    #[must_use]
    pub fn tabs(&self) -> &[DocumentTab] {
        &self.tabs
    }

    /// Number of open tabs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// Whether no tab is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// The active tab id, if any.
    #[must_use]
    pub fn active(&self) -> Option<TabId> {
        self.active
    }

    /// The active tab, if any.
    #[must_use]
    pub fn active_tab(&self) -> Option<&DocumentTab> {
        self.active.and_then(|id| self.get(id))
    }

    /// Look up a tab by id.
    #[must_use]
    pub fn get(&self, id: TabId) -> Option<&DocumentTab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    /// Position of a tab in display order.
    #[must_use]
    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// Paths of all open tabs, in display order.
    pub fn opened_paths(&self) -> impl Iterator<Item = &Path> {
        self.tabs.iter().filter_map(|tab| tab.path.as_deref())
    }

    /// Whether any tab has unsaved changes.
    #[must_use]
    pub fn has_modified(&self) -> bool {
        self.tabs.iter().any(|tab| tab.modified)
    }

    fn push_tab(&mut self, path: Option<PathBuf>, title: TabTitle) -> TabId {
        let id = TabId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let tab = DocumentTab {
            id,
            path,
            title,
            page: 1,
            page_count: 0,
            zoom: 1.0,
            mode: ViewMode::Read,
            modified: false,
            state: DocumentState::Placeholder,
        };
        self.tabs.push(tab);
        self.active = Some(id);
        id
    }

    /// Open a file path, or focus its existing tab.
    ///
    /// Path identity is exact [`PathBuf`] equality; callers that want to
    /// treat aliases as the same file normalize first.
    pub fn open_path(&mut self, path: impl Into<PathBuf>) -> OpenOutcome {
        let path = path.into();
        if let Some(existing) = self
            .tabs
            .iter()
            .find(|tab| tab.path.as_deref() == Some(&path))
        {
            self.active = Some(existing.id);
            return OpenOutcome::Focused(existing.id);
        }
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let id = self.push_tab(Some(path), TabTitle::File(name));
        OpenOutcome::Created(id)
    }

    /// Open several paths in the given order (duplicates focus, never
    /// duplicate).
    pub fn open_many<'a>(&mut self, paths: impl IntoIterator<Item = &'a Path>) -> Vec<OpenOutcome> {
        paths.into_iter().map(|path| self.open_path(path)).collect()
    }

    /// Open a new document without a file.
    pub fn open_untitled(&mut self) -> TabId {
        self.untitled_count = self.untitled_count.saturating_add(1);
        self.push_tab(None, TabTitle::Untitled(self.untitled_count))
    }

    /// Activate a tab. Returns `false` when it does not exist.
    pub fn activate(&mut self, id: TabId) -> bool {
        if self.get(id).is_some() {
            self.active = Some(id);
            true
        } else {
            false
        }
    }

    /// Close a tab, refusing to lose unsaved changes without confirmation.
    pub fn close(&mut self, id: TabId) -> CloseOutcome {
        let Some(tab) = self.get(id) else {
            return CloseOutcome::NotFound;
        };
        if tab.modified {
            return CloseOutcome::NeedsConfirmation {
                id,
                title: tab.title.clone(),
            };
        }
        CloseOutcome::Closed {
            next_active: self.remove(id),
        }
    }

    /// Close a tab, discarding unsaved changes.
    ///
    /// Returns the tab that became active.
    pub fn force_close(&mut self, id: TabId) -> Option<TabId> {
        self.remove(id)
    }

    /// Split the other tabs into closable and needs-confirmation sets.
    #[must_use]
    pub fn close_others(&self, keep: TabId) -> CloseOthersPlan {
        let mut plan = CloseOthersPlan::default();
        for tab in &self.tabs {
            if tab.id == keep {
                continue;
            }
            if tab.modified {
                plan.needs_confirmation.push(tab.id);
            } else {
                plan.closable.push(tab.id);
            }
        }
        plan
    }

    /// Close every tab except `keep`, discarding unsaved changes.
    ///
    /// Returns the number of closed tabs.
    pub fn force_close_others(&mut self, keep: TabId) -> usize {
        let before = self.tabs.len();
        self.tabs.retain(|tab| tab.id == keep);
        if self.get(keep).is_some() {
            self.active = Some(keep);
        } else {
            self.active = None;
        }
        before.saturating_sub(self.tabs.len())
    }

    fn remove(&mut self, id: TabId) -> Option<TabId> {
        let index = self.index_of(id)?;
        self.tabs.remove(index);
        if self.active == Some(id) {
            self.active = self
                .tabs
                .get(index)
                .or_else(|| self.tabs.get(index.saturating_sub(1)))
                .map(|tab| tab.id);
        }
        self.active
    }

    /// Move a tab to `new_index` (clamped). Returns `false` for unknown ids.
    pub fn reorder(&mut self, id: TabId, new_index: usize) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let clamped = new_index.min(self.tabs.len().saturating_sub(1));
        if index == clamped {
            return true;
        }
        let tab = self.tabs.remove(index);
        self.tabs.insert(clamped.min(self.tabs.len()), tab);
        true
    }

    /// Move a tab one position left.
    pub fn move_left(&mut self, id: TabId) -> bool {
        match self.index_of(id) {
            Some(0) | None => false,
            Some(index) => self.reorder(id, index - 1),
        }
    }

    /// Move a tab one position right.
    pub fn move_right(&mut self, id: TabId) -> bool {
        match self.index_of(id) {
            Some(index) if index + 1 < self.tabs.len() => self.reorder(id, index + 1),
            _ => false,
        }
    }

    /// Activate the next tab, wrapping around.
    pub fn next_tab(&mut self) -> Option<TabId> {
        self.cycle(1)
    }

    /// Activate the previous tab, wrapping around.
    pub fn prev_tab(&mut self) -> Option<TabId> {
        self.cycle(-1)
    }

    fn cycle(&mut self, delta: i64) -> Option<TabId> {
        if self.tabs.is_empty() {
            self.active = None;
            return None;
        }
        let current = self
            .active
            .and_then(|id| self.index_of(id))
            .map_or(0, |index| index);
        let len = self.tabs.len();
        let next = (i64::try_from(current).unwrap_or(0) + delta)
            .rem_euclid(i64::try_from(len).unwrap_or(1));
        let index = usize::try_from(next).unwrap_or(0);
        let id = self.tabs.get(index).map(|tab| tab.id)?;
        self.active = Some(id);
        Some(id)
    }

    fn with_tab<R>(&mut self, id: TabId, f: impl FnOnce(&mut DocumentTab) -> R) -> Option<R> {
        self.tabs.iter_mut().find(|tab| tab.id == id).map(f)
    }

    /// Set the unsaved-changes flag.
    pub fn set_modified(&mut self, id: TabId, modified: bool) -> bool {
        self.with_tab(id, |tab| tab.modified = modified).is_some()
    }

    /// Set the 1-based current page, clamped to the document.
    pub fn set_page(&mut self, id: TabId, page: usize) -> bool {
        self.with_tab(id, |tab| {
            tab.page = page.clamp(1, tab.page_count.max(1));
        })
        .is_some()
    }

    /// Set the page count and re-clamp the current page.
    pub fn set_page_count(&mut self, id: TabId, page_count: usize) -> bool {
        self.with_tab(id, |tab| {
            tab.page_count = page_count;
            tab.page = tab.page.clamp(1, page_count.max(1));
        })
        .is_some()
    }

    /// Set the zoom factor, clamped to a usable range.
    pub fn set_zoom(&mut self, id: TabId, zoom: f32) -> bool {
        self.with_tab(id, |tab| {
            tab.zoom = if zoom.is_finite() {
                zoom.clamp(0.1, 8.0)
            } else {
                tab.zoom
            };
        })
        .is_some()
    }

    /// Set the interaction mode.
    pub fn set_mode(&mut self, id: TabId, mode: ViewMode) -> bool {
        self.with_tab(id, |tab| tab.mode = mode).is_some()
    }

    /// Set the document loading state.
    pub fn set_state(&mut self, id: TabId, state: DocumentState) -> bool {
        self.with_tab(id, |tab| tab.state = state).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CloseOthersPlan, CloseOutcome, DocumentState, DocumentTab, OpenOutcome, TabId, TabSet,
        TabTitle, ViewMode,
    };
    use std::path::{Path, PathBuf};

    fn open(set: &mut TabSet, name: &str) -> TabId {
        set.open_path(Path::new(name)).tab()
    }

    #[test]
    fn open_creates_and_activates() {
        let mut set = TabSet::new();
        assert!(set.is_empty());
        let id = open(&mut set, "/docs/a.pdf");
        assert_eq!(set.len(), 1);
        assert_eq!(set.active(), Some(id));
        let tab = set.active_tab();
        assert!(tab.is_some());
        if let Some(tab) = tab {
            assert_eq!(tab.title(), &TabTitle::File("a.pdf".to_owned()));
            assert_eq!(tab.path(), Some(Path::new("/docs/a.pdf")));
            assert_eq!(tab.page(), 1);
            assert_eq!(tab.page_count(), 0);
            assert!((tab.zoom() - 1.0).abs() < f32::EPSILON);
            assert_eq!(tab.mode(), ViewMode::Read);
            assert!(!tab.modified());
            assert_eq!(tab.state(), DocumentState::Placeholder);
        }
    }

    #[test]
    fn reopening_focuses_instead_of_duplicating() {
        let mut set = TabSet::new();
        let first = open(&mut set, "/docs/a.pdf");
        let second = open(&mut set, "/docs/a.pdf");
        assert_eq!(first, second);
        assert_eq!(set.len(), 1);
        assert_eq!(set.active(), Some(first));
        assert!(matches!(
            set.open_path("/docs/a.pdf"),
            OpenOutcome::Focused(_)
        ));
    }

    #[test]
    fn open_many_preserves_order() {
        let mut set = TabSet::new();
        let paths = [
            PathBuf::from("/docs/z.pdf"),
            PathBuf::from("/docs/a.pdf"),
            PathBuf::from("/docs/m.pdf"),
        ];
        set.open_many(paths.iter().map(PathBuf::as_path));
        let names: Vec<TabTitle> = set.tabs().iter().map(|tab| tab.title().clone()).collect();
        assert_eq!(
            names,
            vec![
                TabTitle::File("z.pdf".to_owned()),
                TabTitle::File("a.pdf".to_owned()),
                TabTitle::File("m.pdf".to_owned()),
            ]
        );
        assert_eq!(set.active(), Some(set.tabs()[2].id()));
    }

    #[test]
    fn untitled_tabs_are_numbered() {
        let mut set = TabSet::new();
        set.open_untitled();
        set.open_untitled();
        let numbers: Vec<u64> = set
            .tabs()
            .iter()
            .filter_map(|tab| tab.title().untitled_number())
            .collect();
        assert_eq!(numbers, vec![1, 2]);
        assert!(set.tabs()[0].path().is_none());
    }

    #[test]
    fn per_tab_state_is_isolated() {
        let mut set = TabSet::new();
        let a = open(&mut set, "/docs/a.pdf");
        let b = open(&mut set, "/docs/b.pdf");
        set.set_page_count(a, 10);
        assert!(set.set_page(a, 4));
        assert!(set.set_zoom(a, 1.75));
        assert!(set.set_mode(a, ViewMode::Annotate));
        assert!(set.set_modified(a, true));

        let tab_a = set.get(a);
        let tab_b = set.get(b);
        assert!(tab_a.is_some() && tab_b.is_some());
        if let (Some(a_tab), Some(b_tab)) = (tab_a, tab_b) {
            assert_eq!(a_tab.page(), 4);
            assert!((a_tab.zoom() - 1.75).abs() < f32::EPSILON);
            assert_eq!(a_tab.mode(), ViewMode::Annotate);
            assert!(a_tab.modified());
            assert_eq!(b_tab.page(), 1);
            assert!((b_tab.zoom() - 1.0).abs() < f32::EPSILON);
            assert_eq!(b_tab.mode(), ViewMode::Read);
            assert!(!b_tab.modified());
        }
    }

    #[test]
    fn page_and_zoom_are_clamped() {
        let mut set = TabSet::new();
        let id = open(&mut set, "/docs/a.pdf");
        set.set_page_count(id, 3);
        set.set_page(id, 0);
        assert_eq!(set.get(id).map(DocumentTab::page), Some(1));
        set.set_page(id, 99);
        assert_eq!(set.get(id).map(DocumentTab::page), Some(3));
        set.set_zoom(id, -5.0);
        assert!(set.get(id).is_some_and(|tab| tab.zoom() >= 0.1));
        set.set_zoom(id, 100.0);
        assert!(set.get(id).is_some_and(|tab| tab.zoom() <= 8.0));
        set.set_zoom(id, f32::NAN);
        assert!(set.get(id).is_some());
    }

    #[test]
    fn close_clean_tab_picks_neighbour() {
        let mut set = TabSet::new();
        let a = open(&mut set, "/docs/a.pdf");
        let b = open(&mut set, "/docs/b.pdf");
        assert_eq!(
            set.close(b),
            CloseOutcome::Closed {
                next_active: Some(a)
            }
        );
        assert_eq!(set.len(), 1);
        assert_eq!(set.close(a), CloseOutcome::Closed { next_active: None });
        assert!(set.is_empty());
        assert_eq!(set.active(), None);
        assert_eq!(set.close(a), CloseOutcome::NotFound);
    }

    #[test]
    fn closing_modified_tab_requires_confirmation() {
        let mut set = TabSet::new();
        let id = open(&mut set, "/docs/a.pdf");
        set.set_modified(id, true);
        assert_eq!(
            set.close(id),
            CloseOutcome::NeedsConfirmation {
                id,
                title: TabTitle::File("a.pdf".to_owned())
            }
        );
        assert_eq!(set.len(), 1, "must not close before confirmation");
        assert_eq!(set.force_close(id), None);
        assert!(set.is_empty());
    }

    #[test]
    fn close_others_splits_by_modified_state() {
        let mut set = TabSet::new();
        let a = open(&mut set, "/docs/a.pdf");
        let b = open(&mut set, "/docs/b.pdf");
        let c = open(&mut set, "/docs/c.pdf");
        set.set_modified(b, true);
        let plan = set.close_others(c);
        assert_eq!(
            plan,
            CloseOthersPlan {
                closable: vec![a],
                needs_confirmation: vec![b],
            }
        );
        assert_eq!(set.force_close_others(c), 2);
        assert_eq!(set.len(), 1);
        assert_eq!(set.active(), Some(c));
        assert!(set.close_others(c).is_empty());
    }

    #[test]
    fn reorder_and_move_respect_bounds() {
        let mut set = TabSet::new();
        let a = open(&mut set, "/docs/a.pdf");
        let b = open(&mut set, "/docs/b.pdf");
        let c = open(&mut set, "/docs/c.pdf");
        let order = |set: &TabSet| set.tabs().iter().map(DocumentTab::id).collect::<Vec<_>>();
        assert_eq!(order(&set), vec![a, b, c]);

        assert!(set.move_right(a));
        assert_eq!(order(&set), vec![b, a, c]);
        assert!(set.move_left(a));
        assert_eq!(order(&set), vec![a, b, c]);
        assert!(!set.move_left(a));
        assert!(set.reorder(c, 0));
        assert_eq!(order(&set), vec![c, a, b]);
        assert!(set.reorder(c, 99));
        assert_eq!(order(&set), vec![a, b, c]);
        assert!(!set.reorder(TabId(999), 0));
    }

    #[test]
    fn next_and_prev_cycle() {
        let mut set = TabSet::new();
        let a = open(&mut set, "/docs/a.pdf");
        let b = open(&mut set, "/docs/b.pdf");
        let c = open(&mut set, "/docs/c.pdf");
        set.activate(a);
        assert_eq!(set.next_tab(), Some(b));
        assert_eq!(set.next_tab(), Some(c));
        assert_eq!(set.next_tab(), Some(a));
        assert_eq!(set.prev_tab(), Some(c));
        assert!(!set.activate(TabId(999)));
    }

    #[test]
    fn document_state_can_be_marked_failed() {
        let mut set = TabSet::new();
        let id = open(&mut set, "/docs/missing.pdf");
        assert!(set.set_state(id, DocumentState::Failed));
        assert_eq!(
            set.get(id).map(DocumentTab::state),
            Some(DocumentState::Failed)
        );
    }
}
