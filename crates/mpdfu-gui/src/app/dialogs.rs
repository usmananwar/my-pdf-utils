//! Modal dialog framework with a consistent frame and keyboard behaviour.
//!
//! One [`Modal`] describes title, body, and buttons; [`ModalStack`] owns the
//! open modals and [`show_modal`] renders the top one. Every dialog therefore
//! shares the same frame, Escape handling, focus/default-button rules, and
//! destructive-action treatment:
//!
//! - Escape maps to the Cancel button when there is one, otherwise to the
//!   default button if it is non-destructive.
//! - The default button receives keyboard focus when nothing else has it, so
//!   Enter/Space activate it through egui's normal button handling.
//! - Destructive confirmations always default to Cancel and state their
//!   consequence in the body.
//!
//! The model (outcomes, defaults, Escape resolution) is pure and tested
//! headlessly; only [`show_modal`] needs an egui context.

use eframe::egui;

use crate::app::shortcuts::modifier_label;
use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::tabs::TabId;
use crate::theme::Palette;

/// Stable identifier of one modal instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModalId(u64);

impl ModalId {
    /// Wrap a raw value.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// What a dialog button (or Escape) decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalOutcome {
    /// Close the dialog and do nothing else.
    Dismiss,
    /// Discard a tab's changes and close it.
    DiscardTab(TabId),
    /// Close every tab except this one.
    CloseOthersConfirmed(TabId),
    /// Clear the recent-files list.
    ClearRecentConfirmed,
    /// Dismiss the first-run welcome (persisted).
    DismissWelcome,
    /// Quit the application, discarding unsaved changes.
    QuitConfirmed,
    /// Acknowledge an informational dialog.
    Acknowledge,
}

/// Visual/semantic role of a dialog button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// Primary action, receives focus.
    Default,
    /// Safe way out; Escape resolves to it.
    Cancel,
    /// Destructive action, rendered with the danger role.
    Destructive,
    /// Neutral action.
    Normal,
}

/// One dialog button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModalButton {
    /// Label from the string bundle.
    pub label: TextId,
    /// Role.
    pub kind: ButtonKind,
    /// Decision when activated.
    pub outcome: ModalOutcome,
}

impl ModalButton {
    /// Build a button.
    #[must_use]
    pub fn new(label: TextId, kind: ButtonKind, outcome: ModalOutcome) -> Self {
        Self {
            label,
            kind,
            outcome,
        }
    }
}

/// Content of a modal below its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModalBody {
    /// First-run welcome.
    Welcome,
    /// About box with version/build data.
    About {
        /// Version line.
        version: String,
        /// Build/target line.
        build: String,
    },
    /// Privacy statement.
    Privacy {
        /// Local configuration directory.
        config_dir: String,
    },
    /// Keyboard shortcut overview.
    Shortcuts,
    /// Structured runtime error.
    Error(ErrorReport),
    /// Unsaved-changes question.
    UnsavedClose {
        /// Tab that would close.
        tab_id: TabId,
        /// Resolved display title.
        tab_title: String,
    },
    /// Generic confirmation.
    Confirm {
        /// What is being confirmed.
        summary: String,
        /// What happens if confirmed.
        consequence: Option<String>,
    },
    /// Plain informational text.
    Info(String),
}

/// One dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Modal {
    id: ModalId,
    /// Title from the string bundle.
    pub title: TextId,
    /// Body content.
    pub body: ModalBody,
    /// Buttons in declaration order.
    pub buttons: Vec<ModalButton>,
    /// Index of the button that receives focus.
    pub default_button: usize,
    /// Whether Escape may close the dialog.
    pub dismissible: bool,
}

impl Modal {
    /// Identity of this modal instance.
    #[must_use]
    pub fn id(&self) -> ModalId {
        self.id
    }

    fn two_buttons(
        id: ModalId,
        title: TextId,
        body: ModalBody,
        first: ModalButton,
        second: ModalButton,
    ) -> Self {
        Self {
            id,
            title,
            body,
            buttons: vec![first, second],
            default_button: 1,
            dismissible: true,
        }
    }

