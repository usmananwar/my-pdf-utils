//! English user-interface strings, keyed by stable identifiers.
//!
//! Every human-visible string in the GUI comes from [`Bundle::english`], which
//! embeds `en.json` at compile time. UI code never writes a display string
//! inline; it names a [`TextId`] constant instead. The bundle is a plain
//! key/value table so further locales can be added later without touching UI
//! logic, and [`ALL_TEXT_IDS`] lets tests prove that every declared key exists
//! (and that the bundle contains no orphan keys).
//!
//! Placeholders use `{name}` and are filled by [`format_text`] or
//! [`Bundle::format`].

use std::collections::BTreeMap;
use std::sync::OnceLock;

const ENGLISH_JSON: &str = include_str!("en.json");

/// Stable identifier for one user-visible string.
///
/// Constants are declared below with the [`text_ids`] macro; the wrapped
/// string is the key inside the resource bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextId(&'static str);

impl TextId {
    /// The bundle key behind this identifier.
    #[must_use]
    pub const fn key(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for TextId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

macro_rules! text_ids {
    ($($name:ident = $key:literal, $doc:literal;)*) => {
        impl TextId {
            $(
                #[doc = $doc]
                pub const $name: Self = Self($key);
            )*
        }

        /// Every declared string identifier.
        ///
        /// The completeness test walks this list, so a new constant cannot be
        /// added without a matching bundle entry.
        pub const ALL_TEXT_IDS: &[TextId] = &[$(TextId::$name),*];
    };
}

text_ids! {
    APP_TITLE = "app.title", "Product name.";
    APP_SUBTITLE = "app.subtitle", "One-line product description.";
    APP_OFFLINE_BADGE = "app.offline_badge", "Short offline indicator in the status bar.";
    APP_OFFLINE_TOOLTIP = "app.offline_tooltip", "Explanation shown when hovering the offline badge.";

    COMMON_OK = "common.ok", "Generic affirmative button.";
    COMMON_CANCEL = "common.cancel", "Generic cancel button.";
    COMMON_CLOSE = "common.close", "Generic close button.";
    COMMON_SAVE = "common.save", "Generic save button.";
    COMMON_DISCARD = "common.discard", "Destructive discard button.";
    COMMON_RETRY = "common.retry", "Generic retry button.";
    COMMON_COPY = "common.copy", "Copy-to-clipboard button.";
    COMMON_COPIED = "common.copied", "Confirmation after copying.";
    COMMON_DISMISS = "common.dismiss", "Dismiss button.";
    COMMON_UP = "common.up", "Navigate to the parent folder.";
    COMMON_OPEN = "common.open", "Generic open button.";
    COMMON_CLEAR = "common.clear", "Generic clear button.";
    COMMON_NONE = "common.none", "Placeholder for an absent value.";
    COMMON_MODIFIED = "common.modified", "Unsaved-changes marker.";

    MENU_FILE = "menu.file", "File menu title.";
    MENU_OPEN = "menu.open", "File menu: open a file.";
    MENU_OPEN_RECENT = "menu.open_recent", "File menu: recent files submenu.";
    MENU_NO_RECENT = "menu.no_recent", "Recent files submenu when empty.";
    MENU_CLEAR_RECENT = "menu.clear_recent", "Clear the recent-files list.";
    MENU_CLOSE_TAB = "menu.close_tab", "Close the active tab.";
    MENU_CLOSE_OTHERS = "menu.close_others", "Close every other tab.";
    MENU_QUIT = "menu.quit", "Quit the application.";
    MENU_VIEW = "menu.view", "View menu title.";
    MENU_HOME = "menu.home", "Show the home screen.";
    MENU_NEXT_TAB = "menu.next_tab", "Activate the next tab.";
    MENU_PREV_TAB = "menu.prev_tab", "Activate the previous tab.";
    MENU_MOVE_TAB_LEFT = "menu.move_tab_left", "Move the active tab left.";
    MENU_MOVE_TAB_RIGHT = "menu.move_tab_right", "Move the active tab right.";
    MENU_COMMAND_PALETTE = "menu.command_palette", "Open the command palette.";
    MENU_TOGGLE_THEME = "menu.toggle_theme", "Switch between light and dark theme.";
    MENU_TOOLS = "menu.tools", "Tools menu title.";
    MENU_HELP = "menu.help", "Help menu title.";
    MENU_ABOUT = "menu.about", "Show the About dialog.";
    MENU_PRIVACY = "menu.privacy", "Show the privacy statement.";
    MENU_SHORTCUTS = "menu.shortcuts", "Show the keyboard shortcut list.";

    HOME_TITLE = "home.title", "Home screen heading.";
    HOME_BODY = "home.body", "Home screen introduction.";
    HOME_OPEN_FILE = "home.open_file", "Home screen: open a file.";
    HOME_RECENT = "home.recent", "Home screen: recent files heading.";
    HOME_NO_RECENT = "home.no_recent", "Home screen: empty recent list.";
    HOME_CLEAR_RECENT = "home.clear_recent", "Home screen: clear recent files.";
    HOME_TOOLS = "home.tools", "Home screen: tools heading.";
    HOME_DROP_HINT = "home.drop_hint", "Hint that files can be dragged in.";
    HOME_LOCAL_ONLY = "home.local_only", "Local-processing promise.";
    HOME_GET_STARTED = "home.get_started", "Welcome dialog primary button.";

    WELCOME_TITLE = "welcome.title", "First-run welcome heading.";
    WELCOME_BODY = "welcome.body", "First-run welcome explanation.";
    WELCOME_LOCAL_ONLY = "welcome.local_only", "First-run privacy promise.";
    WELCOME_START = "welcome.start", "Dismiss the first-run welcome.";

    NAV_TITLE = "nav.title", "Side navigation heading.";
    NAV_HOME = "nav.home", "Side navigation: home entry.";

    DOMAIN_PAGES = "domain.pages", "Display name of the pages domain.";
    DOMAIN_EDITING = "domain.editing", "Display name of the editing domain.";
    DOMAIN_CONVERSION = "domain.conversion", "Display name of the conversion domain.";
    DOMAIN_OCR = "domain.ocr", "Display name of the OCR domain.";
    DOMAIN_FORMS = "domain.forms", "Display name of the forms domain.";
    DOMAIN_SECURITY = "domain.security", "Display name of the security domain.";
    DOMAIN_BATCH = "domain.batch", "Display name of the batch domain.";
    DOMAIN_READER = "domain.reader", "Display name of the reader domain.";

    TABS_EMPTY = "tabs.empty", "Placeholder when no document is open.";
    TABS_UNTITLED = "tabs.untitled", "Title of a tab without a file; placeholder {number}.";
    TABS_CLOSE = "tabs.close", "Close-tab tooltip and accessible name.";
    TABS_CLOSE_OTHERS = "tabs.close_others", "Close-others tab menu entry.";
    TABS_MOVE_LEFT = "tabs.move_left", "Move-tab-left menu entry.";
    TABS_MOVE_RIGHT = "tabs.move_right", "Move-tab-right menu entry.";
    TABS_MODIFIED = "tabs.modified", "Unsaved-changes indicator tooltip.";
    TABS_PAGE = "tabs.page", "Page indicator; placeholders {page} and {total}.";
    TABS_ZOOM = "tabs.zoom", "Zoom indicator; placeholder {percent}.";
    TABS_MODE_READ = "tabs.mode.read", "Per-tab mode: read.";
    TABS_MODE_ANNOTATE = "tabs.mode.annotate", "Per-tab mode: annotate.";
    TABS_MODE_EDIT = "tabs.mode.edit", "Per-tab mode: edit.";
    TABS_MODE_FORM = "tabs.mode.form", "Per-tab mode: forms.";

    DOC_PLACEHOLDER_TITLE = "doc.placeholder_title", "Heading of the placeholder document view.";
    DOC_PLACEHOLDER_BODY = "doc.placeholder_body", "Explanation of the placeholder document view.";
    DOC_FAILED_TITLE = "doc.failed_title", "Heading when a document could not be opened.";
    DOC_MISSING = "doc.missing", "Missing-file message; placeholder {path}.";
    DOC_MISSING_HINT = "doc.missing_hint", "Next step for a missing file.";
    DOC_NO_SELECTION = "doc.no_selection", "Shown when no tab is active.";
    DOC_PAGE_PREV = "doc.page_prev", "Previous-page button.";
    DOC_PAGE_NEXT = "doc.page_next", "Next-page button.";
    DOC_ZOOM_IN = "doc.zoom_in", "Zoom-in button.";
    DOC_ZOOM_OUT = "doc.zoom_out", "Zoom-out button.";
    DOC_MODE = "doc.mode", "Mode selector label.";

    STATUS_READY = "status.ready", "Status bar: idle.";
    STATUS_JOBS = "status.jobs", "Status bar: running job count; placeholder {count}.";
    STATUS_SCREEN = "status.screen", "Status bar: active tool; placeholder {name}.";
    STATUS_DOCUMENT = "status.document", "Status bar: active document; placeholder {name}.";
    STATUS_NO_DOCUMENT = "status.no_document", "Status bar: no active document.";
    STATUS_OFFLINE = "status.offline", "Status bar: offline badge text.";
    STATUS_ZOOM = "status.zoom", "Status bar: zoom; placeholder {percent}.";
    STATUS_PAGE = "status.page", "Status bar: page; placeholders {page} and {total}.";

    DIALOG_CONFIRM_TITLE = "dialog.confirm_title", "Generic confirmation dialog title.";
    DIALOG_UNSAVED_TITLE = "dialog.unsaved_title", "Unsaved-changes dialog title.";
    DIALOG_UNSAVED_BODY = "dialog.unsaved_body", "Unsaved-changes question; placeholder {name}.";
    DIALOG_UNSAVED_CONSEQUENCE = "dialog.unsaved_consequence", "Consequence of discarding changes.";
    DIALOG_CLOSE_OTHERS_TITLE = "dialog.close_others_title", "Close-others confirmation title.";
    DIALOG_CLOSE_OTHERS_BODY = "dialog.close_others_body", "Close-others confirmation; placeholder {count}.";
    DIALOG_CLEAR_RECENT_TITLE = "dialog.clear_recent_title", "Clear-recent confirmation title.";
    DIALOG_CLEAR_RECENT_BODY = "dialog.clear_recent_body", "Clear-recent confirmation; placeholder {count}.";
    DIALOG_QUIT_TITLE = "dialog.quit_title", "Quit confirmation title.";
    DIALOG_QUIT_BODY = "dialog.quit_body", "Quit confirmation; placeholder {count}.";
    DIALOG_QUIT_CONSEQUENCE = "dialog.quit_consequence", "Consequence of quitting with unsaved changes.";
    DIALOG_ABOUT_TITLE = "dialog.about_title", "About dialog title.";
    DIALOG_ABOUT_DESCRIPTION = "dialog.about_description", "About dialog product description.";
    DIALOG_ABOUT_VERSION = "dialog.about_version", "About dialog version; placeholder {version}.";
    DIALOG_ABOUT_BUILD = "dialog.about_build", "About dialog build info; placeholder {build}.";
    DIALOG_ABOUT_LICENSE = "dialog.about_license", "About dialog license line.";
    DIALOG_ABOUT_TOOLKIT = "dialog.about_toolkit", "About dialog toolkit line.";
    DIALOG_PRIVACY_TITLE = "dialog.privacy_title", "Privacy dialog title.";
    DIALOG_PRIVACY_BODY = "dialog.privacy_body", "Privacy dialog explanation.";
    DIALOG_PRIVACY_STORAGE = "dialog.privacy_storage", "Where local data lives; placeholder {dir}.";
    DIALOG_PRIVACY_TELEMETRY = "dialog.privacy_telemetry", "No-telemetry statement.";
    DIALOG_WELCOME_TITLE = "dialog.welcome_title", "Welcome dialog title.";
    DIALOG_SHORTCUTS_TITLE = "dialog.shortcuts_title", "Shortcut overview dialog title.";
    DIALOG_ERROR_TITLE = "dialog.error_title", "Generic error dialog title.";
    DIALOG_JOB_FAILED_TITLE = "dialog.job_failed_title", "Background-job error title.";

    SHORTCUT_OPEN_FILE = "shortcut.open_file", "Shortcut label: open file.";
    SHORTCUT_COMMAND_PALETTE = "shortcut.command_palette", "Shortcut label: command palette.";
    SHORTCUT_CLOSE_TAB = "shortcut.close_tab", "Shortcut label: close tab.";
    SHORTCUT_CLOSE_OTHERS = "shortcut.close_others", "Shortcut label: close other tabs.";
    SHORTCUT_NEXT_TAB = "shortcut.next_tab", "Shortcut label: next tab.";
    SHORTCUT_PREV_TAB = "shortcut.prev_tab", "Shortcut label: previous tab.";
    SHORTCUT_MOVE_TAB_LEFT = "shortcut.move_tab_left", "Shortcut label: move tab left.";
    SHORTCUT_MOVE_TAB_RIGHT = "shortcut.move_tab_right", "Shortcut label: move tab right.";
    SHORTCUT_HOME = "shortcut.home", "Shortcut label: go home.";
    SHORTCUT_TOGGLE_THEME = "shortcut.toggle_theme", "Shortcut label: toggle theme.";
    SHORTCUT_ABOUT = "shortcut.about", "Shortcut label: about.";
    SHORTCUT_HELP = "shortcut.help", "Shortcut label: keyboard shortcuts.";
    SHORTCUT_ESCAPE = "shortcut.escape", "Shortcut label: escape.";
    SHORTCUT_GROUP_FILE = "shortcut.group_file", "Shortcut group: files and tabs.";
    SHORTCUT_GROUP_VIEW = "shortcut.group_view", "Shortcut group: view and navigation.";

    ERROR_CATEGORY_VERIFICATION_NEGATIVE = "error.category.verification-negative", "Error title for a negative verification result.";
    ERROR_CATEGORY_USAGE = "error.category.usage", "Error title for invalid usage.";
    ERROR_CATEGORY_INPUT_UNAVAILABLE = "error.category.input-unavailable", "Error title for an unreadable input.";
    ERROR_CATEGORY_PASSWORD = "error.category.password", "Error title for password problems.";
    ERROR_CATEGORY_UNSUPPORTED_INPUT = "error.category.unsupported-input", "Error title for unsupported input.";
    ERROR_CATEGORY_OUTPUT_COLLISION = "error.category.output-collision", "Error title for an existing output.";
    ERROR_CATEGORY_BATCH_PARTIAL_FAILURE = "error.category.batch-partial-failure", "Error title for partial batch failure.";
    ERROR_CATEGORY_CANCELLED = "error.category.cancelled", "Error title for a cancelled operation.";
    ERROR_CATEGORY_INTERNAL = "error.category.internal", "Error title for an internal failure.";
    ERROR_WHAT_FAILED = "error.what_failed", "Error field: operation; placeholder {operation}.";
    ERROR_FILE = "error.file", "Error field: file; placeholder {path}.";
    ERROR_CAUSE = "error.cause", "Error field: cause; placeholder {cause}.";
    ERROR_NEXT = "error.next", "Error field: next action; placeholder {action}.";
    ERROR_DETAILS = "error.details", "Heading of the copyable technical detail.";
    ERROR_NO_DETAILS = "error.no_details", "Placeholder when no technical detail exists.";
    ERROR_NEXT_VERIFICATION_NEGATIVE = "error.next.verification-negative", "Fallback next action for a negative verification result.";
    ERROR_NEXT_USAGE = "error.next.usage", "Fallback next action for invalid usage.";
    ERROR_NEXT_INPUT_UNAVAILABLE = "error.next.input-unavailable", "Fallback next action for an unreadable input.";
    ERROR_NEXT_PASSWORD = "error.next.password", "Fallback next action for password problems.";
    ERROR_NEXT_UNSUPPORTED_INPUT = "error.next.unsupported-input", "Fallback next action for unsupported input.";
    ERROR_NEXT_OUTPUT_COLLISION = "error.next.output-collision", "Fallback next action for an existing output.";
    ERROR_NEXT_BATCH_PARTIAL_FAILURE = "error.next.batch-partial-failure", "Fallback next action for partial batch failure.";
    ERROR_NEXT_CANCELLED = "error.next.cancelled", "Fallback next action for a cancelled operation.";
    ERROR_NEXT_INTERNAL = "error.next.internal", "Fallback next action for an internal failure.";

    OPERATION_OPEN_FILES = "operation.open_files", "Operation label: opening files.";
    OPERATION_SAVE_RECENT = "operation.save_recent", "Operation label: saving recent files.";
    OPERATION_SAVE_SETTINGS = "operation.save_settings", "Operation label: saving settings.";
    OPERATION_DEMO = "operation.demo", "Operation label: the demo job.";

    JOBS_TITLE = "jobs.title", "Background job list title.";
    JOBS_PROGRESS = "jobs.progress", "Job progress counts; placeholders {done} and {total}.";
    JOBS_INDETERMINATE = "jobs.indeterminate", "Indeterminate progress label.";
    JOBS_CANCEL = "jobs.cancel", "Cancel job button.";
    JOBS_CANCELLING = "jobs.cancelling", "Cancel-in-progress state.";
    JOBS_CANCELLED = "jobs.cancelled", "Terminal job state: cancelled.";
    JOBS_DONE = "jobs.done", "Terminal job state: succeeded.";
    JOBS_FAILED = "jobs.failed", "Terminal job state: failed.";
    JOBS_NONE = "jobs.none", "Empty job list.";
    JOBS_DEMO = "jobs.demo", "Label of the synthetic demo job.";
    JOBS_FAILED_DETAIL = "jobs.failed_detail", "Failed job message; placeholder {detail}.";
    JOBS_ACKNOWLEDGED = "jobs.acknowledged", "Cancel acknowledged indicator.";
    JOBS_CLEAR_FINISHED = "jobs.clear_finished", "Remove finished jobs from the list.";

    PALETTE_TITLE = "palette.title", "Command palette title.";
    A11Y_PALETTE_QUERY = "a11y.palette_query", "Accessible name of the command palette query field.";
    PALETTE_HINT = "palette.hint", "Command palette input hint.";
    PALETTE_EMPTY = "palette.empty", "Command palette: no matches.";
    PALETTE_GROUP_SHELL = "palette.group_shell", "Command palette group: shell commands.";
    PALETTE_GROUP_NAVIGATION = "palette.group_navigation", "Command palette group: navigation.";
    PALETTE_GROUP_FILES = "palette.group_files", "Command palette group: file actions.";

    PICKER_TITLE = "picker.title", "File picker dialog title.";
    PICKER_UP = "picker.up", "File picker: parent folder.";
    PICKER_OPEN = "picker.open", "File picker: open selected file.";
    PICKER_CANCEL = "picker.cancel", "File picker: cancel.";
    PICKER_EMPTY = "picker.empty", "File picker: empty folder.";
    PICKER_PATH = "picker.path", "File picker: path input label.";
    PICKER_LOCATION = "picker.location", "File picker: current location; placeholder {path}.";
    PICKER_NOT_A_DIR = "picker.not_a_dir", "File picker: path is not a folder; placeholder {path}.";
    PICKER_UNREADABLE = "picker.unreadable", "File picker: folder read error; placeholder {detail}.";

    FILES_UNSUPPORTED = "files.unsupported", "Unsupported file message; placeholder {name}.";
    FILES_MISSING = "files.missing", "Missing file message; placeholder {name}.";
    FILES_CSV_ERROR = "files.csv_error", "File-list read error; placeholder {detail}.";
    FILES_OPENED = "files.opened", "Opened-files summary; placeholder {count}.";
    FILES_ALREADY_OPEN = "files.already_open", "Already-open file message; placeholder {name}.";
    FILES_DROP_TO_OPEN = "files.drop_to_open", "Overlay hint while dragging files over the window.";
    FILES_SKIPPED_TITLE = "files.skipped_title", "Title of the skipped-files summary.";
    FILES_SKIPPED_UNSUPPORTED = "files.skipped_unsupported", "Skipped unsupported entry; placeholder {name}.";
    FILES_SKIPPED_MISSING = "files.skipped_missing", "Skipped missing entry; placeholder {name}.";
    FILES_LIST_EMPTY = "files.list_empty", "A path list contained no entries.";

    SCREEN_PLACEHOLDER_BODY = "screen.placeholder_body", "Placeholder screen body.";
    SCREEN_NOT_IMPLEMENTED = "screen.not_implemented", "Not-implemented marker.";
    SCREEN_DEMO_TITLE = "screen.demo_title", "Title of the registration demo screen.";
    SCREEN_DEMO_ABOUT = "screen.demo_about", "Description of the registration demo screen.";
    SCREEN_DEMO_BODY = "screen.demo_body", "Body of the registration demo screen.";

    PAGES_TITLE = "pages.title", "Pages screen heading.";
    PAGES_SUBTITLE = "pages.subtitle", "Pages screen introduction.";
    PAGES_TOOL = "pages.tool", "Tool selector label.";
    PAGES_TOOL_MERGE = "pages.tool.merge", "Tool name: merge.";
    PAGES_TOOL_SPLIT = "pages.tool.split", "Tool name: split.";
    PAGES_TOOL_EXTRACT = "pages.tool.extract", "Tool name: extract.";
    PAGES_TOOL_ROTATE = "pages.tool.rotate", "Tool name: rotate.";
    PAGES_TOOL_MIX = "pages.tool.mix", "Tool name: mix.";
    PAGES_INPUTS = "pages.inputs", "Input list heading.";
    PAGES_INPUT_PATH = "pages.input_path", "Input row: file path field.";
    PAGES_INPUT_PAGES = "pages.input_pages", "Input row: page-range field.";
    PAGES_INPUT_PAGES_HINT = "pages.input_pages_hint", "Hint for the page-range field.";
    PAGES_INPUT_PATH_ROW = "pages.input_path_row", "File path field for row {number}; contains the visible 'File path' hint plus the row number.";
    PAGES_INPUT_PAGES_ROW = "pages.input_pages_row", "Page range field for input row {number}.";
    PAGES_ADD_INPUT = "pages.add_input", "Add an input row.";
    PAGES_REMOVE_INPUT = "pages.remove_input", "Remove an input row.";
    PAGES_MOVE_UP = "pages.move_up", "Move an input row up.";
    PAGES_MOVE_DOWN = "pages.move_down", "Move an input row down.";
    PAGES_OPTIONS = "pages.options", "Options section heading.";
    PAGES_OUTPUT = "pages.output", "Output section heading.";
    PAGES_MERGE_OUTLINES = "pages.merge_outlines", "Merge option: bookmark handling.";
    PAGES_OUTLINES_KEEP = "pages.outlines.keep", "Bookmark policy: keep.";
    PAGES_OUTLINES_DROP = "pages.outlines.drop", "Bookmark policy: drop.";
    PAGES_OUTLINES_PREFIX = "pages.outlines.prefix", "Bookmark policy: keep with source prefix.";
    PAGES_MERGE_FORMS = "pages.merge_forms", "Merge option: form-field handling.";
    PAGES_FORMS_RENAME = "pages.forms.rename", "Form policy: keep and rename duplicates.";
    PAGES_FORMS_DROP = "pages.forms.drop", "Form policy: drop forms.";
    PAGES_FORMS_FAIL = "pages.forms.fail", "Form policy: fail on collision.";
    PAGES_BLANK_PAGES = "pages.blank_pages", "Merge option: number of blank pages.";
    PAGES_BLANK_AFTER = "pages.blank_after", "Merge option: blank page position.";
    PAGES_BLANK_SIZE = "pages.blank_size", "Merge option: blank page size.";
    PAGES_SIZE_LETTER = "pages.size.letter", "Page size: US Letter.";
    PAGES_SIZE_A4 = "pages.size.a4", "Page size: A4.";
    PAGES_SPLIT_MODE = "pages.split_mode", "Split option: boundary mode.";
    PAGES_SPLIT_AT = "pages.split.at", "Split mode: at page numbers.";
    PAGES_SPLIT_EVERY = "pages.split.every", "Split mode: every N pages.";
    PAGES_SPLIT_TARGET = "pages.split.target", "Split mode: target size.";
    PAGES_SPLIT_BOOKMARKS = "pages.split.bookmarks", "Split mode: bookmark level.";
    PAGES_BOOKMARK_LEVEL = "pages.bookmark_level", "Split option: bookmark level.";
    PAGES_BOOKMARK_REGEX = "pages.bookmark_regex", "Split option: bookmark title filter.";
    PAGES_EXTRACT_PAGES = "pages.extract_pages", "Extract option: pages.";
    PAGES_EXTRACT_SEPARATE = "pages.extract_separate", "Extract option: separate files.";
    PAGES_ROTATE_ANGLE = "pages.rotate_angle", "Rotate option: angle.";
    PAGES_ROTATE_MODE = "pages.rotate_mode", "Rotate option: interpretation.";
    PAGES_ROTATE_ABSOLUTE = "pages.rotate.absolute", "Rotate mode: set rotation.";
    PAGES_ROTATE_DELTA = "pages.rotate.delta", "Rotate mode: add to rotation.";
    PAGES_MIX_REVERSE = "pages.mix_reverse", "Mix option: reverse inputs.";
    PAGES_OUT_STEM = "pages.out_stem", "Output name prefix field.";
    PAGES_OUT_DIR = "pages.out_dir", "Output folder field.";
    PAGES_OUT_DIR_HINT = "pages.out_dir_hint", "Hint for the output folder.";
    PAGES_OVERWRITE = "pages.overwrite", "Overwrite checkbox.";
    PAGES_DRY_RUN = "pages.dry_run", "Dry-run checkbox.";
    PAGES_PASSWORD = "pages.password", "Password field.";
    PAGES_RUN = "pages.run", "Run button.";
    PAGES_CANCEL = "pages.cancel", "Cancel button.";
    PAGES_PROGRESS = "pages.progress", "Progress bar accessible name.";
    PAGES_IDLE = "pages.idle", "Idle status line.";
    PAGES_RESULT = "pages.result", "Result section heading.";
    PAGES_OUTPUTS = "pages.outputs", "Outputs list heading.";
    PAGES_NO_OUTPUTS = "pages.no_outputs", "Empty outputs placeholder.";
    PAGES_DONE = "pages.done", "Finished summary; placeholder {count}.";
    PAGES_CANCELLED = "pages.cancelled", "Cancelled status.";
    PAGES_JOB_LABEL = "pages.job_label", "Background job label; placeholder {tool}.";
    PAGES_PLAN_ONLY = "pages.plan_only", "Dry-run outputs heading.";
    PAGES_WARNINGS = "pages.warnings", "Warnings heading.";
    PAGES_A11Y_INPUT_LIST = "pages.a11y.input_list", "Accessible name of the input list.";

    COMPARE_SUBTITLE = "compare.subtitle", "Compare screen introduction.";
    COMPARE_INPUTS = "compare.inputs", "Compare inputs heading.";
    COMPARE_LEFT_FILE = "compare.left_file", "Left document path label.";
    COMPARE_RIGHT_FILE = "compare.right_file", "Right document path label.";
    COMPARE_PATH_HINT = "compare.path_hint", "Hint for a document path field.";
    COMPARE_LEFT_PASSWORD = "compare.left_password", "Left document password label.";
    COMPARE_RIGHT_PASSWORD = "compare.right_password", "Right document password label.";
    COMPARE_PASSWORD_HINT = "compare.password_hint", "Hint for password fields.";
    COMPARE_NEED_INPUTS = "compare.need_inputs", "Validation message when a document path is missing.";
    COMPARE_START = "compare.start", "Start comparison button.";
    COMPARE_CANCEL = "compare.cancel", "Cancel comparison button.";
    COMPARE_JOB_LABEL = "compare.job_label", "Background job label for a comparison.";
    COMPARE_IDLE = "compare.idle", "Idle status line.";
    COMPARE_CANCELLED = "compare.cancelled", "Cancelled status.";
    COMPARE_VIEW = "compare.view", "View mode selector label.";
    COMPARE_VIEW_SIDE_BY_SIDE = "compare.view.side_by_side", "View mode: side by side.";
    COMPARE_VIEW_OVERLAY = "compare.view.overlay", "View mode: overlay.";
    COMPARE_OVERLAY_OPACITY = "compare.overlay_opacity", "Overlay opacity slider.";
    COMPARE_ZOOM = "compare.zoom", "Zoom label.";
    COMPARE_ZOOM_IN = "compare.zoom_in", "Zoom-in button.";
    COMPARE_ZOOM_OUT = "compare.zoom_out", "Zoom-out button.";
    COMPARE_ZOOM_RESET = "compare.zoom_reset", "Reset-zoom button.";
    COMPARE_PAGE_PREV = "compare.page_prev", "Previous-page button.";
    COMPARE_PAGE_NEXT = "compare.page_next", "Next-page button.";
    COMPARE_PAGE_INDICATOR = "compare.page_indicator", "Aligned page indicator; placeholders {page} and {total}.";
    COMPARE_LEFT_LABEL = "compare.left_label", "Label above the left page; placeholder {name}.";
    COMPARE_RIGHT_LABEL = "compare.right_label", "Label above the right page; placeholder {name}.";
    COMPARE_ONLY_LEFT = "compare.only_left", "Placeholder when a page exists only in the left document.";
    COMPARE_ONLY_RIGHT = "compare.only_right", "Placeholder when a page exists only in the right document.";
    COMPARE_NO_PAGE_DATA = "compare.no_page_data", "Placeholder when no page can be shown.";
    COMPARE_SUMMARY = "compare.summary", "Run summary; placeholders {regions}, {pages}, {sizes}, {one_sided}.";
    COMPARE_IDENTICAL = "compare.identical", "Identical-documents note.";
    COMPARE_DIFFERENCES = "compare.differences", "Difference list heading.";
    COMPARE_NO_DIFFERENCES = "compare.no_differences", "Empty difference list placeholder.";
    COMPARE_ENTRY_PAGE_COUNT = "compare.entry.page_count", "List entry: page count; placeholders {left} and {right}.";
    COMPARE_ENTRY_PAGE_SIZE = "compare.entry.page_size", "List entry: page size; placeholders {page}, {left}, {right}.";
    COMPARE_ENTRY_ONE_SIDED = "compare.entry.one_sided", "List entry: one-sided page; placeholders {page} and {side}.";
    COMPARE_ENTRY_RENDER_ERROR = "compare.entry.render_error", "List entry: unrenderable page; placeholder {page}.";
    COMPARE_ENTRY_REGION = "compare.entry.region", "List entry: difference region; placeholders {page}, {x}, {y}, {width}, {height}.";
    COMPARE_SIDE_LEFT = "compare.side.left", "Side name: left.";
    COMPARE_SIDE_RIGHT = "compare.side.right", "Side name: right.";
    COMPARE_SIDE_BOTH = "compare.side.both", "Side name: both documents.";
    COMPARE_EXPORT = "compare.export", "Export section heading.";
    COMPARE_EXPORT_HINT = "compare.export_hint", "Hint for the export path field.";
    COMPARE_EXPORT_BUTTON = "compare.export_button", "Export report button.";
    COMPARE_EXPORT_OK = "compare.export_ok", "Export success; placeholder {path}.";
    COMPARE_EXPORT_FAILED = "compare.export_failed", "Export failure; placeholder {detail}.";
    COMPARE_EXPORT_SAME_AS_INPUT = "compare.export_same_as_input", "Export path equals an input path.";
    COMPARE_HELP_TITLE = "compare.help_title", "Comparison help section title.";
    COMPARE_HELP_BODY = "compare.help_body", "Comparison help introduction.";
    COMPARE_HELP_PARAMETERS = "compare.help_parameters", "Detection parameters explanation.";
    COMPARE_HELP_LIMIT_VISUAL = "compare.help.limit_visual", "Limitation: visual only.";
    COMPARE_HELP_LIMIT_ANTIALIAS = "compare.help.limit_antialias", "Limitation: antialiasing noise.";
    COMPARE_HELP_LIMIT_SIZE = "compare.help.limit_size", "Limitation: page-size mismatches.";
    COMPARE_HELP_LIMIT_CONTENT = "compare.help.limit_content", "Limitation: non-visual content.";
    COMPARE_OTHER_TOOLS = "compare.other_tools", "Other editing tools section title.";
    COMPARE_OTHER_TOOLS_BODY = "compare.other_tools_body", "Other editing tools placeholder explanation.";
    A11Y_COMPARE_LEFT_IMAGE = "a11y.compare_left_image", "Accessible name of the rendered left page.";
    A11Y_COMPARE_RIGHT_IMAGE = "a11y.compare_right_image", "Accessible name of the rendered right page.";
    A11Y_COMPARE_OVERLAY_IMAGE = "a11y.compare_overlay_image", "Accessible name of the overlaid pages.";
    A11Y_COMPARE_DIFFERENCE_LIST = "a11y.compare_difference_list", "Accessible name of the difference list.";

    EDITING_MODE = "editing.mode", "Editing workspace mode selector label.";
    EDITING_MODE_COMPARE = "editing.mode.compare", "Editing mode: visual compare.";
    EDITING_MODE_INSERT = "editing.mode.insert", "Editing mode: insert tools.";
    EDITING_MODE_EDIT = "editing.mode.edit", "Editing mode: in-place editor.";

    EDIT_SUBTITLE = "edit.subtitle", "In-place editor introduction.";
    EDIT_INPUTS = "edit.inputs", "Editor document heading.";
    EDIT_PASSWORD = "edit.password", "Editor password label.";
    EDIT_OPEN = "edit.open", "Open a document for editing.";
    EDIT_TOOL = "edit.tool", "Editor tool selector label.";
    EDIT_TOOL_TEXT = "edit.tool.text", "Tool: edit existing text.";
    EDIT_TOOL_INSERT_TEXT = "edit.tool.insert_text", "Tool: insert a text box.";
    EDIT_TOOL_INSERT_IMAGE = "edit.tool.insert_image", "Tool: insert an image.";
    EDIT_TOOL_SELECT = "edit.tool.select", "Tool: select and manipulate objects.";
    EDIT_PAGES = "edit.pages", "Editor page list heading.";
    EDIT_PAGE = "edit.page", "Page indicator; placeholders {page} and {total}.";
    EDIT_PAGE_PREV = "edit.page_prev", "Previous editor page.";
    EDIT_PAGE_NEXT = "edit.page_next", "Next editor page.";
    EDIT_ZOOM = "edit.zoom", "Editor zoom label; placeholder {percent}.";
    EDIT_ZOOM_IN = "edit.zoom_in", "Editor zoom-in button.";
    EDIT_ZOOM_OUT = "edit.zoom_out", "Editor zoom-out button.";
    EDIT_OBJECTS = "edit.objects", "Page object list heading.";
    EDIT_OBJECT_NONE = "edit.object_none", "Empty page object list.";
    EDIT_OBJECT_ENTRY = "edit.object_entry", "Object list row; placeholders {id}, {kind}, {text}.";
    EDIT_CLEAR_SELECTION = "edit.clear_selection", "Clear object selection button.";
    EDIT_TEXT = "edit.text", "Text field label.";
    EDIT_APPLY_TEXT = "edit.apply_text", "Apply text edit button.";
    EDIT_INSERT_TEXT = "edit.insert_text", "Insert text box button.";
    EDIT_IMAGE_FILE = "edit.image_file", "Image file field label.";
    EDIT_INSERT_IMAGE = "edit.insert_image", "Insert image button.";
    EDIT_FONT_FAMILY = "edit.font_family", "Font family selector label.";
    EDIT_FONT_STYLE = "edit.font_style", "Font style selector label.";
    EDIT_STYLE_REGULAR = "edit.style.regular", "Font style: regular.";
    EDIT_STYLE_BOLD = "edit.style.bold", "Font style: bold.";
    EDIT_STYLE_ITALIC = "edit.style.italic", "Font style: italic.";
    EDIT_STYLE_BOLD_ITALIC = "edit.style.bold_italic", "Font style: bold italic.";
    EDIT_FONT_SIZE = "edit.font_size", "Font size label.";
    EDIT_POSITION_X = "edit.position.x", "X coordinate field.";
    EDIT_POSITION_Y = "edit.position.y", "Y coordinate field.";
    EDIT_SIZE_W = "edit.size.width", "Width field.";
    EDIT_SIZE_H = "edit.size.height", "Height field.";
    EDIT_MOVE_DX = "edit.move.dx", "Horizontal move delta.";
    EDIT_MOVE_DY = "edit.move.dy", "Vertical move delta.";
    EDIT_RESIZE_SX = "edit.resize.sx", "Horizontal scale factor.";
    EDIT_RESIZE_SY = "edit.resize.sy", "Vertical scale factor.";
    EDIT_MOVE = "edit.move", "Move selected objects button.";
    EDIT_RESIZE = "edit.resize", "Resize selected objects button.";
    EDIT_DELETE = "edit.delete", "Delete selected objects button.";
    EDIT_CUT = "edit.cut", "Cut selected objects button.";
    EDIT_COPY = "edit.copy", "Copy selected objects button.";
    EDIT_PASTE = "edit.paste", "Paste button.";
    EDIT_UNDO = "edit.undo", "Undo button.";
    EDIT_REDO = "edit.redo", "Redo button.";
    EDIT_HISTORY = "edit.history", "Undo/redo depth; placeholders {undo} and {redo}.";
    EDIT_GEOMETRY = "edit.geometry", "Page geometry heading.";
    EDIT_SCOPE = "edit.scope", "Geometry scope selector.";
    EDIT_SCOPE_SELECTED = "edit.scope.selected", "Geometry scope: selected page.";
    EDIT_SCOPE_ALL = "edit.scope.all", "Geometry scope: all pages.";
    EDIT_GEOMETRY_WIDTH = "edit.geometry.width", "Page width field.";
    EDIT_GEOMETRY_HEIGHT = "edit.geometry.height", "Page height field.";
    EDIT_MARGIN = "edit.margin", "Page margin field.";
    EDIT_ROTATION = "edit.rotation", "Page rotation field.";
    EDIT_ORIENT_PORTRAIT = "edit.orient.portrait", "Set portrait orientation.";
    EDIT_ORIENT_LANDSCAPE = "edit.orient.landscape", "Set landscape orientation.";
    EDIT_APPLY_GEOMETRY = "edit.geometry.apply", "Apply page geometry button.";
    EDIT_EXTRACT_PAGES = "edit.extract.pages", "Extract selected pages button.";
    EDIT_EXTRACT_IMAGES = "edit.extract.images", "Extract embedded images button.";
    EDIT_EXTRACT_IMAGES_DONE = "edit.extract.images_done", "Extraction result; placeholder {count}.";
    EDIT_EXTRACT_PAGE_LIST = "edit.extract.page_list", "Page list field for extraction.";
    EDIT_SAVE_PATH = "edit.save.path", "Save path field.";
    EDIT_SAVE_AS = "edit.save.as", "Save As button.";
    EDIT_SAVE_OVERWRITE = "edit.save.overwrite", "Save / overwrite input button.";
    EDIT_SAVE_CONFIRM = "edit.save.confirm", "Explicit overwrite confirmation.";
    EDIT_SAVE_RESULT = "edit.save.result", "Save success; placeholder {path}.";
    EDIT_PREVIEW = "edit.preview", "Editor preview heading.";
    EDIT_REFRESH_PREVIEW = "edit.preview.refresh", "Refresh preview button.";
    EDIT_NO_PREVIEW = "edit.preview.none", "Empty preview placeholder.";
    EDIT_NOTICES = "edit.notices", "Notices heading.";
    EDIT_NO_NOTICES = "edit.notices.none", "Empty notices placeholder.";
    EDIT_WARNINGS = "edit.warnings", "Warnings heading.";
    EDIT_JOB_LABEL = "edit.job.label", "Background job label for editing actions.";
    EDIT_JOB_IDLE = "edit.job.idle", "Idle editing job status.";
    EDIT_JOB_DONE = "edit.job.done", "Completed editing job status.";
    EDIT_JOB_CANCELLED = "edit.job.cancelled", "Cancelled editing job status.";
    EDIT_SCAN_MESSAGE = "edit.non_editable.scan", "Guidance for scanned/image-only pages.";
    EDIT_OUTLINE_MESSAGE = "edit.non_editable.outline", "Guidance for outlined text pages.";
    EDIT_HELP_TITLE = "edit.help.title", "Editing help heading.";
    EDIT_HELP_BODY = "edit.help.body", "Editing help introduction.";
    EDIT_LIMIT_NO_REFLOW = "edit.help.no_reflow", "Limitation: no reflow.";
    EDIT_LIMIT_NO_INHERIT = "edit.help.no_inherit", "Limitation: no style inheritance.";
    EDIT_LIMIT_FONTS = "edit.help.fonts", "Limitation: font availability and substitution.";
    EDIT_LIMIT_VECTORS = "edit.help.vectors", "Limitation: vector operator scope.";
    EDIT_LIMIT_ENCODING = "edit.help.encoding", "Limitation: text encoding.";
    EDIT_SHORTCUTS = "edit.shortcuts", "Editor keyboard shortcut help.";
    A11Y_EDIT_CANVAS = "a11y.edit.canvas", "Accessible name of the editable page canvas.";
    A11Y_EDIT_OBJECT_LIST = "a11y.edit.object_list", "Accessible name of the object list.";
    A11Y_EDIT_PAGE_LIST = "a11y.edit.page_list", "Accessible name of the page list.";
    A11Y_EDIT_TEXT_FIELD = "a11y.edit.text_field", "Accessible name of the text editing field.";
    A11Y_EDIT_RESIZE_HANDLE = "a11y.edit.resize_handle", "Accessible name of the canvas resize handle.";
    A11Y_EDIT_FONT_FAMILY_INPUT = "a11y.edit.font_family_input", "Accessible name of the font family text field.";
    A11Y_EDIT_FONT_FAMILY_PICKER = "a11y.edit.font_family_picker", "Accessible name of the font family picker.";

    INSERT_TITLE = "insert.title", "Insert tools heading.";
    INSERT_SUBTITLE = "insert.subtitle", "Insert tools introduction.";
    INSERT_TOOL = "insert.tool", "Tool selector label.";
    INSERT_TOOL_WATERMARK = "insert.tool.watermark", "Tool name: watermark.";
    INSERT_TOOL_HEADER_FOOTER = "insert.tool.header_footer", "Tool name: header and footer.";
    INSERT_TOOL_PAGE_NUMBERS = "insert.tool.page_numbers", "Tool name: page numbers.";
    INSERT_TOOL_INSERT_PAGES = "insert.tool.insert_pages", "Tool name: insert pages.";
    INSERT_TOOL_INSERT_IMAGE = "insert.tool.insert_image", "Tool name: insert image.";
    INSERT_TOOL_INSERT_LINK = "insert.tool.insert_link", "Tool name: insert link.";
    INSERT_TOOL_FLATTEN = "insert.tool.flatten", "Tool name: flatten.";
    INSERT_INPUTS = "insert.inputs", "Input section heading.";
    INSERT_INPUTS_HINT = "insert.inputs_hint", "Hint for the multi-line input list.";
    INSERT_PASSWORD = "insert.password", "Password field label.";
    INSERT_PASSWORD_HINT = "insert.password_hint", "Hint for the password field.";
    INSERT_PAGES = "insert.pages", "Page-range field label.";
    INSERT_PAGES_HINT = "insert.pages_hint", "Hint for page-range fields.";
    INSERT_TEXT = "insert.text", "Text field label.";
    INSERT_IMAGE = "insert.image", "Image file field label.";
    INSERT_POSITION = "insert.position", "Placement selector label.";
    INSERT_FONT = "insert.font", "Font selector label.";
    INSERT_SIZE = "insert.size", "Font size label.";
    INSERT_COLOR = "insert.color", "Colour selector label.";
    INSERT_COLOR_R = "insert.color.r", "Red component label.";
    INSERT_COLOR_G = "insert.color.g", "Green component label.";
    INSERT_COLOR_B = "insert.color.b", "Blue component label.";
    INSERT_OPACITY = "insert.opacity", "Opacity slider label.";
    INSERT_ROTATION = "insert.rotation", "Rotation label.";
    INSERT_SCALE = "insert.scale", "Image scale label.";
    INSERT_HEADER = "insert.header", "Header template field label.";
    INSERT_FOOTER = "insert.footer", "Footer template field label.";
    INSERT_ALIGN = "insert.align", "Alignment selector label.";
    INSERT_MARGIN_TOP = "insert.margin_top", "Top margin label.";
    INSERT_MARGIN_BOTTOM = "insert.margin_bottom", "Bottom margin label.";
    INSERT_MARGIN_LEFT = "insert.margin_left", "Left margin label.";
    INSERT_MARGIN_RIGHT = "insert.margin_right", "Right margin label.";
    INSERT_NUMBER_FORMAT = "insert.number_format", "Page-number template label.";
    INSERT_NUMBER_START = "insert.number_start", "First page number label.";
    INSERT_SOURCE = "insert.source", "Source document field label.";
    INSERT_SOURCE_PAGES = "insert.source_pages", "Source page-range field label.";
    INSERT_INSERT_POSITION = "insert.insert_position", "Insertion position field label.";
    INSERT_POSITION_HINT = "insert.position_hint", "Hint for the insertion position field.";
    INSERT_WIDTH = "insert.width", "Image width label.";
    INSERT_HEIGHT = "insert.height", "Image height label.";
    INSERT_URL = "insert.url", "Link target field label.";
    INSERT_REGION = "insert.region", "Link region field label.";
    INSERT_LINK_TEXT = "insert.link_text", "Link text field label.";
    INSERT_BORDER_WIDTH = "insert.border_width", "Link border width label.";
    INSERT_BORDER_COLOR = "insert.border_color", "Link border colour label.";
    INSERT_HIGHLIGHT = "insert.highlight", "Link highlight selector label.";
    INSERT_FLATTEN_LINKS = "insert.flatten_links", "Flatten inserted links checkbox.";
    INSERT_FLATTEN_CONFIRM = "insert.flatten_confirm", "Destructive flatten confirmation checkbox.";
    INSERT_FORMS = "insert.forms", "Flatten forms checkbox.";
    INSERT_ANNOTATIONS = "insert.annotations", "Flatten annotations checkbox.";
    INSERT_LINKS = "insert.links", "Flatten links checkbox.";
    INSERT_OUTPUT = "insert.output", "Explicit output path label.";
    INSERT_OUTPUT_HINT = "insert.output_hint", "Hint for the output path field.";
    INSERT_OUT_DIR = "insert.out_dir", "Output folder label.";
    INSERT_OUT_DIR_HINT = "insert.out_dir_hint", "Hint for the output folder field.";
    INSERT_OVERWRITE = "insert.overwrite", "Overwrite checkbox.";
    INSERT_DRY_RUN = "insert.dry_run", "Dry-run checkbox.";
    INSERT_FLATTEN = "insert.flatten", "Flatten-after-operation checkbox.";
    INSERT_PREVIEW = "insert.preview", "Preview section heading.";
    INSERT_PREVIEW_NOTE = "insert.preview_note", "Note that the preview shows parameters, not a rendered page.";
    INSERT_RUN = "insert.run", "Run button.";
    INSERT_CANCEL = "insert.cancel", "Cancel button.";
    INSERT_IDLE = "insert.idle", "Idle status line.";
    INSERT_PROGRESS = "insert.progress", "Progress bar accessible name.";
    INSERT_RESULT = "insert.result", "Result section heading.";
    INSERT_OUTPUTS = "insert.outputs", "Outputs list heading.";
    INSERT_NO_OUTPUTS = "insert.no_outputs", "Empty outputs placeholder.";
    INSERT_WARNINGS = "insert.warnings", "Warnings heading.";
    INSERT_CANCELLED = "insert.cancelled", "Cancelled status.";
    INSERT_JOB_LABEL = "insert.job_label", "Background job label.";
    INSERT_PLAN_ONLY = "insert.plan_only", "Dry-run outputs note.";
    INSERT_PRESETS = "insert.presets", "Presets section heading.";
    INSERT_PRESET_NAME = "insert.preset_name", "Preset name field label.";
    INSERT_PRESET_SAVE = "insert.preset_save", "Save-preset button.";
    INSERT_PRESET_LOAD = "insert.preset_load", "Load-preset button.";
    INSERT_RECENT = "insert.recent", "Recent settings heading.";
    INSERT_NO_RECENT = "insert.no_recent", "Empty recent settings placeholder.";
    INSERT_PRESET_SAVED = "insert.preset_saved", "Preset saved status; placeholder {name}.";
    INSERT_PRESET_LOADED = "insert.preset_loaded", "Preset loaded status; placeholder {name}.";
    INSERT_PRESET_MISSING = "insert.preset_missing", "Preset not found status; placeholder {name}.";
    INSERT_NEED_INPUTS = "insert.need_inputs", "Validation message when no input is listed.";
    A11Y_INSERT_INPUT_LIST = "a11y.insert_input_list", "Accessible name of the multi-line input list.";
    INSERT_POSITION_TOP_LEFT = "insert.position.top_left", "Placement option: top left.";
    INSERT_POSITION_TOP_CENTER = "insert.position.top_center", "Placement option: top centre.";
    INSERT_POSITION_TOP_RIGHT = "insert.position.top_right", "Placement option: top right.";
    INSERT_POSITION_MIDDLE_LEFT = "insert.position.middle_left", "Placement option: middle left.";
    INSERT_POSITION_CENTER = "insert.position.center", "Placement option: centre.";
    INSERT_POSITION_MIDDLE_RIGHT = "insert.position.middle_right", "Placement option: middle right.";
    INSERT_POSITION_BOTTOM_LEFT = "insert.position.bottom_left", "Placement option: bottom left.";
    INSERT_POSITION_BOTTOM_CENTER = "insert.position.bottom_center", "Placement option: bottom centre.";
    INSERT_POSITION_BOTTOM_RIGHT = "insert.position.bottom_right", "Placement option: bottom right.";
    INSERT_FONT_HELVETICA = "insert.font.helvetica", "Font option: Helvetica.";
    INSERT_FONT_HELVETICA_BOLD = "insert.font.helvetica_bold", "Font option: Helvetica Bold.";
    INSERT_FONT_HELVETICA_OBLIQUE = "insert.font.helvetica_oblique", "Font option: Helvetica Oblique.";
    INSERT_FONT_TIMES = "insert.font.times", "Font option: Times.";
    INSERT_FONT_TIMES_BOLD = "insert.font.times_bold", "Font option: Times Bold.";
    INSERT_FONT_TIMES_ITALIC = "insert.font.times_italic", "Font option: Times Italic.";
    INSERT_FONT_COURIER = "insert.font.courier", "Font option: Courier.";
    INSERT_FONT_COURIER_BOLD = "insert.font.courier_bold", "Font option: Courier Bold.";
    INSERT_ALIGN_LEFT = "insert.align.left", "Alignment option: left.";
    INSERT_ALIGN_CENTER = "insert.align.center", "Alignment option: centre.";
    INSERT_ALIGN_RIGHT = "insert.align.right", "Alignment option: right.";
    INSERT_HIGHLIGHT_NONE = "insert.highlight.none", "Highlight option: none.";
    INSERT_HIGHLIGHT_INVERT = "insert.highlight.invert", "Highlight option: invert.";
    INSERT_HIGHLIGHT_OUTLINE = "insert.highlight.outline", "Highlight option: outline.";
    INSERT_HIGHLIGHT_PUSH = "insert.highlight.push", "Highlight option: push.";

    FORMS_TITLE = "forms.title", "Forms screen heading.";
    FORMS_SUBTITLE = "forms.subtitle", "Forms screen introduction.";
    FORMS_INPUT = "forms.input", "Input section heading.";
    FORMS_INPUT_HINT = "forms.input_hint", "Hint for the input PDF path field.";
    FORMS_PASSWORD = "forms.password", "Password field label.";
    FORMS_PASSWORD_HINT = "forms.password_hint", "Hint for the password field.";
    FORMS_OUT_PATH = "forms.out_path", "Explicit output path label.";
    FORMS_OUT_PATH_HINT = "forms.out_path_hint", "Hint for the output path field.";
    FORMS_OUT_DIR = "forms.out_dir", "Output folder label.";
    FORMS_OUT_DIR_HINT = "forms.out_dir_hint", "Hint for the output folder.";
    FORMS_OVERWRITE = "forms.overwrite", "Overwrite checkbox.";
    FORMS_DRY_RUN = "forms.dry_run", "Dry-run checkbox.";
    FORMS_FIELDS = "forms.fields", "Field list section heading.";
    FORMS_NO_REPORT = "forms.no_report", "Placeholder before inspection.";
    FORMS_EDIT = "forms.edit", "Field editor section heading.";
    FORMS_DATA = "forms.data", "Data exchange section heading.";
    FORMS_TAB_ORDER_SECTION = "forms.tab_order_section", "Tab order section heading.";
    FORMS_RESULT = "forms.result", "Result section heading.";
    FORMS_INSPECT = "forms.inspect", "Inspect button.";
    FORMS_FILL = "forms.fill", "Fill button.";
    FORMS_EXPORT = "forms.export", "Export data button.";
    FORMS_IMPORT = "forms.import", "Import data button.";
    FORMS_RESET = "forms.reset", "Reset all fields button.";
    FORMS_RESET_SUBSET = "forms.reset_subset", "Reset only the selected field checkbox.";
    FORMS_FLATTEN = "forms.flatten", "Flatten button.";
    FORMS_FLATTEN_CONFIRM = "forms.flatten_confirm", "Confirm destructive flatten checkbox.";
    FORMS_FLATTEN_ANNOTATIONS = "forms.flatten_annotations", "Flatten annotations checkbox.";
    FORMS_CREATE = "forms.create", "Create field button.";
    FORMS_EDIT_APPLY = "forms.edit_apply", "Apply field edits button.";
    FORMS_DELETE = "forms.delete", "Delete field button.";
    FORMS_TAB_APPLY = "forms.tab_apply", "Apply tab order button.";
    FORMS_FIELD_NAME = "forms.field_name", "Field name label.";
    FORMS_FIELD_VALUE = "forms.field_value", "Field value label.";
    FORMS_FIELD_TYPE = "forms.field_type", "Field type label.";
    FORMS_FIELD_PAGE = "forms.field_page", "Field page label.";
    FORMS_RECT = "forms.rect", "Widget rectangle label.";
    FORMS_RECT_X = "forms.rect_x", "Rectangle x coordinate.";
    FORMS_RECT_Y = "forms.rect_y", "Rectangle y coordinate.";
    FORMS_RECT_W = "forms.rect_w", "Rectangle width.";
    FORMS_RECT_H = "forms.rect_h", "Rectangle height.";
    FORMS_TOOLTIP = "forms.tooltip", "Tooltip property label.";
    FORMS_DEFAULT = "forms.default", "Default value property label.";
    FORMS_REQUIRED = "forms.required", "Required checkbox.";
    FORMS_READ_ONLY = "forms.read_only", "Read-only checkbox.";
    FORMS_MULTILINE = "forms.multiline", "Multiline checkbox.";
    FORMS_MULTI_SELECT = "forms.multi_select", "Multi-select checkbox.";
    FORMS_OPTIONS = "forms.options", "Choice options label.";
    FORMS_FONT_SIZE = "forms.font_size", "Font size label.";
    FORMS_COLOR = "forms.color", "Text color label.";
    FORMS_COLOR_R = "forms.color_r", "Red colour component field.";
    FORMS_COLOR_G = "forms.color_g", "Green colour component field.";
    FORMS_COLOR_B = "forms.color_b", "Blue colour component field.";
    FORMS_ALIGN = "forms.align", "Text alignment label.";
    FORMS_ACTION = "forms.action", "Push-button action label.";
    FORMS_CAPTION = "forms.caption", "Push-button caption label.";
    FORMS_TYPE_TEXT = "forms.type.text", "Field type: text.";
    FORMS_TYPE_CHECKBOX = "forms.type.checkbox", "Field type: checkbox.";
    FORMS_TYPE_RADIO = "forms.type.radio", "Field type: radio group.";
    FORMS_TYPE_COMBO = "forms.type.combo", "Field type: combo box.";
    FORMS_TYPE_LIST = "forms.type.list", "Field type: list box.";
    FORMS_TYPE_PUSHBUTTON = "forms.type.pushbutton", "Field type: push button.";
    FORMS_TYPE_SIGNATURE = "forms.type.signature", "Field type: signature.";
    FORMS_ALIGN_LEFT = "forms.align.left", "Alignment: left.";
    FORMS_ALIGN_CENTER = "forms.align.center", "Alignment: center.";
    FORMS_ALIGN_RIGHT = "forms.align.right", "Alignment: right.";
    FORMS_DATA_PATH = "forms.data_path", "Data file path label.";
    FORMS_DATA_PATH_HINT = "forms.data_path_hint", "Hint for the data file path.";
    FORMS_DATA_FORMAT = "forms.data_format", "Data format label.";
    FORMS_FORMAT_FDF = "forms.format.fdf", "Data format: FDF.";
    FORMS_FORMAT_XFDF = "forms.format.xfdf", "Data format: XFDF.";
    FORMS_FORMAT_JSON = "forms.format.json", "Data format: JSON.";
    FORMS_FORMAT_CSV = "forms.format.csv", "Data format: CSV.";
    FORMS_MISMATCH = "forms.mismatch", "Mismatch policy label.";
    FORMS_MISMATCH_SKIP = "forms.mismatch.skip", "Mismatch policy: skip.";
    FORMS_MISMATCH_FAIL = "forms.mismatch.fail", "Mismatch policy: fail.";
    FORMS_TAB_PAGE = "forms.tab_page", "Tab order page selector.";
    FORMS_TAB_PAGE_ALL = "forms.tab_page_all", "Tab order scope: whole document.";
    FORMS_TAB_MOVE_UP = "forms.tab_move_up", "Move the tab entry up.";
    FORMS_TAB_MOVE_DOWN = "forms.tab_move_down", "Move the tab entry down.";
    FORMS_TAB_NEXT = "forms.tab_next", "Logical Tab: next field.";
    FORMS_TAB_PREVIOUS = "forms.tab_previous", "Logical Shift+Tab: previous field.";
    FORMS_TAB_CURRENT = "forms.tab_current", "Current logical tab focus; placeholder {name}.";
    FORMS_RUN = "forms.run", "Run button for the active operation.";
    FORMS_CANCEL = "forms.cancel", "Cancel the running job.";
    FORMS_IDLE = "forms.idle", "Idle status line.";
    FORMS_PROGRESS = "forms.progress", "Progress bar accessible name.";
    FORMS_CANCELLED = "forms.cancelled", "Cancelled status.";
    FORMS_OUTPUTS = "forms.outputs", "Outputs list heading.";
    FORMS_NO_OUTPUTS = "forms.no_outputs", "Empty outputs placeholder.";
    FORMS_WARNINGS = "forms.warnings", "Warnings heading.";
    FORMS_JOB_LABEL = "forms.job_label", "Background job label; placeholder {action}.";
    FORMS_NEED_REPORT = "forms.need_report", "Validation message: inspect first.";
    FORMS_PLAN_ONLY = "forms.plan_only", "Dry-run outputs heading.";
    FORMS_MISMATCH_REPORT = "forms.mismatch_report", "Import mismatch report heading.";
    FORMS_APPLIED = "forms.applied", "Applied field count; placeholder {count}.";
    FORMS_MISSING_IN_DOCUMENT = "forms.missing_in_document", "Mismatch list: data fields absent from the document.";
    FORMS_MISSING_IN_DATA = "forms.missing_in_data", "Mismatch list: document fields absent from the data.";
    FORMS_FIELDS_COUNT = "forms.fields_count", "Field count summary; placeholder {count}.";
    FORMS_FIELD_ROW = "forms.field_row", "Field list row; placeholders {name}, {kind}, {page}, {value}, {tab}.";
    FORMS_NO_VALUE = "forms.no_value", "Placeholder for an empty field value.";
    FORMS_TAB_ENTRY = "forms.tab_entry", "Tab order entry; placeholders {index} and {name}.";
    FORMS_PAGE_OPTION = "forms.page_option", "Page selector entry; placeholder {page}.";
    FORMS_XFA_PRESENT = "forms.xfa_present", "XFA limitation note.";
    FORMS_PUSH_BUTTON_NOTE = "forms.push_button_note", "Push-button limitation note.";
    FORMS_SIGNATURE_NOTE = "forms.signature_note", "Signature-field limitation note.";
    FORMS_CONFIRM_HINT = "forms.confirm_hint", "Hint that flatten needs explicit confirmation.";
    A11Y_FORMS_FIELD_LIST = "a11y.forms_field_list", "Accessible name of the form field list.";
    A11Y_FORMS_TAB_LIST = "a11y.forms_tab_list", "Accessible name of the tab order list.";

    SECURITY_SUBTITLE = "security.subtitle", "Security screen introduction.";
    SECURITY_INPUT = "security.input", "Input document label.";
    SECURITY_INPUT_HINT = "security.input_hint", "Hint for the input path field.";
    SECURITY_CURRENT_PASSWORD = "security.current_password", "Current document password label.";
    SECURITY_CURRENT_PASSWORD_HINT = "security.current_password_hint", "Hint for the current password field.";
    SECURITY_OUTPUT = "security.output", "Output path label.";
    SECURITY_OUTPUT_HINT = "security.output_hint", "Hint for the output path field.";
    SECURITY_OUT_DIR = "security.out_dir", "Output folder label.";
    SECURITY_OUT_DIR_HINT = "security.out_dir_hint", "Hint for the output folder field.";
    SECURITY_OVERWRITE = "security.overwrite", "Overwrite checkbox.";
    SECURITY_DRY_RUN = "security.dry_run", "Dry-run checkbox.";
    SECURITY_PROTECTION = "security.protection", "Protection status section heading.";
    SECURITY_NOT_INSPECTED = "security.not_inspected", "Placeholder before inspection.";
    SECURITY_PROTECTION_INPUT = "security.protection_input", "Input protection line; placeholder {status}.";
    SECURITY_PROTECTION_OUTPUT = "security.protection_output", "Output protection line; placeholder {status}.";
    SECURITY_STATUS_ENCRYPTED = "security.status_encrypted", "Encrypted status; placeholders {version}, {revision}.";
    SECURITY_STATUS_PLAIN = "security.status_plain", "Not-encrypted status.";
    SECURITY_STATUS_UNKNOWN = "security.status_unknown", "Unknown protection status.";
    SECURITY_PERMISSIONS = "security.permissions", "Permissions section heading.";
    SECURITY_PERMISSIONS_HINT = "security.permissions_hint", "Explanation of the permission checkboxes.";
    SECURITY_NEW_PASSWORDS = "security.new_passwords", "New passwords section heading.";
    SECURITY_USER_PASSWORD = "security.user_password", "Open (user) password label.";
    SECURITY_USER_PASSWORD_HINT = "security.user_password_hint", "Hint for the open password field.";
    SECURITY_OWNER_PASSWORD = "security.owner_password", "Owner password label.";
    SECURITY_OWNER_PASSWORD_HINT = "security.owner_password_hint", "Hint for the owner password field.";
    SECURITY_EMPTY_USER_WARNING = "security.empty_user_warning", "Warning for an empty open password.";
    SECURITY_EMPTY_OWNER_WARNING = "security.empty_owner_warning", "Warning for an empty owner password.";
    SECURITY_CONFIRM_REMOVE = "security.confirm_remove", "Confirmation checkbox for removing protection.";
    SECURITY_INSPECT = "security.inspect", "Inspect button.";
    SECURITY_ENCRYPT = "security.encrypt", "Encrypt button.";
    SECURITY_UPDATE = "security.update", "Update permissions button.";
    SECURITY_DECRYPT = "security.decrypt", "Remove protection button.";
    SECURITY_CANCEL = "security.cancel", "Cancel the running job.";
    SECURITY_JOB_LABEL = "security.job_label", "Background job label; placeholder {action}.";
    SECURITY_IDLE = "security.idle", "Idle status line.";
    SECURITY_RESULT = "security.result", "Result section heading.";
    SECURITY_OUTPUTS = "security.outputs", "Outputs list heading.";
    SECURITY_NO_OUTPUTS = "security.no_outputs", "Empty outputs placeholder.";
    SECURITY_PLAN_ONLY = "security.plan_only", "Dry-run outputs heading.";
    SECURITY_WARNINGS = "security.warnings", "Warnings heading.";
    SECURITY_CANCELLED = "security.cancelled", "Cancelled status.";
    SECURITY_PERM_PRINT = "security.perm.print", "Permission name: print.";
    SECURITY_PERM_HIGH_QUALITY_PRINT = "security.perm.high_quality_print", "Permission name: high-quality print.";
    SECURITY_PERM_MODIFY = "security.perm.modify", "Permission name: modify.";
    SECURITY_PERM_COPY = "security.perm.copy", "Permission name: copy.";
    SECURITY_PERM_ANNOTATE = "security.perm.annotate", "Permission name: annotate.";
    SECURITY_PERM_FILL_FORMS = "security.perm.fill_forms", "Permission name: fill forms.";
    SECURITY_PERM_ASSEMBLE = "security.perm.assemble", "Permission name: assemble.";
    SECURITY_PERM_ACCESSIBILITY = "security.perm.accessibility", "Permission name: accessibility.";
    SECURITY_PERM_PRINT_DETAIL = "security.perm.print_detail", "Explanation of the print permission.";
    SECURITY_PERM_HIGH_QUALITY_PRINT_DETAIL = "security.perm.high_quality_print_detail", "Explanation of the high-quality print permission.";
    SECURITY_PERM_MODIFY_DETAIL = "security.perm.modify_detail", "Explanation of the modify permission.";
    SECURITY_PERM_COPY_DETAIL = "security.perm.copy_detail", "Explanation of the copy permission.";
    SECURITY_PERM_ANNOTATE_DETAIL = "security.perm.annotate_detail", "Explanation of the annotate permission.";
    SECURITY_PERM_FILL_FORMS_DETAIL = "security.perm.fill_forms_detail", "Explanation of the fill-forms permission.";
    SECURITY_PERM_ASSEMBLE_DETAIL = "security.perm.assemble_detail", "Explanation of the assemble permission.";
    SECURITY_PERM_ACCESSIBILITY_DETAIL = "security.perm.accessibility_detail", "Explanation of the accessibility permission.";
    A11Y_SECURITY_PERMISSIONS = "a11y.security_permissions", "Accessible name of the permission checkbox group.";
    A11Y_SECURITY_PASSWORDS = "a11y.security_passwords", "Accessible name of the password fields.";

    SIGNING_WORKSPACE = "signing.workspace", "Signing workspace heading.";
    SIGNING_SUBTITLE = "signing.subtitle", "Signing workspace introduction.";
    SIGNING_TAB_PROTECTION = "signing.tab_protection", "Tab: document protection.";
    SIGNING_TAB_SIGN = "signing.tab_sign", "Tab: sign a document.";
    SIGNING_TAB_VERIFY = "signing.tab_verify", "Tab: verify signatures.";
    SIGNING_KEYSTORE = "signing.keystore", "Key-store directory label.";
    SIGNING_KEYSTORE_HINT = "signing.keystore_hint", "Key-store directory hint.";
    SIGNING_KEYSTORE_PASSPHRASE = "signing.keystore_passphrase", "Key-store passphrase label.";
    SIGNING_KEYSTORE_PASSPHRASE_HINT = "signing.keystore_passphrase_hint", "Key-store passphrase hint.";
    SIGNING_CERT_LABEL = "signing.cert_label", "Stored certificate label.";
    SIGNING_CERT_LABEL_HINT = "signing.cert_label_hint", "Stored certificate label hint.";
    SIGNING_LIST_CERTS = "signing.list_certs", "List certificates button.";
    SIGNING_DELETE_CERT = "signing.delete_cert", "Delete certificate button.";
    SIGNING_IMPORT_P12 = "signing.import_p12", "PKCS#12 import path label.";
    SIGNING_IMPORT_P12_HINT = "signing.import_p12_hint", "PKCS#12 import path hint.";
    SIGNING_IMPORT_PASSWORD = "signing.import_password", "PKCS#12 password label.";
    SIGNING_IMPORT_PASSWORD_HINT = "signing.import_password_hint", "PKCS#12 password hint.";
    SIGNING_IMPORT = "signing.import", "Import button.";
    SIGNING_GENERATE = "signing.generate", "Generate a self-signed certificate checkbox.";
    SIGNING_SUBJECT_CN = "signing.subject_cn", "Subject common name.";
    SIGNING_SUBJECT_O = "signing.subject_o", "Subject organization.";
    SIGNING_SUBJECT_OU = "signing.subject_ou", "Subject organizational unit.";
    SIGNING_SUBJECT_C = "signing.subject_c", "Subject country.";
    SIGNING_SUBJECT_ST = "signing.subject_st", "Subject state.";
    SIGNING_SUBJECT_L = "signing.subject_l", "Subject locality.";
    SIGNING_SUBJECT_EMAIL = "signing.subject_email", "Subject email.";
    SIGNING_VALIDITY_DAYS = "signing.validity_days", "Certificate validity in days.";
    SIGNING_KEY_ALGORITHM = "signing.key_algorithm", "Key algorithm.";
    SIGNING_KEY_BITS = "signing.key_bits", "RSA key size.";
    SIGNING_GENERATE_BUTTON = "signing.generate_button", "Generate certificate button.";
    SIGNING_CERTIFICATES = "signing.certificates", "Stored certificates heading.";
    SIGNING_NO_CERTIFICATES = "signing.no_certificates", "Empty certificate list placeholder.";
    SIGNING_MANAGEMENT_STATUS = "signing.management_status", "Certificate management status line.";
    SIGNING_VISIBLE = "signing.visible", "Visible signature checkbox.";
    SIGNING_PAGE = "signing.page", "Signature page number.";
    SIGNING_RECT = "signing.rect", "Signature rectangle.";
    SIGNING_RECT_HINT = "signing.rect_hint", "Signature rectangle hint.";
    SIGNING_REASON = "signing.reason", "Signing reason.";
    SIGNING_LOCATION = "signing.location", "Signing location.";
    SIGNING_NAME = "signing.name", "Signer display name.";
    SIGNING_LABEL = "signing.label", "Extra appearance label.";
    SIGNING_SIGN_BUTTON = "signing.sign_button", "Sign button.";
    SIGNING_VERIFY_BUTTON = "signing.verify_button", "Verify button.";
    SIGNING_CLEAR_BUTTON = "signing.clear_button", "Clear signatures button.";
    SIGNING_TRUST = "signing.trust", "Trust anchor path.";
    SIGNING_TRUST_HINT = "signing.trust_hint", "Trust anchor hint.";
    SIGNING_REVOCATION = "signing.revocation", "Revocation data path.";
    SIGNING_REVOCATION_HINT = "signing.revocation_hint", "Revocation data hint.";
    SIGNING_CLEAR_ALL = "signing.clear_all", "Clear all signatures checkbox.";
    SIGNING_CLEAR_SELECTED = "signing.clear_selected", "Signature selection field.";
    SIGNING_CLEAR_SELECTION_HINT = "signing.clear_selection_hint", "Signature selection hint.";
    SIGNING_CONFIRM_CLEAR = "signing.confirm_clear", "Confirmation checkbox for clearing signatures.";
    SIGNING_NO_REPORT = "signing.no_report", "Placeholder before verification.";
    SIGNING_REPORT_TITLE = "signing.report_title", "Verification report heading.";
    SIGNING_REPORT_ALL_OK = "signing.report_all_ok", "All signatures valid and trusted.";
    SIGNING_REPORT_NEGATIVE = "signing.report_negative", "Verification found problems.";
    SIGNING_REPORT_EMPTY = "signing.report_empty", "The document has no signatures.";
    SIGNING_SIGNER = "signing.signer", "Signer label in the report.";
    SIGNING_VALIDITY = "signing.validity", "Certificate validity label.";
    SIGNING_SIGNING_TIME = "signing.signing_time", "Signing time label with local-clock note.";
    SIGNING_MODIFICATION = "signing.modification", "Modification status label.";
    SIGNING_TRUST_STATUS = "signing.trust_status", "Trust status label.";
    SIGNING_CERTIFICATE_STATUS = "signing.certificate_status", "Certificate status label.";
    SIGNING_INTEGRITY_STATUS = "signing.integrity_status", "Integrity status label.";
    A11Y_SIGNING_WORKSPACE = "a11y.signing_workspace", "Accessible name of the signing workspace.";
    A11Y_SIGNING_CERTIFICATES = "a11y.signing_certificates", "Accessible name of the certificate controls.";
    A11Y_SIGNING_ACTIONS = "a11y.signing_actions", "Accessible name of the signing action buttons.";

    THEME_SYSTEM = "theme.system", "Theme choice: follow the system.";
    THEME_LIGHT = "theme.light", "Theme choice: light.";
    THEME_DARK = "theme.dark", "Theme choice: dark.";

    FORMAT_JUST_NOW = "format.just_now", "Relative time: just now.";
    FORMAT_MINUTES_AGO = "format.minutes_ago", "Relative time in minutes; placeholder {count}.";
    FORMAT_HOURS_AGO = "format.hours_ago", "Relative time in hours; placeholder {count}.";
    FORMAT_DAYS_AGO = "format.days_ago", "Relative time in days; placeholder {count}.";
    FORMAT_TODAY = "format.today", "Date label: today.";
    FORMAT_YESTERDAY = "format.yesterday", "Date label: yesterday.";

    A11Y_CLOSE_TAB = "a11y.close_tab", "Accessible name of a tab close button; placeholder {name}.";
    A11Y_FOCUS_HINT = "a11y.focus_hint", "Accessibility note about focus indicators.";
    A11Y_PROGRESS = "a11y.progress", "Accessible name of a progress bar.";
    A11Y_CANCEL_JOB = "a11y.cancel_job", "Accessible name of a cancel button; placeholder {name}.";

    BATCH_SUBTITLE = "batch.subtitle", "Batch screen introduction.";
    BATCH_OPERATION = "batch.operation", "Operation selector label.";
    BATCH_INPUTS = "batch.inputs", "Input queue heading.";
    BATCH_INPUT_PATH = "batch.input_path", "Input row path field; placeholder {index}.";
    BATCH_NEW_INPUT = "batch.new_input", "New input path field; used as both its visible hint and accessible name.";
    BATCH_ADD_INPUT = "batch.add_input", "Add an empty input row.";
    BATCH_ADD_FILES = "batch.add_files", "Add files button.";
    BATCH_REMOVE_INPUT = "batch.remove_input", "Remove an input row.";
    BATCH_MOVE_UP = "batch.move_up", "Move an input row up.";
    BATCH_MOVE_DOWN = "batch.move_down", "Move an input row down.";
    BATCH_DROP_HINT = "batch.drop_hint", "Hint that files can be dropped on the queue.";
    BATCH_ARGUMENTS = "batch.arguments", "Argument template heading.";
    BATCH_ARG_TOKEN = "batch.arg_token", "Argument token field; placeholder {index}.";
    BATCH_ADD_ARG = "batch.add_arg", "Add an argument token.";
    BATCH_REMOVE_ARG = "batch.remove_arg", "Remove an argument token.";
    BATCH_ARG_HINT = "batch.arg_hint", "Explanation of the argument template.";
    BATCH_OUTPUT_DIR = "batch.out_dir", "Output folder label.";
    BATCH_OUTPUT_DIR_HINT = "batch.out_dir_hint", "Hint for the output folder field.";
    BATCH_OVERWRITE = "batch.overwrite", "Overwrite checkbox.";
    BATCH_DRY_RUN = "batch.dry_run", "Dry-run checkbox.";
    BATCH_STOP_ON_ERROR = "batch.stop_on_error", "Stop-on-error checkbox.";
    BATCH_PASSWORD = "batch.password", "Document password field label.";
    BATCH_REPORT_PATH = "batch.report_path", "Local report path label.";
    BATCH_REPORT_FORMAT = "batch.report_format", "Report format selector label.";
    BATCH_REPORT_JSON = "batch.report.json", "Report format: JSON.";
    BATCH_REPORT_TEXT = "batch.report.text", "Report format: text.";
    BATCH_CLI_BIN = "batch.cli_bin", "Optional local CLI executable path label.";
    BATCH_CANCEL_FILE = "batch.cancel_file", "Optional cancellation file path label.";
    BATCH_RUN = "batch.run", "Start the batch job.";
    BATCH_CANCEL = "batch.cancel", "Cancel the running batch job.";
    BATCH_PROGRESS = "batch.progress", "Progress bar accessible name.";
    BATCH_IDLE = "batch.idle", "Idle status line.";
    BATCH_ITEMS = "batch.items", "Per-item status heading.";
    BATCH_ITEM_ROW = "batch.item_row", "Item row; placeholders {index}, {status}, {input}.";
    BATCH_SUMMARY = "batch.summary", "Final summary heading.";
    BATCH_DONE = "batch.done", "Completed summary; placeholder {count}.";
    BATCH_CANCELLED = "batch.cancelled", "Cancelled status.";
    BATCH_ERRORS = "batch.errors", "Errors heading.";
    BATCH_WARNINGS = "batch.warnings", "Non-fatal warnings heading.";
    BATCH_OUTPUTS = "batch.outputs", "Outputs heading.";
    BATCH_NO_OUTPUTS = "batch.no_outputs", "Empty outputs placeholder.";
    BATCH_REPORT_SAVED = "batch.report_saved", "Report saved status; placeholder {path}.";
    BATCH_NEED_INPUT = "batch.need_input", "Validation message when no input is listed.";
    BATCH_JOB_LABEL = "batch.job_label", "Background job label; placeholder {verb}.";
    A11Y_BATCH_INPUT_LIST = "a11y.batch_input_list", "Accessible name of the batch input list.";
    A11Y_BATCH_ARG_LIST = "a11y.batch_arg_list", "Accessible name of the argument token list.";

    EDITING_MODE_COMPRESS = "editing.mode.compress", "Editing mode: compression.";
    EDITING_MODE_REDACT = "editing.mode.redact", "Editing mode: redaction.";
    COMPRESS_SUBTITLE = "compress.subtitle", "Compression workspace introduction.";
    COMPRESS_INPUTS = "compress.inputs", "Compression input section heading.";
    COMPRESS_PATH_HINT = "compress.path_hint", "Hint for the input path field.";
    COMPRESS_PASSWORD = "compress.password", "Document password field label.";
    COMPRESS_PASSWORD_HINT = "compress.password_hint", "Hint for the password field.";
    COMPRESS_PROFILE = "compress.profile", "Profile selector label.";
    COMPRESS_PROFILE_SCREEN = "compress.profile.screen", "Profile: screen.";
    COMPRESS_PROFILE_EBOOK = "compress.profile.ebook", "Profile: ebook.";
    COMPRESS_PROFILE_PRINTER = "compress.profile.printer", "Profile: printer.";
    COMPRESS_PROFILE_CUSTOM = "compress.profile.custom", "Profile: custom.";
    COMPRESS_DPI = "compress.dpi", "Custom image DPI label.";
    COMPRESS_QUALITY = "compress.quality", "Custom JPEG quality label.";
    COMPRESS_OUTPUT = "compress.output", "Explicit output path label.";
    COMPRESS_OUT_DIR = "compress.out_dir", "Output folder label.";
    COMPRESS_OUTPUT_HINT = "compress.output_hint", "Hint for output fields.";
    COMPRESS_OVERWRITE = "compress.overwrite", "Overwrite checkbox.";
    COMPRESS_DRY_RUN = "compress.dry_run", "Dry-run checkbox.";
    COMPRESS_PREVIEW = "compress.preview", "Preview section heading.";
    COMPRESS_PREVIEW_NOTE = "compress.preview_note", "Preview source note.";
    COMPRESS_REFRESH_PREVIEW = "compress.refresh_preview", "Recompute the preview button.";
    COMPRESS_BEFORE = "compress.before", "Original size label.";
    COMPRESS_AFTER = "compress.after", "Projected size label.";
    COMPRESS_DELTA = "compress.delta", "Size change label.";
    COMPRESS_RATIO = "compress.ratio", "Size ratio label.";
    COMPRESS_NEED_INPUT = "compress.need_input", "Validation message when no input is given.";
    COMPRESS_NO_PREVIEW = "compress.no_preview", "Placeholder when no preview is available.";
    COMPRESS_RUN = "compress.run", "Run compression button.";
    COMPRESS_CANCEL = "compress.cancel", "Cancel compression button.";
    COMPRESS_IDLE = "compress.idle", "Idle status line.";
    COMPRESS_RESULT = "compress.result", "Result section heading.";
    COMPRESS_OUTPUTS = "compress.outputs", "Outputs heading.";
    COMPRESS_WARNINGS = "compress.warnings", "Warnings heading.";
    COMPRESS_CANCELLED = "compress.cancelled", "Cancelled status.";
    COMPRESS_JOB_LABEL = "compress.job_label", "Background job label.";
    A11Y_COMPRESS_PREVIEW = "a11y.compress_preview", "Accessible name of the projected page preview.";

    REDACT_SUBTITLE = "redact.subtitle", "Redaction workspace introduction.";
    REDACT_INPUTS = "redact.inputs", "Redaction input section heading.";
    REDACT_PASSWORD = "redact.password", "Document password field label.";
    REDACT_PAGE = "redact.page", "Page number field label.";
    REDACT_RECT_HINT = "redact.rect_hint", "Hint for the numeric rectangle field.";
    REDACT_ADD_RECT = "redact.add_rect", "Add rectangle button.";
    REDACT_REMOVE_RECT = "redact.remove_rect", "Remove selected rectangle button.";
    REDACT_RECT_LIST = "redact.rect_list", "Rectangle list heading.";
    REDACT_NO_RECTS = "redact.no_rects", "Empty rectangle list placeholder.";
    REDACT_DPI = "redact.dpi", "Rasterisation DPI label.";
    REDACT_OUTPUT = "redact.output", "Explicit output path label.";
    REDACT_OUT_DIR = "redact.out_dir", "Output folder label.";
    REDACT_OVERWRITE = "redact.overwrite", "Overwrite checkbox.";
    REDACT_DRY_RUN = "redact.dry_run", "Dry-run checkbox.";
    REDACT_CONFIRM = "redact.confirm", "Destructive-action confirmation checkbox.";
    REDACT_CONFIRM_CONSEQUENCE = "redact.consequence", "Plain-language consequences of redaction.";
    REDACT_PREVIEW = "redact.preview", "Preview section heading.";
    REDACT_PREVIEW_NOTE = "redact.preview_note", "Preview source note.";
    REDACT_NEED_INPUT = "redact.need_input", "Validation message when no input is given.";
    REDACT_RECT_INVALID = "redact.rect_invalid", "Validation message for an invalid rectangle.";
    REDACT_RUN = "redact.run", "Run redaction button.";
    REDACT_CANCEL = "redact.cancel", "Cancel redaction button.";
    REDACT_IDLE = "redact.idle", "Idle status line.";
    REDACT_RESULT = "redact.result", "Result section heading.";
    REDACT_OUTPUTS = "redact.outputs", "Outputs heading.";
    REDACT_WARNINGS = "redact.warnings", "Warnings heading.";
    REDACT_CANCELLED = "redact.cancelled", "Cancelled status.";
    REDACT_JOB_LABEL = "redact.job_label", "Background job label.";
    A11Y_REDACT_PREVIEW = "a11y.redact_preview", "Accessible name of the page preview with redaction boxes.";

    EDITING_MODE_ANNOTATE = "editing.mode.annotate", "Editing mode: annotation tools.";
    ANNOT_SUBTITLE = "annotate.subtitle", "Annotation workspace introduction.";
    ANNOT_INPUTS = "annotate.inputs", "Annotation input section heading.";
    ANNOT_INPUT = "annotate.input", "Input document path label.";
    ANNOT_PASSWORD = "annotate.password", "Document password label.";
    ANNOT_TOOL = "annotate.tool", "Annotation tool palette label.";
    ANNOT_TOOL_NOTE = "annotate.tool.note", "Tool: sticky note.";
    ANNOT_TOOL_STAMP = "annotate.tool.stamp", "Tool: stamp.";
    ANNOT_TOOL_HIGHLIGHT = "annotate.tool.highlight", "Tool: text highlight.";
    ANNOT_TOOL_UNDERLINE = "annotate.tool.underline", "Tool: text underline.";
    ANNOT_TOOL_STRIKETHROUGH = "annotate.tool.strikethrough", "Tool: text strikethrough.";
    ANNOT_TOOL_PENCIL = "annotate.tool.pencil", "Tool: pencil freehand drawing.";
    ANNOT_TOOL_RECTANGLE = "annotate.tool.rectangle", "Tool: rectangle shape.";
    ANNOT_TOOL_ELLIPSE = "annotate.tool.ellipse", "Tool: ellipse shape.";
    ANNOT_TOOL_LINE = "annotate.tool.line", "Tool: line shape.";
    ANNOT_TOOL_ARROW = "annotate.tool.arrow", "Tool: arrow shape.";
    ANNOT_TOOL_WHITEOUT = "annotate.tool.whiteout", "Tool: removable whiteout.";
    ANNOT_STAMP_MODE = "annotate.stamp_mode", "Stamp source selector label.";
    ANNOT_STAMP_BUILTIN = "annotate.stamp.builtin", "Stamp source: built-in text stamp.";
    ANNOT_STAMP_CUSTOM_TEXT = "annotate.stamp.custom_text", "Stamp source: custom text.";
    ANNOT_STAMP_CUSTOM_IMAGE = "annotate.stamp.custom_image", "Stamp source: local image.";
    ANNOT_STAMP_LABEL = "annotate.stamp.label", "Built-in stamp label selector.";
    ANNOT_STAMP_TEXT = "annotate.stamp.text", "Custom stamp text field.";
    ANNOT_IMAGE_PATH = "annotate.image_path", "Local stamp image path field.";
    ANNOT_AUTHOR = "annotate.author", "Annotation author field label.";
    ANNOT_CONTENTS = "annotate.contents", "Annotation contents field label.";
    ANNOT_COLOR = "annotate.color", "Stroke colour label.";
    ANNOT_FILL = "annotate.fill", "Fill colour label.";
    ANNOT_OPACITY = "annotate.opacity", "Opacity slider label.";
    ANNOT_WIDTH = "annotate.width", "Stroke width label.";
    ANNOT_MARKUP_TEXT = "annotate.markup_text", "Text to anchor markup to.";
    ANNOT_OCCURRENCE = "annotate.occurrence", "Markup phrase occurrence selector.";
    ANNOT_PAGE = "annotate.page", "Page number field label.";
    ANNOT_X = "annotate.x", "Placement x field label.";
    ANNOT_Y = "annotate.y", "Placement y field label.";
    ANNOT_W = "annotate.w", "Placement width field label.";
    ANNOT_H = "annotate.h", "Placement height field label.";
    ANNOT_ADD = "annotate.add", "Add annotation button.";
    ANNOT_UNDO = "annotate.undo", "Undo annotation edit button.";
    ANNOT_REDO = "annotate.redo", "Redo annotation edit button.";
    ANNOT_CANVAS = "annotate.canvas", "Page preview section heading.";
    ANNOT_CANVAS_HINT = "annotate.canvas_hint", "Hint that mouse drawing and numeric fields are both supported.";
    ANNOT_INVENTORY = "annotate.inventory", "Annotation review panel heading.";
    ANNOT_FILTER_KIND = "annotate.filter.kind", "Inventory kind filter label.";
    ANNOT_FILTER_PAGE = "annotate.filter.page", "Inventory page filter label.";
    ANNOT_FILTER_AUTHOR = "annotate.filter.author", "Inventory author filter label.";
    ANNOT_FILTER_TEXT = "annotate.filter.text", "Inventory text filter label.";
    ANNOT_LIST_HEADING = "annotate.list.heading", "Annotation list heading.";
    ANNOT_EMPTY = "annotate.list.empty", "Empty annotation list placeholder.";
    ANNOT_ENTRY = "annotate.list.entry", "Annotation list row; placeholders {kind}, {page}, {author}, {date}, {summary}.";
    ANNOT_JUMP = "annotate.jump", "Jump to annotation page button.";
    ANNOT_EDIT_CONTENTS = "annotate.edit.contents", "Edit selected annotation contents field.";
    ANNOT_GEOMETRY = "annotate.edit.geometry", "Keyboard-accessible move/resize fields label.";
    ANNOT_APPLY_GEOMETRY = "annotate.edit.apply_geometry", "Apply move/resize to the selected annotation button.";
    ANNOT_SAVE_EDIT = "annotate.edit.save", "Save selected annotation edit button.";
    ANNOT_DELETE = "annotate.delete", "Delete selected annotation button.";
    ANNOT_SELECTED = "annotate.selected", "Selected annotation status; placeholder {summary}.";
    ANNOT_WHITEOUT_CONFIRM = "annotate.whiteout.confirm", "Destructive confirmation checkbox for permanent whiteout.";
    ANNOT_WHITEOUT_CONSEQUENCE = "annotate.whiteout.consequence", "Plain-language consequences of permanent whiteout.";
    ANNOT_APPLY_WHITEOUT = "annotate.whiteout.apply", "Apply permanent whiteout button.";
    ANNOT_OUTPUT = "annotate.output", "Output path label.";
    ANNOT_OVERWRITE = "annotate.overwrite", "Overwrite checkbox.";
    ANNOT_DRY_RUN = "annotate.dry_run", "Dry-run checkbox.";
    ANNOT_EXPORT = "annotate.export", "Export inventory button.";
    ANNOT_EXPORT_PATH = "annotate.export_path", "Local inventory export path field.";
    ANNOT_STATUS = "annotate.status", "Status section heading.";
    ANNOT_IDLE = "annotate.idle", "Idle status line.";
    ANNOT_JOB_LABEL = "annotate.job_label", "Background whiteout job label.";
    ANNOT_CANCELLED = "annotate.cancelled", "Cancelled whiteout status.";
    ANNOT_RESULT = "annotate.result", "Result section heading.";
    ANNOT_WARNINGS = "annotate.warnings", "Warnings heading.";
    ANNOT_HELP_TITLE = "annotate.help_title", "Annotation help section title.";
    ANNOT_HELP_BODY = "annotate.help_body", "Annotation help introduction.";
    ANNOT_HELP_LIMITS = "annotate.help_limits", "Best-effort text anchoring limitation note.";
    ANNOT_NO_INPUT = "annotate.no_input", "Validation message when no input is given.";
    ANNOT_INVALID_PLACEMENT = "annotate.invalid_placement", "Validation message for invalid placement.";
    ANNOT_ADDED = "annotate.added", "Status after adding an annotation; placeholders {kind} and {page}.";
    ANNOT_SAVED = "annotate.saved", "Status after saving; placeholder {path}.";
    ANNOT_EXPORTED = "annotate.exported", "Status after export; placeholder {path}.";
    ANNOT_EDITED = "annotate.edited", "Status after editing an annotation.";
    ANNOT_DELETED = "annotate.deleted", "Status after deleting an annotation.";
    ANNOT_UNDONE = "annotate.undone", "Status after undoing an edit.";
    ANNOT_REDONE = "annotate.redone", "Status after redoing an edit.";
    ANNOT_WHITEOUT_DONE = "annotate.whiteout.done", "Status after applying a permanent whiteout.";
    ANNOT_ZOOM = "annotate.zoom", "Zoom label for the annotation preview.";
    A11Y_ANNOT_PREVIEW = "a11y.annot_preview", "Accessible name of the annotation page preview.";
    A11Y_ANNOT_LIST = "a11y.annot_list", "Accessible name of the annotation inventory list.";

    OCR_TITLE = "ocr.title", "OCR screen heading.";
    OCR_SUBTITLE = "ocr.subtitle", "OCR screen introduction.";
    OCR_INPUT = "ocr.input", "Input path label.";
    OCR_INPUT_HINT = "ocr.input_hint", "Hint for the input path field.";
    OCR_PASSWORD = "ocr.password", "Input password label.";
    OCR_PASSWORD_HINT = "ocr.password_hint", "Hint for the password field.";
    OCR_PAGES = "ocr.pages", "Page-range field label.";
    OCR_PAGES_HINT = "ocr.pages_hint", "Hint for the page-range field.";
    OCR_LANGUAGES = "ocr.languages", "Language codes field label.";
    OCR_LANGUAGES_HINT = "ocr.languages_hint", "Hint for the language codes field.";
    OCR_DPI = "ocr.dpi", "Rasterisation DPI field label.";
    OCR_ORIENTATION = "ocr.orientation", "Orientation and deskew selector label.";
    OCR_ORIENTATION_AUTO = "ocr.orientation.auto", "Orientation mode: automatic.";
    OCR_ORIENTATION_ON = "ocr.orientation.on", "Orientation mode: always on.";
    OCR_ORIENTATION_OFF = "ocr.orientation.off", "Orientation mode: off.";
    OCR_HELPER = "ocr.helper", "Local helper executable path label.";
    OCR_HELPER_HINT = "ocr.helper_hint", "Hint for the helper path field.";
    OCR_TESSDATA = "ocr.tessdata", "Local language-data directory label.";
    OCR_TESSDATA_HINT = "ocr.tessdata_hint", "Hint for the language-data directory field.";
    OCR_PREVIEW = "ocr.preview", "Affected-pages preview heading.";
    OCR_PREVIEW_PAGES = "ocr.preview_pages", "Preview page list; placeholder {pages}.";
    OCR_PREVIEW_HINT = "ocr.preview_hint", "Hint that the preview lists affected pages without a rendered thumbnail.";
    OCR_PACKS = "ocr.packs", "Local language packs heading.";
    OCR_PACK_DIR = "ocr.pack_dir", "Source directory for language packs.";
    OCR_PACK_DIR_HINT = "ocr.pack_dir_hint", "Hint for the pack source directory.";
    OCR_PACK_CODE = "ocr.pack_code", "Language code field for pack removal.";
    OCR_PACK_INSTALL = "ocr.pack_install", "Install local packs button.";
    OCR_PACK_LIST = "ocr.pack_list", "Refresh installed packs button.";
    OCR_PACK_REMOVE = "ocr.pack_remove", "Remove a local pack button.";
    OCR_PACK_LOADED = "ocr.pack_loaded", "Status after installing packs; placeholders {count} and {dir}.";
    OCR_PACK_EMPTY = "ocr.pack_empty", "Empty installed-pack placeholder.";
    OCR_PACK_ENTRY = "ocr.pack_entry", "Installed pack row; placeholders {code}, {bytes} and {sha256}.";
    OCR_OUTPUT = "ocr.output", "Explicit output path label.";
    OCR_OUT_DIR = "ocr.out_dir", "Output directory label.";
    OCR_OVERWRITE = "ocr.overwrite", "Overwrite checkbox.";
    OCR_DRY_RUN = "ocr.dry_run", "Dry-run checkbox.";
    OCR_RUN = "ocr.run", "Run OCR button.";
    OCR_CANCEL = "ocr.cancel", "Cancel the running job.";
    OCR_PROGRESS = "ocr.progress", "Progress bar accessible name.";
    OCR_IDLE = "ocr.idle", "Idle status line.";
    OCR_JOB_LABEL = "ocr.job_label", "Background job label.";
    OCR_JOB_LABEL_FILES = "ocr.job_label_files", "Background job label for a multi-file run; placeholder {count}.";
    OCR_RESULT = "ocr.result", "Result section heading.";
    OCR_OUTPUTS = "ocr.outputs", "Outputs list heading.";
    OCR_NO_OUTPUTS = "ocr.no_outputs", "Empty outputs placeholder.";
    OCR_WARNINGS = "ocr.warnings", "Warnings heading.";
    OCR_CANCELLED = "ocr.cancelled", "Cancelled status.";
    OCR_DONE = "ocr.done", "Finished summary; placeholder {summary}.";
    OCR_PLAN_ONLY = "ocr.plan_only", "Dry-run outputs note.";
    OCR_NEED_INPUT = "ocr.need_input", "Validation message when no input is given.";
    OCR_BATCH_INPUTS = "ocr.batch_inputs", "Batch input list label.";
    OCR_BATCH_HINT = "ocr.batch_hint", "Hint for the batch input list.";
    OCR_HELP_TITLE = "ocr.help_title", "OCR help section title.";
    OCR_HELP_BODY = "ocr.help_body", "OCR help introduction.";
    OCR_HELP_LIMIT_NON_ENGLISH = "ocr.help.limit_non_english", "Limitation: non-English languages are best effort.";
    OCR_HELP_LIMIT_HANDWRITING = "ocr.help.limit_handwriting", "Limitation: handwriting and complex layouts are not guaranteed.";
    OCR_HELP_LIMIT_ALIGNMENT = "ocr.help.limit_alignment", "Limitation: text-layer alignment is approximate.";
    OCR_HELP_LIMIT_SKEW = "ocr.help.limit_skew", "Limitation: deskew corrects small angles only.";
    OCR_HELP_LIMIT_OFFLINE = "ocr.help.limit_offline", "Offline and privacy statement for OCR.";
    OCR_HELP_BATCH = "ocr.help.batch", "Batch OCR note.";
    A11Y_OCR_INPUT_LIST = "a11y.ocr_input_list", "Accessible name of the batch input list.";
    A11Y_OCR_PACK_LIST = "a11y.ocr_pack_list", "Accessible name of the installed-pack list.";
    A11Y_OCR_PROGRESS = "a11y.ocr_progress", "Accessible name of the OCR progress bar.";

    CREATE_TITLE = "create.title", "Create screen heading.";
    CREATE_SUBTITLE = "create.subtitle", "Create screen introduction.";
    CREATE_IMAGE_TAB = "create.image_tab", "Image-to-PDF panel heading.";
    CREATE_SCAN_TAB = "create.scan_tab", "Scanner panel heading.";
    CREATE_IMAGES = "create.images", "Image path list label.";
    A11Y_CREATE_IMAGE_PATH = "a11y.create_image_path", "Accessible name of the image path entry.";
    CREATE_IMAGES_HINT = "create.images_hint", "Hint for the image path list.";
    CREATE_PAGE_SIZE = "create.page_size", "Page size field label.";
    CREATE_ORIENTATION = "create.orientation", "Page orientation selector label.";
    CREATE_MARGIN = "create.margin", "Margin field label.";
    CREATE_FIT = "create.fit", "Fit-mode selector label.";
    CREATE_ACTUAL_DPI = "create.actual_dpi", "Actual-size DPI field label.";
    CREATE_ORDER = "create.order", "Image ordering selector label.";
    CREATE_OCR_ENABLE = "create.ocr_enable", "OCR checkbox label.";
    CREATE_OCR_LANG = "create.ocr_lang", "OCR language field label.";
    CREATE_OCR_HELPER = "create.ocr_helper", "OCR helper path field label.";
    CREATE_OCR_TESSDATA = "create.ocr_tessdata", "OCR language-data path field label.";
    CREATE_OCR_DPI = "create.ocr_dpi", "OCR DPI field label.";
    CREATE_OUT = "create.out", "Output path field label.";
    CREATE_OUT_DIR = "create.out_dir", "Output directory field label.";
    CREATE_OVERWRITE = "create.overwrite", "Overwrite checkbox label.";
    CREATE_DRY_RUN = "create.dry_run", "Dry-run checkbox label.";
    CREATE_ADD_FILE = "create.add_file", "Add image file button.";
    CREATE_ADD_FILE_HINT = "create.add_file_hint", "Hint to type a local image path before adding.";
    CREATE_REMOVE_FILE = "create.remove_file", "Remove selected image button.";
    CREATE_MOVE_UP = "create.move_up", "Move selected image up button.";
    CREATE_MOVE_DOWN = "create.move_down", "Move selected image down button.";
    CREATE_PREVIEW = "create.preview", "Refresh summary preview button.";
    CREATE_PREVIEW_TEXT = "create.preview_text", "Preview summary; placeholders {pages} and {summary}.";
    CREATE_SCAN_PREVIEW_TEXT = "create.scan_preview_text", "Captured-page summary; placeholders {pages} and {geometry}.";
    CREATE_BACKEND = "create.backend", "Scanner backend field label.";
    CREATE_DEVICE = "create.device", "Scanner device field label.";
    CREATE_DPI = "create.dpi", "Scanner resolution field label.";
    CREATE_COLOR = "create.color", "Scanner color mode selector label.";
    CREATE_DUPLEX = "create.duplex", "Scanner duplex selector label.";
    CREATE_SCAN_PAGE_SIZE = "create.scan_page_size", "Scanner page size field label.";
    CREATE_MULTI_PAGE = "create.multi_page", "Multi-page collection checkbox.";
    CREATE_TIMEOUT = "create.timeout", "Scanner timeout field label.";
    CREATE_MAX_PAGES = "create.max_pages", "Scanner page limit field label.";
    CREATE_LIST_DEVICES = "create.list_devices", "Refresh device list button.";
    CREATE_SAVE_SETTINGS = "create.save_settings", "Save scanner settings button.";
    CREATE_SETTINGS_SAVED = "create.settings_saved", "Status after saving scanner settings.";
    CREATE_BASE_STEM = "create.base_stem", "Output base name field label.";
    CREATE_RUN_IMAGE = "create.run_image", "Run image-to-PDF button.";
    CREATE_RUN_SCAN = "create.run_scan", "Run scan button.";
    CREATE_CANCEL = "create.cancel", "Cancel the running job.";
    CREATE_PROGRESS = "create.progress", "Progress bar text.";
    CREATE_RESULT = "create.result", "Result section heading.";
    CREATE_DONE = "create.done", "Finished summary; placeholder {summary}.";
    CREATE_IMAGE_SUMMARY = "create.image_summary", "Image result summary; placeholder {pages}.";
    CREATE_IMAGE_DETAIL = "create.image_detail", "Image result detail; placeholders {output} and {mode}.";
    CREATE_RESULT_SUMMARY = "create.result_summary", "Scan result summary; placeholder {pages}.";
    CREATE_RESULT_DETAIL = "create.result_detail", "Scan result detail; placeholders {output}, {backend} and {mode}.";
    CREATE_NO_OUTPUTS = "create.no_outputs", "Empty outputs placeholder.";
    CREATE_WARNINGS = "create.warnings", "Warnings heading.";
    CREATE_IDLE = "create.idle", "Idle status line.";
    CREATE_CANCELLED = "create.cancelled", "Cancelled status.";
    CREATE_JOB_IMAGE = "create.job_image", "Background job label for image-to-PDF.";
    CREATE_JOB_SCAN = "create.job_scan", "Background job label for scanning.";
    CREATE_NEED_IMAGES = "create.need_images", "Validation message when no images are selected.";
    CREATE_SCAN_UNAVAILABLE = "create.scan_unavailable", "Message shown when no scanner backend is available.";
    CREATE_HELP_TITLE = "create.help_title", "Create limitations heading.";
    CREATE_HELP_BODY = "create.help_body", "Create offline explanation.";
    A11Y_CREATE_IMAGE_LIST = "a11y.create_image_list", "Accessible name of the image list.";
    A11Y_CREATE_SCAN_SETTINGS = "a11y.create_scan_settings", "Accessible name of the scan settings group.";
    A11Y_CREATE_PROGRESS = "a11y.create_progress", "Accessible name of the Create progress bar.";

    CONVERT_TAB = "convert.tab", "PDF Convert panel heading.";
    CONVERT_INPUT = "convert.input", "Source PDF field label.";
    CONVERT_INPUT_HINT = "convert.input_hint", "Hint to type a local PDF path.";
    CONVERT_FORMAT = "convert.format", "Target format selector label.";
    CONVERT_PAGES = "convert.pages", "Page-range field label.";
    CONVERT_PAGES_HINT = "convert.pages_hint", "Hint for the page-range field.";
    CONVERT_PDFA_PROFILE = "convert.pdfa_profile", "PDF/A profile selector label.";
    CONVERT_DPI = "convert.dpi", "Render DPI field label.";
    CONVERT_JPEG_QUALITY = "convert.jpeg_quality", "JPEG quality field label.";
    CONVERT_OCR_ENABLE = "convert.ocr_enable", "OCR checkbox label for conversion.";
    CONVERT_OCR_LANG = "convert.ocr_lang", "OCR language field label for conversion.";
    CONVERT_OCR_HELPER = "convert.ocr_helper", "OCR helper path field label for conversion.";
    CONVERT_OCR_TESSDATA = "convert.ocr_tessdata", "OCR language-data path field label for conversion.";
    CONVERT_OCR_DPI = "convert.ocr_dpi", "OCR DPI field label for conversion.";
    CONVERT_OUT = "convert.out", "Conversion output path field label.";
    CONVERT_OUT_DIR = "convert.out_dir", "Conversion output directory field label.";
    CONVERT_OVERWRITE = "convert.overwrite", "Overwrite checkbox label for conversion.";
    CONVERT_DRY_RUN = "convert.dry_run", "Dry-run checkbox label for conversion.";
    CONVERT_RUN = "convert.run", "Run conversion button.";
    CONVERT_JOB = "convert.job", "Background job label for conversion.";
    CONVERT_SUMMARY = "convert.summary", "Conversion summary; placeholders {pages} and {format}.";
    CONVERT_DETAIL = "convert.detail", "Conversion detail; placeholders {output} and {mode}.";
    CONVERT_NEED_INPUT = "convert.need_input", "Validation message when no input PDF is selected.";
    CONVERT_HELP_TITLE = "convert.help_title", "Conversion limitations heading.";
    CONVERT_HELP_BODY = "convert.help_body", "Conversion limitation and offline note.";
    A11Y_CONVERT_FORM = "a11y.convert_form", "Accessible name of the Convert form.";
    A11Y_CONVERT_PROGRESS = "a11y.convert_progress", "Accessible name of the Convert progress bar.";

    READER_EMPTY_TITLE = "reader.empty_title", "Shown when no document tab is active.";
    READER_EMPTY_BODY = "reader.empty_body", "Explains how to start reading.";
    READER_OPEN = "reader.open", "Open a document from the reader.";
    READER_NO_DOCUMENT = "reader.no_document", "Placeholder when a tab has no readable document.";
    READER_RENDER_FAILED = "reader.render_failed", "Shown when a page cannot be rendered.";
    READER_COMIC_PAGE_FAILED = "reader.comic_page_failed", "Shown when a comic page image cannot be decoded.";
    READER_PAGE_PREV = "reader.page_prev", "Accessible name of the previous-page button.";
    READER_PAGE_NEXT = "reader.page_next", "Accessible name of the next-page button.";
    READER_PAGE_INDICATOR = "reader.page_indicator", "Page position; placeholders {page} and {total}.";
    READER_ZOOM_FIT_PAGE = "reader.zoom.fit_page", "Zoom to fit the whole page.";
    READER_ZOOM_FIT_WIDTH = "reader.zoom.fit_width", "Zoom to fit the page width.";
    READER_ZOOM_FIT_HEIGHT = "reader.zoom.fit_height", "Zoom to fit the page height.";
    READER_ZOOM_OUT = "reader.zoom.out", "Zoom one step out.";
    READER_ZOOM_IN = "reader.zoom.in", "Zoom one step in.";
    READER_ROTATE_CCW = "reader.rotate.ccw", "Rotate the view counter-clockwise.";
    READER_ROTATE_CW = "reader.rotate.cw", "Rotate the view clockwise.";
    READER_LAYOUT_SINGLE = "reader.layout.single", "Single-page layout.";
    READER_LAYOUT_CONTINUOUS = "reader.layout.continuous", "Continuous layout.";
    READER_LAYOUT_FULLSCREEN = "reader.layout.fullscreen", "Fullscreen layout.";
    READER_FULLSCREEN_EXIT = "reader.fullscreen.exit", "Leave fullscreen layout.";
    READER_OUTLINE = "reader.outline", "Toggle the outline panel.";
    READER_OUTLINE_EMPTY = "reader.outline_empty", "Shown when the document has no outline.";
    READER_THUMBNAILS = "reader.thumbnails", "Toggle the thumbnail panel.";
    READER_THUMBNAIL_A11Y = "reader.thumbnail_a11y", "Accessible name of a thumbnail; placeholder {page}.";
    READER_LINKS = "reader.links", "Toggle the links panel.";
    READER_LINKS_EMPTY = "reader.links_empty", "Shown when the page has no links.";
    READER_LINK_OVERLAY = "reader.link_overlay", "Accessible name of a link hotspot on a page; placeholder {title}.";
    READER_LINK_OVERLAY_HINT = "reader.link_overlay_hint", "Accessible description of a link hotspot, pointing to the keyboard-operable Links panel.";
    READER_LINK_OPEN = "reader.link_open", "Operation name when a link cannot be opened.";
    READER_BACK = "reader.back", "Go back in navigation history.";
    READER_FORWARD = "reader.forward", "Go forward in navigation history.";
    READER_SEARCH = "reader.search", "Toggle the search panel.";
    READER_SEARCH_HINT = "reader.search_hint", "Search field hint.";
    READER_SEARCH_RUN = "reader.search_run", "Run the search.";
    READER_SEARCH_CASE = "reader.search_case", "Case-sensitive option.";
    READER_SEARCH_WHOLE = "reader.search_whole", "Whole-word option.";
    READER_SEARCH_CURRENT = "reader.search_current", "Current-page-only option.";
    READER_SEARCH_COUNT = "reader.search_count", "Match count; placeholder {count}.";
    READER_SEARCH_TRUNCATED = "reader.search_truncated", "Note that not all matches are listed.";
    READER_SEARCH_PREV = "reader.search_prev", "Previous search match.";
    READER_SEARCH_NEXT = "reader.search_next", "Next search match.";
    READER_SEARCH_EMPTY = "reader.search_empty", "Shown when the search has no matches.";
    READER_PASSWORD_LABEL = "reader.password_label", "Password field label.";
    READER_PASSWORD_HINT = "reader.password_hint", "Password field hint.";
    READER_PASSWORD_INCORRECT = "reader.password_incorrect", "Shown after a wrong password.";
    READER_PASSWORD_UNLOCK = "reader.password_unlock", "Retry opening with the password.";
    READER_PRINT = "reader.print", "Open the print dialog.";
    READER_PRINT_TITLE = "reader.print_title", "Print dialog title.";
    READER_PRINT_PAGES = "reader.print_pages", "Page range label.";
    READER_PRINT_PAGES_HINT = "reader.print_pages_hint", "Page range hint.";
    READER_PRINT_COPIES = "reader.print_copies", "Copies label.";
    READER_PRINT_ORIENTATION = "reader.print_orientation", "Orientation label.";
    READER_PRINT_ORIENTATION_AUTO = "reader.print_orientation_auto", "Keep the page orientation.";
    READER_PRINT_ORIENTATION_PORTRAIT = "reader.print_orientation_portrait", "Print portrait.";
    READER_PRINT_ORIENTATION_LANDSCAPE = "reader.print_orientation_landscape", "Print landscape.";
    READER_PRINT_PAPER = "reader.print_paper", "Paper size label.";
    READER_PRINT_PAPER_AUTO = "reader.print_paper_auto", "Printer default paper.";
    READER_PRINT_PAPER_LETTER = "reader.print_paper_letter", "US Letter paper.";
    READER_PRINT_PAPER_LEGAL = "reader.print_paper_legal", "US Legal paper.";
    READER_PRINT_PAPER_A4 = "reader.print_paper_a4", "ISO A4 paper.";
    READER_PRINT_PAPER_A3 = "reader.print_paper_a3", "ISO A3 paper.";
    READER_PRINT_PAPER_TABLOID = "reader.print_paper_tabloid", "Tabloid paper.";
    READER_PRINT_PAPER_EXECUTIVE = "reader.print_paper_executive", "Executive paper.";
    READER_PRINT_RUN = "reader.print_run", "Send the job to the OS print path.";
    A11Y_READER_LAYOUT = "a11y.reader_layout", "Accessible name of the page layout selector.";
    READER_PRINT_HANDED_OFF = "reader.print_handed_off", "Shown once the print job was handed to the OS.";
    READER_RESTORE_SESSION = "reader.restore_session", "Restore the last session on start.";
    READER_CLEAR_SESSION = "reader.clear_session", "Forget the remembered session.";
    READER_CHAPTER_PREV = "reader.chapter_prev", "Previous ePub chapter.";
    READER_CHAPTER_NEXT = "reader.chapter_next", "Next ePub chapter.";

}

/// Parsed string bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bundle {
    entries: BTreeMap<String, String>,
}

impl Bundle {
    /// The embedded English bundle.
    ///
    /// Parsing is done once; a malformed bundle (impossible unless the
    /// embedded file is edited incorrectly) degrades to an empty bundle so the
    /// UI shows key identifiers instead of crashing. A test proves the
    /// embedded file parses.
    #[must_use]
    pub fn english() -> &'static Self {
        static ENGLISH: OnceLock<Bundle> = OnceLock::new();
        ENGLISH.get_or_init(|| Self::parse(ENGLISH_JSON).unwrap_or_default())
    }

