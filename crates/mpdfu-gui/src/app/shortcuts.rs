//! Keyboard shortcut resolution, kept as a pure function for testability.
//!
//! The shell feeds every pressed key (without repeats) through [`resolve`];
//! the returned [`ShortcutAction`] is dispatched like any other action. `Mod`
//! means Ctrl on Windows/Linux and Command on macOS, matching egui's
//! [`egui::Modifiers::command`].

use eframe::egui;

/// A keyboard-triggered shell action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    /// Open the file picker.
    OpenFile,
    /// Open the command palette.
    CommandPalette,
    /// Close the active tab.
    CloseTab,
    /// Close every other tab.
    CloseOthers,
    /// Activate the next tab.
    NextTab,
    /// Activate the previous tab.
    PrevTab,
    /// Move the active tab left.
    MoveTabLeft,
    /// Move the active tab right.
    MoveTabRight,
    /// Show the home screen.
    Home,
    /// Toggle light/dark theme.
    ToggleTheme,
    /// Show the About dialog.
    About,
    /// Show the shortcut overview.
    Help,
    /// Close the current dialog or cancel the current interaction.
    Escape,
}

/// Resolve one key press to an action, if it matches a shell shortcut.
#[must_use]
pub fn resolve(key: egui::Key, modifiers: egui::Modifiers) -> Option<ShortcutAction> {
    let command = modifiers.command;
    let shift = modifiers.shift;
    let alt = modifiers.alt;
    match key {
        egui::Key::O if command && !shift => Some(ShortcutAction::OpenFile),
        egui::Key::K if command => Some(ShortcutAction::CommandPalette),
        egui::Key::W if command && shift => Some(ShortcutAction::CloseOthers),
        egui::Key::W if command => Some(ShortcutAction::CloseTab),
        egui::Key::Tab if command && shift => Some(ShortcutAction::PrevTab),
        egui::Key::PageDown if command && shift => Some(ShortcutAction::MoveTabRight),
        egui::Key::PageUp if command && shift => Some(ShortcutAction::MoveTabLeft),
        egui::Key::Tab | egui::Key::PageDown if command => Some(ShortcutAction::NextTab),
        egui::Key::PageUp if command => Some(ShortcutAction::PrevTab),
        egui::Key::Home if alt => Some(ShortcutAction::Home),
        egui::Key::L if command && shift => Some(ShortcutAction::ToggleTheme),
        egui::Key::A if command && shift => Some(ShortcutAction::About),
        egui::Key::F1 => Some(ShortcutAction::Help),
        egui::Key::Escape => Some(ShortcutAction::Escape),
        _ => None,
    }
}

/// Human-readable modifier prefix for the current platform.
#[must_use]
pub fn modifier_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    }
}

#[cfg(test)]
mod tests {
    use super::{ShortcutAction, resolve};
    use eframe::egui;

    fn modifiers(command: bool, shift: bool, alt: bool) -> egui::Modifiers {
        egui::Modifiers {
            alt,
            ctrl: command && !cfg!(target_os = "macos"),
            shift,
            mac_cmd: command && cfg!(target_os = "macos"),
            command,
        }
    }

    fn bare() -> egui::Modifiers {
        modifiers(false, false, false)
    }

    #[test]
    fn command_shortcuts_resolve() {
        let cmd = modifiers(true, false, false);
        assert_eq!(resolve(egui::Key::O, cmd), Some(ShortcutAction::OpenFile));
        assert_eq!(
            resolve(egui::Key::K, cmd),
            Some(ShortcutAction::CommandPalette)
        );
        assert_eq!(resolve(egui::Key::W, cmd), Some(ShortcutAction::CloseTab));
        assert_eq!(resolve(egui::Key::Tab, cmd), Some(ShortcutAction::NextTab));
        assert_eq!(
            resolve(egui::Key::PageDown, cmd),
            Some(ShortcutAction::NextTab)
        );
        assert_eq!(
            resolve(egui::Key::PageUp, cmd),
            Some(ShortcutAction::PrevTab)
        );
    }

    #[test]
    fn shift_variants_win_over_plain_variants() {
        let cmd_shift = modifiers(true, true, false);
        assert_eq!(
            resolve(egui::Key::W, cmd_shift),
            Some(ShortcutAction::CloseOthers)
        );
        assert_eq!(
            resolve(egui::Key::Tab, cmd_shift),
            Some(ShortcutAction::PrevTab)
        );
        assert_eq!(
            resolve(egui::Key::PageDown, cmd_shift),
            Some(ShortcutAction::MoveTabRight)
        );
        assert_eq!(
            resolve(egui::Key::PageUp, cmd_shift),
            Some(ShortcutAction::MoveTabLeft)
        );
        assert_eq!(
            resolve(egui::Key::L, cmd_shift),
            Some(ShortcutAction::ToggleTheme)
        );
        assert_eq!(
            resolve(egui::Key::A, cmd_shift),
            Some(ShortcutAction::About)
        );
    }

    #[test]
    fn alt_and_plain_keys() {
        assert_eq!(
            resolve(egui::Key::Home, modifiers(false, false, true)),
            Some(ShortcutAction::Home)
        );
        assert_eq!(resolve(egui::Key::F1, bare()), Some(ShortcutAction::Help));
        assert_eq!(
            resolve(egui::Key::Escape, bare()),
            Some(ShortcutAction::Escape)
        );
        assert_eq!(resolve(egui::Key::O, bare()), None);
        assert_eq!(resolve(egui::Key::Home, bare()), None);
        assert_eq!(resolve(egui::Key::Q, modifiers(true, false, false)), None);
    }
}