    /// First-run welcome. The only button persists the dismissal.
    #[must_use]
    pub fn welcome(id: ModalId) -> Self {
        Self {
            id,
            title: TextId::WELCOME_TITLE,
            body: ModalBody::Welcome,
            buttons: vec![ModalButton::new(
                TextId::WELCOME_START,
                ButtonKind::Default,
                ModalOutcome::DismissWelcome,
            )],
            default_button: 0,
            dismissible: true,
        }
    }

    /// About box.
    #[must_use]
    pub fn about(id: ModalId, version: String, build: String) -> Self {
        Self {
            id,
            title: TextId::DIALOG_ABOUT_TITLE,
            body: ModalBody::About { version, build },
            buttons: vec![ModalButton::new(
                TextId::COMMON_CLOSE,
                ButtonKind::Default,
                ModalOutcome::Acknowledge,
            )],
            default_button: 0,
            dismissible: true,
        }
    }

    /// Privacy statement.
    #[must_use]
    pub fn privacy(id: ModalId, config_dir: String) -> Self {
        Self {
            id,
            title: TextId::DIALOG_PRIVACY_TITLE,
            body: ModalBody::Privacy { config_dir },
            buttons: vec![ModalButton::new(
                TextId::COMMON_CLOSE,
                ButtonKind::Default,
                ModalOutcome::Acknowledge,
            )],
            default_button: 0,
            dismissible: true,
        }
    }

    /// Keyboard shortcut overview.
    #[must_use]
    pub fn shortcuts(id: ModalId) -> Self {
        Self {
            id,
            title: TextId::DIALOG_SHORTCUTS_TITLE,
            body: ModalBody::Shortcuts,
            buttons: vec![ModalButton::new(
                TextId::COMMON_CLOSE,
                ButtonKind::Default,
                ModalOutcome::Acknowledge,
            )],
            default_button: 0,
            dismissible: true,
        }
    }

    /// Error dialog with copyable technical detail.
    #[must_use]
    pub fn error(id: ModalId, report: ErrorReport) -> Self {
        Self {
            id,
            title: report.title,
            body: ModalBody::Error(report),
            buttons: vec![ModalButton::new(
                TextId::COMMON_CLOSE,
                ButtonKind::Default,
                ModalOutcome::Acknowledge,
            )],
            default_button: 0,
            dismissible: true,
        }
    }

    /// Unsaved-changes confirmation for closing `tab`.
    ///
    /// Discard is destructive and Cancel is the default, so Enter can never
    /// lose data.
    #[must_use]
    pub fn unsaved_close(id: ModalId, tab_id: TabId, tab_title: String) -> Self {
        Self::two_buttons(
            id,
            TextId::DIALOG_UNSAVED_TITLE,
            ModalBody::UnsavedClose { tab_id, tab_title },
            ModalButton::new(
                TextId::COMMON_DISCARD,
                ButtonKind::Destructive,
                ModalOutcome::DiscardTab(tab_id),
            ),
            ModalButton::new(
                TextId::COMMON_CANCEL,
                ButtonKind::Cancel,
                ModalOutcome::Dismiss,
            ),
        )
    }

    /// Confirmation before closing every other tab.
    #[must_use]
    pub fn close_others(id: ModalId, keep: TabId, count: usize) -> Self {
        Self::two_buttons(
            id,
            TextId::DIALOG_CLOSE_OTHERS_TITLE,
            ModalBody::Confirm {
                summary: t_args(
                    TextId::DIALOG_CLOSE_OTHERS_BODY,
                    &[("count", &count.to_string())],
                ),
                consequence: Some(t(TextId::DIALOG_UNSAVED_CONSEQUENCE).to_owned()),
            },
            ModalButton::new(
                TextId::COMMON_CLOSE,
                ButtonKind::Destructive,
                ModalOutcome::CloseOthersConfirmed(keep),
            ),
            ModalButton::new(
                TextId::COMMON_CANCEL,
                ButtonKind::Cancel,
                ModalOutcome::Dismiss,
            ),
        )
    }

