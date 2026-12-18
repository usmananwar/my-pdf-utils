//! UI intents shared by shell widgets and registered screens.
//!
//! Widgets never mutate application state directly. They push an [`Action`]
//! into the frame's queue that the shell dispatches once per frame;
//! registered screens get the same queue through
//! [`crate::screens::ScreenContext`]. Adding a capability for a feature screen
//! therefore means adding one action variant and its handler in the shell,
//! not editing another domain's screen.

use std::path::PathBuf;

use crate::model::jobs::JobId;
use crate::model::tabs::TabId;

/// One requested UI operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Open the in-app file picker.
    OpenFilePicker,
    /// Open these files (already expanded, in order).
    OpenFiles(Vec<PathBuf>),
    /// Open one recent file.
    OpenRecent(PathBuf),
    /// Clear the recent-files list (asks first).
    ClearRecent,
    /// Activate a tab.
    ActivateTab(TabId),
    /// Close a tab (asking first when modified).
    CloseTab(TabId),
    /// Close the active tab.
    CloseActiveTab,
    /// Close every other tab.
    CloseOthers(TabId),
    /// Close every tab except the active one.
    CloseOtherTabs,
    /// Move a tab one position left.
    MoveTabLeft(TabId),
    /// Move a tab one position right.
    MoveTabRight(TabId),
    /// Move the active tab one position left.
    MoveActiveTabLeft,
    /// Move the active tab one position right.
    MoveActiveTabRight,
    /// Activate the next tab.
    NextTab,
    /// Activate the previous tab.
    PrevTab,
    /// Show the home screen.
    ShowHome,
    /// Show a registered tool screen by id.
    ShowScreen(String),
    /// Show the About dialog.
    ShowAbout,
    /// Show the privacy statement.
    ShowPrivacy,
    /// Show the shortcut overview.
    ShowShortcuts,
    /// Show the first-run welcome again.
    ShowWelcome,
    /// Dismiss the first-run welcome and persist it.
    DismissWelcome,
    /// Open the command palette.
    OpenPalette,
    /// Toggle between light and dark theme.
    ToggleTheme,
    /// Start the synthetic demo job.
    DemoJob,
    /// Add dropped files to the Batch screen's input queue (shell hook).
    BatchAddInputs(Vec<PathBuf>),
    /// Cancel a background job.
    CancelJob(JobId),
    /// Remove finished jobs from the list.
    ClearFinishedJobs,
    /// Hand an already validated web address to the OS browser (explicit
    /// user click only; the product never fetches it).
    OpenExternalUrl(String),
    /// Mirror reader view state into a workspace tab (page and zoom).
    UpdateTabView {
        /// Tab to update.
        id: TabId,
        /// New 1-based page, when changed.
        page: Option<usize>,
        /// New zoom as a whole percentage, when changed.
        zoom_percent: Option<u16>,
    },
    /// Quit the application.
    Quit,
}