    /// Parse a JSON bundle. Exposed for tests of other locales.
    ///
    /// # Errors
    /// Returns an error when `json` is not a flat string map.
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        let raw: BTreeMap<String, String> = serde_json::from_str(json)?;
        Ok(Self { entries: raw })
    }

    /// Look up a string by identifier.
    ///
    /// Falls back to the key itself when the bundle has no entry, so a
    /// missing translation is visible but never fatal.
    #[must_use]
    pub fn text(&self, id: TextId) -> &str {
        self.text_by_key(id.key())
    }

    /// Look up a string by raw key (used for forward-compatible lookups).
    #[must_use]
    pub fn text_by_key<'a>(&'a self, key: &'a str) -> &'a str {
        self.entries.get(key).map_or(key, String::as_str)
    }

    /// Whether the bundle contains `id`.
    #[must_use]
    pub fn contains(&self, id: TextId) -> bool {
        self.entries.contains_key(id.key())
    }

    /// All keys in the bundle, sorted.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Look up `id` and fill `{name}` placeholders from `args`.
    ///
    /// Unknown placeholders are left untouched.
    #[must_use]
    pub fn format(&self, id: TextId, args: &[(&str, &str)]) -> String {
        format_template(self.text(id), args)
    }
}

/// Fill `{name}` placeholders in `template` from `args`.
#[must_use]
pub fn format_template(template: &str, args: &[(&str, &str)]) -> String {
    let mut result = template.to_owned();
    for (name, value) in args {
        result = result.replace(&format!("{{{name}}}"), value);
    }
    result
}