    /// Confirmation before clearing the recent-files list.
    #[must_use]
    pub fn clear_recent(id: ModalId, count: usize) -> Self {
        Self::two_buttons(
            id,
            TextId::DIALOG_CLEAR_RECENT_TITLE,
            ModalBody::Confirm {
                summary: t_args(
                    TextId::DIALOG_CLEAR_RECENT_BODY,
                    &[("count", &count.to_string())],
                ),
                consequence: None,
            },
            ModalButton::new(
                TextId::COMMON_CLEAR,
                ButtonKind::Destructive,
                ModalOutcome::ClearRecentConfirmed,
            ),
            ModalButton::new(
                TextId::COMMON_CANCEL,
                ButtonKind::Cancel,
                ModalOutcome::Dismiss,
            ),
        )
    }

    /// Confirmation before quitting with unsaved changes.
    #[must_use]
    pub fn quit(id: ModalId, modified_count: usize) -> Self {
        Self::two_buttons(
            id,
            TextId::DIALOG_QUIT_TITLE,
            ModalBody::Confirm {
                summary: t_args(
                    TextId::DIALOG_QUIT_BODY,
                    &[("count", &modified_count.to_string())],
                ),
                consequence: Some(t(TextId::DIALOG_QUIT_CONSEQUENCE).to_owned()),
            },
            ModalButton::new(
                TextId::COMMON_DISCARD,
                ButtonKind::Destructive,
                ModalOutcome::QuitConfirmed,
            ),
            ModalButton::new(
                TextId::COMMON_CANCEL,
                ButtonKind::Cancel,
                ModalOutcome::Dismiss,
            ),
        )
    }

    /// Informational dialog with one text body.
    #[must_use]
    pub fn info(id: ModalId, title: TextId, text: String) -> Self {
        Self {
            id,
            title,
            body: ModalBody::Info(text),
            buttons: vec![ModalButton::new(
                TextId::COMMON_CLOSE,
                ButtonKind::Default,
                ModalOutcome::Acknowledge,
            )],
            default_button: 0,
            dismissible: true,
        }
    }

    /// Outcome produced by Escape, if the dialog may be dismissed that way.
    #[must_use]
    pub fn escape_outcome(&self) -> Option<ModalOutcome> {
        if !self.dismissible {
            return None;
        }
        if let Some(cancel) = self
            .buttons
            .iter()
            .find(|button| button.kind == ButtonKind::Cancel)
        {
            return Some(cancel.outcome);
        }
        let default = self.buttons.get(self.default_button)?;
        if default.kind == ButtonKind::Destructive {
            return None;
        }
        Some(default.outcome)
    }
}

/// Stack of open modals; only the top one is interactive.
#[derive(Debug, Default)]
pub struct ModalStack {
    open: Vec<Modal>,
    next_id: u64,
}

