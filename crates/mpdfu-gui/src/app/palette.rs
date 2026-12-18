//! Command palette: grouped, discoverable commands with keyboard-driven
//! filtering.
//!
//! The command list is rebuilt from the same [`crate::DOMAINS`] registration
//! the menus and navigation use, so a new domain screen is automatically
//! searchable. Filtering and selection are a pure model
//! ([`PaletteState::filtered`]) tested without a window; [`show_palette`]
//! draws it as a modal overlay.

use eframe::egui;
use mpdfu_runtime::DomainRegistration;

use crate::action::Action;
use crate::i18n::{TextId, domain_title, t};

/// One entry in the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteCommand {
    /// Stable id used for matching and tests.
    pub id: String,
    /// Display label (already resolved from the bundle or a domain spec).
    pub label: String,
    /// Group heading shown above the entry.
    pub group: String,
    /// What running the command does.
    pub action: Action,
}

impl PaletteCommand {
    /// Build a command from a bundle label.
    #[must_use]
    pub fn text(id: &str, label: TextId, group: TextId, action: Action) -> Self {
        Self {
            id: id.to_owned(),
            label: t(label).to_owned(),
            group: t(group).to_owned(),
            action,
        }
    }

    /// Whether `query` (lowercase) matches this command.
    fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        self.label.to_lowercase().contains(query)
            || self.group.to_lowercase().contains(query)
            || self.id.contains(query)
    }
}

/// Shell commands that do not belong to a domain.
#[must_use]
pub fn shell_commands() -> Vec<PaletteCommand> {
    use crate::i18n::TextId;
    vec![
        PaletteCommand::text(
            "home",
            TextId::MENU_HOME,
            TextId::PALETTE_GROUP_NAVIGATION,
            Action::ShowHome,
        ),
        PaletteCommand::text(
            "open-file",
            TextId::MENU_OPEN,
            TextId::PALETTE_GROUP_SHELL,
            Action::OpenFilePicker,
        ),
        PaletteCommand::text(
            "command-palette",
            TextId::MENU_COMMAND_PALETTE,
            TextId::PALETTE_GROUP_SHELL,
            Action::OpenPalette,
        ),
        PaletteCommand::text(
            "toggle-theme",
            TextId::MENU_TOGGLE_THEME,
            TextId::PALETTE_GROUP_SHELL,
            Action::ToggleTheme,
        ),
        PaletteCommand::text(
            "about",
            TextId::MENU_ABOUT,
            TextId::PALETTE_GROUP_SHELL,
            Action::ShowAbout,
        ),
        PaletteCommand::text(
            "privacy",
            TextId::MENU_PRIVACY,
            TextId::PALETTE_GROUP_SHELL,
            Action::ShowPrivacy,
        ),
        PaletteCommand::text(
            "shortcuts",
            TextId::MENU_SHORTCUTS,
            TextId::PALETTE_GROUP_SHELL,
            Action::ShowShortcuts,
        ),
        PaletteCommand::text(
            "next-tab",
            TextId::MENU_NEXT_TAB,
            TextId::PALETTE_GROUP_FILES,
            Action::NextTab,
        ),
        PaletteCommand::text(
            "prev-tab",
            TextId::MENU_PREV_TAB,
            TextId::PALETTE_GROUP_FILES,
            Action::PrevTab,
        ),
        PaletteCommand::text(
            "close-tab",
            TextId::MENU_CLOSE_TAB,
            TextId::PALETTE_GROUP_FILES,
            Action::CloseActiveTab,
        ),
        PaletteCommand::text(
            "close-others",
            TextId::MENU_CLOSE_OTHERS,
            TextId::PALETTE_GROUP_FILES,
            Action::CloseOtherTabs,
        ),
    ]
}

/// One command per registered domain screen, grouped by domain.
#[must_use]
pub fn domain_commands(domains: &[DomainRegistration]) -> Vec<PaletteCommand> {
    let mut commands = Vec::new();
    for domain in domains {
        let group = domain_title(domain.domain)
            .map_or_else(|| domain.domain.to_owned(), |id| t(id).to_owned());
        for screen in domain.screens {
            commands.push(PaletteCommand {
                id: format!("screen:{}", screen.id),
                label: screen.title.to_owned(),
                group: group.clone(),
                action: Action::ShowScreen(screen.id.to_owned()),
            });
        }
    }
    commands
}

/// All palette commands in display order.
#[must_use]
pub fn all_commands(domains: &[DomainRegistration]) -> Vec<PaletteCommand> {
    let mut commands = shell_commands();
    commands.extend(domain_commands(domains));
    commands
}

/// Open/closed state, query, and list selection.
#[derive(Debug, Default)]
pub struct PaletteState {
    open: bool,
    query: String,
    selected: usize,
}

impl PaletteState {
    /// A closed palette with an empty query.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Open the palette with a fresh query.
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
    }

    /// Close the palette.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Whether the palette is visible.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Current filter text.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Mutable filter text.
    pub fn query_mut(&mut self) -> &mut String {
        &mut self.query
    }

    /// Index of the highlighted entry.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Move the highlight by `delta`, wrapping within `count` entries.
    pub fn move_selection(&mut self, delta: isize, count: usize) {
        if count == 0 {
            self.selected = 0;
            return;
        }
        let count = isize::try_from(count).unwrap_or(isize::MAX);
        let current = isize::try_from(self.selected).unwrap_or(0);
        let next = (current + delta).rem_euclid(count);
        self.selected = usize::try_from(next).unwrap_or(0);
    }

    /// Commands matching the current query, in original order.
    #[must_use]
    pub fn filtered<'a>(&self, commands: &'a [PaletteCommand]) -> Vec<&'a PaletteCommand> {
        let query = self.query.to_lowercase();
        commands
            .iter()
            .filter(|command| command.matches(&query))
            .collect()
    }

    /// Index of the selected entry after clamping to `count` entries.
    #[must_use]
    pub fn clamped_selection(&self, count: usize) -> usize {
        if count == 0 {
            0
        } else {
            self.selected.min(count - 1)
        }
    }
}

