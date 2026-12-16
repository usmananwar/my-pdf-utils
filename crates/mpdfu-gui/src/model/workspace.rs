//! Toolkit-independent workspace state: the tab set plus what the main area
//! shows.
//!
//! The shell can display the home screen, a registered tool screen, or a
//! document tab. Keeping the "which view is active" rule in a plain struct
//! makes it testable without a window: for example closing the shown document
//! always falls back to a neighbouring tab or home, never to a dangling id.

use super::tabs::{CloseOutcome, TabId, TabSet};

/// What the central area currently shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MainView {
    /// Start/home screen.
    #[default]
    Home,
    /// One open document tab.
    Document(TabId),
    /// A registered tool screen, by [`mpdfu_runtime::ScreenSpec::id`].
    Screen(String),
}

/// Tab set plus active main view.
#[derive(Debug, Default)]
pub struct Workspace {
    tabs: TabSet,
    view: MainView,
}

impl Workspace {
    /// An empty workspace showing home.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The tab set.
    #[must_use]
    pub fn tabs(&self) -> &TabSet {
        &self.tabs
    }

    /// Mutable tab set (for per-tab state updates).
    pub fn tabs_mut(&mut self) -> &mut TabSet {
        &mut self.tabs
    }

    /// What the main area shows.
    #[must_use]
    pub fn view(&self) -> &MainView {
        &self.view
    }

    /// Show the home screen.
    pub fn show_home(&mut self) {
        self.view = MainView::Home;
    }

    /// Show a registered tool screen by id.
    pub fn show_screen(&mut self, id: impl Into<String>) {
        self.view = MainView::Screen(id.into());
    }

    /// Show an existing document tab; returns `false` for unknown ids.
    pub fn show_document(&mut self, id: TabId) -> bool {
        if self.tabs.activate(id) {
            self.view = MainView::Document(id);
            true
        } else {
            false
        }
    }

    /// Open a file path and show it.
    pub fn open_path(&mut self, path: impl Into<std::path::PathBuf>) -> TabId {
        let id = self.tabs.open_path(path).tab();
        self.view = MainView::Document(id);
        id
    }

    /// Open a new untitled document and show it.
    pub fn open_untitled(&mut self) -> TabId {
        let id = self.tabs.open_untitled();
        self.view = MainView::Document(id);
        id
    }

    /// Close a tab through the confirmation policy, keeping the view
    /// consistent when the closed tab was shown.
    pub fn close_tab(&mut self, id: TabId) -> CloseOutcome {
        let outcome = self.tabs.close(id);
        if let CloseOutcome::Closed { next_active } = &outcome {
            self.reconcile_after_close(id, *next_active);
        }
        outcome
    }

    /// Close a tab discarding changes, keeping the view consistent.
    pub fn force_close_tab(&mut self, id: TabId) -> Option<TabId> {
        let next = self.tabs.force_close(id);
        self.reconcile_after_close(id, next);
        next
    }

    /// Close every other tab, discarding changes.
    pub fn force_close_others(&mut self, keep: TabId) -> usize {
        let closed = self.tabs.force_close_others(keep);
        if closed > 0 {
            self.view = MainView::Document(keep);
        }
        closed
    }

    fn reconcile_after_close(&mut self, closed: TabId, next_active: Option<TabId>) {
        if self.view == MainView::Document(closed) {
            self.view = match next_active {
                Some(id) => MainView::Document(id),
                None => MainView::Home,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MainView, Workspace};
    use crate::model::tabs::CloseOutcome;
    use std::path::Path;

    #[test]
    fn opening_switches_the_view() {
        let mut workspace = Workspace::new();
        assert_eq!(workspace.view(), &MainView::Home);
        let id = workspace.open_path("/docs/a.pdf");
        assert_eq!(workspace.view(), &MainView::Document(id));
        workspace.show_home();
        assert_eq!(workspace.view(), &MainView::Home);
        assert!(workspace.show_document(id));
        assert_eq!(workspace.view(), &MainView::Document(id));
    }

    #[test]
    fn screens_can_be_hosted_without_closing_tabs() {
        let mut workspace = Workspace::new();
        workspace.open_path("/docs/a.pdf");
        workspace.show_screen("pages");
        assert_eq!(workspace.view(), &MainView::Screen("pages".to_owned()));
        assert_eq!(workspace.tabs().len(), 1);
    }

    #[test]
    fn closing_the_shown_tab_falls_back_to_neighbour_then_home() {
        let mut workspace = Workspace::new();
        let first = workspace.open_path("/docs/a.pdf");
        let second = workspace.open_path("/docs/b.pdf");
        assert_eq!(workspace.view(), &MainView::Document(second));

        assert!(matches!(
            workspace.close_tab(second),
            CloseOutcome::Closed { .. }
        ));
        assert_eq!(workspace.view(), &MainView::Document(first));

        assert!(matches!(
            workspace.close_tab(first),
            CloseOutcome::Closed { .. }
        ));
        assert_eq!(workspace.view(), &MainView::Home);
    }

    #[test]
    fn closing_a_background_tab_keeps_the_view() {
        let mut workspace = Workspace::new();
        let first = workspace.open_path("/docs/a.pdf");
        let second = workspace.open_path("/docs/b.pdf");
        workspace.show_document(first);
        workspace.close_tab(second);
        assert_eq!(workspace.view(), &MainView::Document(first));
    }

    #[test]
    fn modified_tab_is_not_closed_through_the_workspace() {
        let mut workspace = Workspace::new();
        let id = workspace.open_path("/docs/a.pdf");
        workspace.tabs_mut().set_modified(id, true);
        assert!(matches!(
            workspace.close_tab(id),
            CloseOutcome::NeedsConfirmation { .. }
        ));
        assert_eq!(workspace.view(), &MainView::Document(id));

        workspace.force_close_tab(id);
        assert_eq!(workspace.view(), &MainView::Home);
    }

    #[test]
    fn showing_unknown_document_fails() {
        let mut workspace = Workspace::new();
        let id = workspace.open_path("/docs/a.pdf");
        workspace.force_close_tab(id);
        assert!(!workspace.show_document(id));
        assert_eq!(workspace.view(), &MainView::Home);
        assert_eq!(workspace.tabs().len(), 0);
    }

    #[test]
    fn open_path_keeps_deterministic_order() {
        let mut workspace = Workspace::new();
        for name in ["/docs/b.pdf", "/docs/a.pdf", "/docs/b.pdf"] {
            workspace.open_path(Path::new(name));
        }
        let names: Vec<String> = workspace
            .tabs()
            .tabs()
            .iter()
            .map(|tab| tab.title().file_name().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(names, vec!["b.pdf", "a.pdf"]);
    }
}