impl ModalStack {
    /// An empty stack.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserve an id for a new modal.
    pub fn next_id(&mut self) -> ModalId {
        let id = ModalId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Push a modal on top.
    pub fn push(&mut self, modal: Modal) {
        self.open.push(modal);
    }

    /// The top modal.
    #[must_use]
    pub fn top(&self) -> Option<&Modal> {
        self.open.last()
    }

    /// Whether any modal is open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    /// Whether no modal is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Number of open modals.
    #[must_use]
    pub fn len(&self) -> usize {
        self.open.len()
    }

    /// Pop the top modal.
    pub fn pop(&mut self) -> Option<Modal> {
        self.open.pop()
    }

    /// Remove every modal.
    pub fn clear(&mut self) {
        self.open.clear();
    }

    /// Outcome Escape would produce for the top modal.
    #[must_use]
    pub fn escape_outcome(&self) -> Option<ModalOutcome> {
        self.top().and_then(Modal::escape_outcome)
    }
}

/// Render `modal` centered over the window. Returns the clicked button's
/// outcome, if any.
#[must_use]
pub fn show_modal(ctx: &egui::Context, modal: &Modal, palette: &Palette) -> Option<ModalOutcome> {
    let mut outcome = None;
    egui::Modal::new(egui::Id::new(("shell_modal", modal.id.value()))).show(ctx, |ui| {
        ui.set_min_width(380.0);
        ui.set_max_width(600.0);
        ui.heading(t(modal.title));
        ui.add_space(4.0);
        match &modal.body {
            ModalBody::Welcome => {
                ui.label(t(TextId::WELCOME_BODY));
                ui.add_space(4.0);
                ui.label(egui::RichText::new(t(TextId::WELCOME_LOCAL_ONLY)).weak());
            }
            ModalBody::About { version, build } => {
                ui.label(t(TextId::DIALOG_ABOUT_DESCRIPTION));
                ui.add_space(6.0);
                ui.label(t_args(
                    TextId::DIALOG_ABOUT_VERSION,
                    &[("version", version)],
                ));
                ui.label(t_args(TextId::DIALOG_ABOUT_BUILD, &[("build", build)]));
                ui.label(t(TextId::DIALOG_ABOUT_LICENSE));
                ui.label(egui::RichText::new(t(TextId::DIALOG_ABOUT_TOOLKIT)).weak());
            }
            ModalBody::Privacy { config_dir } => {
                ui.label(t(TextId::DIALOG_PRIVACY_BODY));
                ui.add_space(6.0);
                ui.label(t_args(
                    TextId::DIALOG_PRIVACY_STORAGE,
                    &[("dir", config_dir)],
                ));
                ui.label(egui::RichText::new(t(TextId::DIALOG_PRIVACY_TELEMETRY)).weak());
            }
            ModalBody::Shortcuts => show_shortcuts(ui),
            ModalBody::Error(report) => show_error(ui, report),
            ModalBody::UnsavedClose {
                tab_title,
                tab_id: _,
            } => {
                ui.label(t_args(TextId::DIALOG_UNSAVED_BODY, &[("name", tab_title)]));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(t(TextId::DIALOG_UNSAVED_CONSEQUENCE))
                        .color(palette.danger.to_color32()),
                );
            }
            ModalBody::Confirm {
                summary,
                consequence,
            } => {
                ui.label(summary);
                if let Some(consequence) = consequence {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(consequence).color(palette.danger.to_color32()));
                }
            }
            ModalBody::Info(text) => {
                if !text.is_empty() {
                    ui.label(text);
                }
            }
        }
        ui.add_space(8.0);
        ui.separator();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (index, button) in modal.buttons.iter().enumerate().rev() {
                let mut text = egui::RichText::new(t(button.label));
                if button.kind == ButtonKind::Destructive {
                    text = text.color(palette.danger.to_color32());
                } else if button.kind == ButtonKind::Default {
                    text = text.strong();
                }
                let response = ui.add(egui::Button::new(text));
                if index == modal.default_button && ui.memory(|memory| memory.focused().is_none()) {
                    response.request_focus();
                }
                if response.clicked() {
                    outcome = Some(button.outcome);
                }
            }
        });
    });
    outcome
}

fn show_error(ui: &mut egui::Ui, report: &ErrorReport) {
    ui.label(
        egui::RichText::new(t_args(
            TextId::ERROR_WHAT_FAILED,
            &[("operation", &report.operation)],
        ))
        .strong(),
    );
    if let Some(file) = &report.file {
        ui.label(t_args(
            TextId::ERROR_FILE,
            &[("path", &file.display().to_string())],
        ));
    }
    ui.label(t_args(TextId::ERROR_CAUSE, &[("cause", &report.cause)]));
    ui.label(t_args(
        TextId::ERROR_NEXT,
        &[("action", &report.next_action)],
    ));
    ui.add_space(4.0);
    egui::CollapsingHeader::new(t(TextId::ERROR_DETAILS)).show(ui, |ui| {
        let mut detail = report.technical.clone();
        let response = ui.add(
            egui::TextEdit::multiline(&mut detail)
                .font(egui::TextStyle::Monospace)
                .desired_width(f32::INFINITY)
                .interactive(false),
        );
        crate::a11y::name_text(&response, t(TextId::ERROR_DETAILS));
        if ui.button(t(TextId::COMMON_COPY)).clicked() {
            ui.ctx().copy_text(report.technical.clone());
        }
    });
}