/// Shorthand for [`Bundle::english`] plus [`Bundle::text`].
#[must_use]
pub fn t(id: TextId) -> &'static str {
    Bundle::english().text(id)
}

/// Shorthand for [`Bundle::english`] plus [`Bundle::format`].
#[must_use]
pub fn t_args(id: TextId, args: &[(&str, &str)]) -> String {
    Bundle::english().format(id, args)
}

/// Display-name identifier for a domain, when it has one.
///
/// Unknown domains return `None`; callers fall back to the raw domain id.
#[must_use]
pub fn domain_title(domain: &str) -> Option<TextId> {
    match domain {
        "pages" => Some(TextId::DOMAIN_PAGES),
        "editing" => Some(TextId::DOMAIN_EDITING),
        "conversion" => Some(TextId::DOMAIN_CONVERSION),
        "ocr" => Some(TextId::DOMAIN_OCR),
        "forms" => Some(TextId::DOMAIN_FORMS),
        "security" => Some(TextId::DOMAIN_SECURITY),
        "batch" => Some(TextId::DOMAIN_BATCH),
        "reader" => Some(TextId::DOMAIN_READER),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{ALL_TEXT_IDS, Bundle, TextId, format_template, t};

    #[test]
    fn embedded_bundle_parses() {
        let bundle = Bundle::english();
        assert!(bundle.keys().next().is_some(), "bundle must not be empty");
    }

    #[test]
    fn every_declared_id_exists_and_no_orphans() {
        let bundle = Bundle::english();
        for id in ALL_TEXT_IDS {
            assert!(bundle.contains(*id), "missing bundle entry for {id}");
            assert!(!bundle.text(*id).trim().is_empty(), "empty entry for {id}");
        }
        let declared: std::collections::BTreeSet<&str> =
            ALL_TEXT_IDS.iter().map(|id| id.key()).collect();
        assert_eq!(declared.len(), ALL_TEXT_IDS.len(), "duplicate TextId key");
        for key in bundle.keys() {
            assert!(declared.contains(key), "orphan bundle entry: {key}");
        }
    }

    #[test]
    fn ids_are_unique_and_lookup_works() {
        assert_eq!(t(TextId::APP_TITLE), "my-pdf-utils");
        let missing = TextId::from_key_for_test("no.such.key");
        assert_eq!(t(missing), "no.such.key", "missing keys degrade to key");
    }

    #[test]
    fn placeholders_are_filled() {
        assert_eq!(
            format_template("Page {page} of {total}", &[("page", "2"), ("total", "9")]),
            "Page 2 of 9"
        );
        assert_eq!(format_template("no placeholders", &[]), "no placeholders");
        assert_eq!(format_template("{unknown}", &[("other", "x")]), "{unknown}");
    }

    impl TextId {
        fn from_key_for_test(key: &'static str) -> Self {
            Self(key)
        }
    }
}