/// Draw the palette. Returns the command to run, if one was chosen.
pub fn show_palette(
    ctx: &egui::Context,
    state: &mut PaletteState,
    commands: &[PaletteCommand],
) -> Option<Action> {
    if !state.open {
        return None;
    }
    let mut chosen = None;
    let mut close = false;
    egui::Modal::new(egui::Id::new("shell_command_palette")).show(ctx, |ui| {
        ui.set_min_width(520.0);
        let edit = ui.add(
            egui::TextEdit::singleline(state.query_mut())
                .hint_text(t(TextId::PALETTE_HINT))
                .desired_width(f32::INFINITY),
        );
        crate::a11y::name_text(&edit, t(TextId::A11Y_PALETTE_QUERY));
        if !edit.has_focus() {
            edit.request_focus();
        }
        let matches = state.filtered(commands);
        let count = matches.len();
        if ui.input(|input| input.key_pressed(egui::Key::ArrowDown)) {
            state.move_selection(1, count);
        }
        if ui.input(|input| input.key_pressed(egui::Key::ArrowUp)) {
            state.move_selection(-1, count);
        }
        let selected = state.clamped_selection(count);
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            close = true;
        }
        if edit.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            if let Some(command) = matches.get(selected) {
                chosen = Some(command.action.clone());
                close = true;
            }
        }
        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                if matches.is_empty() {
                    ui.label(t(TextId::PALETTE_EMPTY));
                    return;
                }
                let mut last_group: Option<&str> = None;
                for (index, command) in matches.iter().enumerate() {
                    if last_group != Some(command.group.as_str()) {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(&command.group).strong().small());
                        last_group = Some(command.group.as_str());
                    }
                    let response = ui.selectable_label(index == selected, &command.label);
                    if index == selected {
                        response.scroll_to_me(None);
                    }
                    if response.clicked() {
                        chosen = Some(command.action.clone());
                        close = true;
                    }
                }
            });
    });
    if close {
        state.close();
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::{PaletteCommand, PaletteState, all_commands, domain_commands, shell_commands};
    use crate::DOMAINS;
    use crate::action::Action;

    #[test]
    fn filtering_is_case_insensitive_and_group_aware() {
        let commands = all_commands(DOMAINS);
        let mut state = PaletteState::new();
        let all = state.filtered(&commands);
        assert_eq!(all.len(), commands.len());

        *state.query_mut() = "PAGE".to_owned();
        let matches = state.filtered(&commands);
        assert!(!matches.is_empty());
        assert!(matches.iter().any(|command| command.label == "Page Tools"));
        assert!(matches.iter().all(|command| {
            command.label.to_lowercase().contains("page")
                || command.group.to_lowercase().contains("page")
                || command.id.contains("page")
        }));

        *state.query_mut() = "ocr".to_owned();
        let matches = state.filtered(&commands);
        assert!(!matches.is_empty(), "group names are searchable");

        *state.query_mut() = "no such command".to_owned();
        assert!(state.filtered(&commands).is_empty());
    }

    #[test]
    fn selection_wraps_and_clamps() {
        let mut state = PaletteState::new();
        state.move_selection(1, 3);
        assert_eq!(state.selected(), 1);
        state.move_selection(2, 3);
        assert_eq!(state.selected(), 0);
        state.move_selection(-1, 3);
        assert_eq!(state.selected(), 2);
        state.move_selection(1, 0);
        assert_eq!(state.selected(), 0);
        assert_eq!(state.clamped_selection(0), 0);
        state.move_selection(1, 3);
        assert_eq!(state.clamped_selection(2), 1);
    }

    #[test]
    fn open_resets_query_and_close_hides() {
        let mut state = PaletteState::new();
        assert!(!state.is_open());
        state.open();
        assert!(state.is_open());
        state.query_mut().push_str("abc");
        state.close();
        state.open();
        assert!(state.query().is_empty());
    }

    #[test]
    fn commands_come_from_registration() {
        let commands = all_commands(DOMAINS);
        let expected_screens: usize = DOMAINS.iter().map(|domain| domain.screens.len()).sum();
        assert_eq!(commands.len(), shell_commands().len() + expected_screens);
        for domain in DOMAINS {
            for screen in domain.screens {
                assert!(
                    commands.iter().any(|command| {
                        command.action == Action::ShowScreen(screen.id.to_owned())
                    })
                );
            }
        }
        let screens = domain_commands(DOMAINS);
        assert_eq!(screens.len(), expected_screens);
        let deltas = PaletteCommand {
            id: "x".to_owned(),
            label: "X".to_owned(),
            group: "G".to_owned(),
            action: Action::ShowHome,
        };
        assert!(deltas.matches("x"));
        assert!(deltas.matches("g"));
        assert!(deltas.matches(""));
        assert!(!deltas.matches("zzz"));
        assert!(!shell_commands().is_empty());
    }
}