/// One row of the shortcut overview: a label and a key chord.
struct ShortcutRow {
    label: TextId,
    chord: KeyChord,
}

enum KeyChord {
    /// Chord prefixed with the platform modifier (Ctrl/âŒ˜).
    Mod(&'static str),
    /// Literal chord.
    Plain(&'static str),
}

const FILE_SHORTCUTS: &[ShortcutRow] = &[
    ShortcutRow {
        label: TextId::SHORTCUT_OPEN_FILE,
        chord: KeyChord::Mod("O"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_CLOSE_TAB,
        chord: KeyChord::Mod("W"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_CLOSE_OTHERS,
        chord: KeyChord::Mod("Shift+W"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_NEXT_TAB,
        chord: KeyChord::Mod("Tab"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_PREV_TAB,
        chord: KeyChord::Mod("Shift+Tab"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_MOVE_TAB_LEFT,
        chord: KeyChord::Mod("Shift+PgUp"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_MOVE_TAB_RIGHT,
        chord: KeyChord::Mod("Shift+PgDn"),
    },
];

const VIEW_SHORTCUTS: &[ShortcutRow] = &[
    ShortcutRow {
        label: TextId::SHORTCUT_COMMAND_PALETTE,
        chord: KeyChord::Mod("K"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_HOME,
        chord: KeyChord::Plain("Alt+Home"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_TOGGLE_THEME,
        chord: KeyChord::Mod("Shift+L"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_ABOUT,
        chord: KeyChord::Mod("Shift+A"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_HELP,
        chord: KeyChord::Plain("F1"),
    },
    ShortcutRow {
        label: TextId::SHORTCUT_ESCAPE,
        chord: KeyChord::Plain("Esc"),
    },
];

fn show_shortcuts(ui: &mut egui::Ui) {
    show_shortcut_group(ui, TextId::SHORTCUT_GROUP_FILE, FILE_SHORTCUTS);
    ui.add_space(6.0);
    show_shortcut_group(ui, TextId::SHORTCUT_GROUP_VIEW, VIEW_SHORTCUTS);
    ui.add_space(6.0);
    ui.label(egui::RichText::new(t(TextId::A11Y_FOCUS_HINT)).weak());
}

fn show_shortcut_group(ui: &mut egui::Ui, title: TextId, rows: &[ShortcutRow]) {
    ui.label(egui::RichText::new(t(title)).strong());
    egui::Grid::new(title.key())
        .num_columns(2)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            for row in rows {
                ui.label(t(row.label));
                let chord = match row.chord {
                    KeyChord::Mod(suffix) => format!("{}+{suffix}", modifier_label()),
                    KeyChord::Plain(literal) => literal.to_owned(),
                };
                ui.label(egui::RichText::new(chord).monospace());
                ui.end_row();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{ButtonKind, Modal, ModalBody, ModalId, ModalOutcome, ModalStack, show_modal};
    use crate::model::errors::ErrorReport;
    use crate::model::tabs::TabId;
    use crate::theme::DARK;
    use eframe::egui;
    use mpdfu_runtime::MpdfuError;

    fn id(value: u64) -> ModalId {
        ModalId::new(value)
    }

    #[test]
    fn unsaved_close_is_destructive_but_defaults_to_cancel() {
        let modal = Modal::unsaved_close(id(1), TabId::from_raw_for_test(7), "a.pdf".to_owned());
        assert_eq!(modal.title, crate::i18n::TextId::DIALOG_UNSAVED_TITLE);
        assert!(matches!(modal.body, ModalBody::UnsavedClose { .. }));
        assert_eq!(modal.default_button, 1);
        let default = modal.buttons.get(modal.default_button);
        assert!(default.is_some());
        if let Some(default) = default {
            assert_eq!(default.kind, ButtonKind::Cancel);
        }
        assert_eq!(
            modal.escape_outcome(),
            Some(ModalOutcome::Dismiss),
            "Escape must always be the safe way out"
        );
        assert!(
            modal
                .buttons
                .iter()
                .any(|button| button.kind == ButtonKind::Destructive)
        );
    }

    #[test]
    fn welcome_escape_dismisses_persistently() {
        let modal = Modal::welcome(id(2));
        assert_eq!(modal.default_button, 0);
        assert_eq!(modal.escape_outcome(), Some(ModalOutcome::DismissWelcome));
    }

    #[test]
    fn destructive_confirmation_never_escapes_into_the_destructive_action() {
        let modal = Modal::clear_recent(id(3), 4);
        assert_eq!(modal.escape_outcome(), Some(ModalOutcome::Dismiss));
        let consequence_is_destructive_default = modal
            .buttons
            .get(modal.default_button)
            .is_some_and(|button| button.kind == ButtonKind::Destructive);
        assert!(!consequence_is_destructive_default);
    }

    #[test]
    fn stack_dispatches_only_the_top_modal() {
        let mut stack = ModalStack::new();
        assert!(!stack.is_open());
        let first = stack.next_id();
        let second = stack.next_id();
        assert_ne!(first, second);
        stack.push(Modal::about(first, "0.1.0".to_owned(), "test".to_owned()));
        stack.push(Modal::welcome(second));
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.top().map(Modal::id), Some(second));
        assert_eq!(stack.escape_outcome(), Some(ModalOutcome::DismissWelcome));
        assert!(stack.pop().is_some());
        assert_eq!(stack.top().map(Modal::id), Some(first));
        stack.clear();
        assert!(!stack.is_open());
        assert_eq!(stack.escape_outcome(), None);
    }

    #[test]
    fn error_modal_keeps_the_structured_report() {
        let report = ErrorReport::from_error(&MpdfuError::unsupported("bad encoding"), "opening");
        let modal = Modal::error(id(4), report.clone());
        assert_eq!(modal.title, report.title);
        assert!(matches!(modal.body, ModalBody::Error(_)));
        assert_eq!(modal.escape_outcome(), Some(ModalOutcome::Acknowledge));
    }

    #[test]
    fn every_modal_renders_headlessly() {
        let mut host = ModalStack::new();
        let modals = [
            Modal::welcome(host.next_id()),
            Modal::about(host.next_id(), "0.1.0".to_owned(), "test-build".to_owned()),
            Modal::privacy(host.next_id(), "/home/user/.config".to_owned()),
            Modal::shortcuts(host.next_id()),
            Modal::unsaved_close(
                host.next_id(),
                TabId::from_raw_for_test(1),
                "a.pdf".to_owned(),
            ),
            Modal::close_others(host.next_id(), TabId::from_raw_for_test(1), 2),
            Modal::clear_recent(host.next_id(), 3),
            Modal::quit(host.next_id(), 1),
            Modal::info(
                host.next_id(),
                crate::i18n::TextId::FILES_SKIPPED_TITLE,
                "one file".to_owned(),
            ),
            Modal::error(
                host.next_id(),
                ErrorReport::from_error(&MpdfuError::internal("demo"), "testing"),
            ),
        ];
        for modal in modals {
            host.push(modal);
        }

        let context = egui::Context::default();
        while let Some(modal) = host.top().cloned() {
            let _ = context.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |_ui| {
                    let outcome = show_modal(ctx, &modal, &DARK);
                    assert!(
                        outcome.is_none(),
                        "no button is clicked in a headless frame"
                    );
                });
            });
            host.pop();
        }
    }
}
