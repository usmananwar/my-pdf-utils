//! Menu bar: grouped, discoverable commands with shortcut hints.

use std::path::PathBuf;

use eframe::egui;
use mpdfu_runtime::DomainRegistration;

use crate::action::Action;
use crate::app::shortcuts::modifier_label;
use crate::i18n::{TextId, domain_title, t};

use super::file_name;

fn chord(suffix: &str) -> String {
    format!("{}+{suffix}", modifier_label())
}

/// Draw the menu bar.
pub fn show_menu_bar(
    ui: &mut egui::Ui,
    recent: &[PathBuf],
    domains: &[DomainRegistration],
    actions: &mut Vec<Action>,
) {
    egui::MenuBar::new().ui(ui, |ui| {
        show_file_menu(ui, recent, actions);
        show_view_menu(ui, actions);
        show_tools_menu(ui, domains, actions);
        show_help_menu(ui, actions);
    });
}

fn show_file_menu(ui: &mut egui::Ui, recent: &[PathBuf], actions: &mut Vec<Action>) {
    ui.menu_button(t(TextId::MENU_FILE), |ui| {
        if ui
            .add(egui::Button::new(t(TextId::MENU_OPEN)).shortcut_text(chord("O")))
            .clicked()
        {
            actions.push(Action::OpenFilePicker);
            ui.close();
        }
        ui.menu_button(t(TextId::MENU_OPEN_RECENT), |ui| {
            if recent.is_empty() {
                ui.label(egui::RichText::new(t(TextId::MENU_NO_RECENT)).weak());
            }
            for path in recent {
                if ui.button(file_name(path)).clicked() {
                    actions.push(Action::OpenRecent(path.clone()));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button(t(TextId::MENU_CLEAR_RECENT)).clicked() {
                actions.push(Action::ClearRecent);
                ui.close();
            }
        });
        ui.separator();
        if ui
            .add(egui::Button::new(t(TextId::MENU_CLOSE_TAB)).shortcut_text(chord("W")))
            .clicked()
        {
            actions.push(Action::CloseActiveTab);
            ui.close();
        }
        if ui
            .add(egui::Button::new(t(TextId::MENU_CLOSE_OTHERS)).shortcut_text(chord("Shift+W")))
            .clicked()
        {
            actions.push(Action::CloseOtherTabs);
            ui.close();
        }
        ui.separator();
        if ui.button(t(TextId::MENU_QUIT)).clicked() {
            actions.push(Action::Quit);
            ui.close();
        }
    });
}

fn show_view_menu(ui: &mut egui::Ui, actions: &mut Vec<Action>) {
    ui.menu_button(t(TextId::MENU_VIEW), |ui| {
        menu_item(
            ui,
            TextId::MENU_HOME,
            Some("Alt+Home".to_owned()),
            Action::ShowHome,
            actions,
        );
        menu_item(
            ui,
            TextId::MENU_NEXT_TAB,
            Some(chord("Tab")),
            Action::NextTab,
            actions,
        );
        menu_item(
            ui,
            TextId::MENU_PREV_TAB,
            Some(chord("Shift+Tab")),
            Action::PrevTab,
            actions,
        );
        menu_item(
            ui,
            TextId::MENU_MOVE_TAB_LEFT,
            Some(chord("Shift+PgUp")),
            Action::MoveActiveTabLeft,
            actions,
        );
        menu_item(
            ui,
            TextId::MENU_MOVE_TAB_RIGHT,
            Some(chord("Shift+PgDn")),
            Action::MoveActiveTabRight,
            actions,
        );
        menu_item(
            ui,
            TextId::MENU_TOGGLE_THEME,
            Some(chord("Shift+L")),
            Action::ToggleTheme,
            actions,
        );
        ui.separator();
        menu_item(
            ui,
            TextId::MENU_COMMAND_PALETTE,
            Some(chord("K")),
            Action::OpenPalette,
            actions,
        );
    });
}

fn menu_item(
    ui: &mut egui::Ui,
    label: TextId,
    shortcut: Option<String>,
    action: Action,
    actions: &mut Vec<Action>,
) {
    let mut button = egui::Button::new(t(label));
    if let Some(shortcut) = shortcut {
        button = button.shortcut_text(shortcut);
    }
    if ui.add(button).clicked() {
        actions.push(action);
        ui.close();
    }
}

fn show_tools_menu(ui: &mut egui::Ui, domains: &[DomainRegistration], actions: &mut Vec<Action>) {
    ui.menu_button(t(TextId::MENU_TOOLS), |ui| {
        for domain in domains {
            if domain.screens.is_empty() {
                continue;
            }
            let name = domain_title(domain.domain)
                .map_or_else(|| domain.domain.to_owned(), |id| t(id).to_owned());
            ui.menu_button(name, |ui| {
                for screen in domain.screens {
                    if ui
                        .button(screen.title)
                        .on_hover_text(screen.about)
                        .clicked()
                    {
                        actions.push(Action::ShowScreen(screen.id.to_owned()));
                        ui.close();
                    }
                }
            });
        }
    });
}

fn show_help_menu(ui: &mut egui::Ui, actions: &mut Vec<Action>) {
    ui.menu_button(t(TextId::MENU_HELP), |ui| {
        if ui
            .add(egui::Button::new(t(TextId::MENU_SHORTCUTS)).shortcut_text("F1".to_owned()))
            .clicked()
        {
            actions.push(Action::ShowShortcuts);
            ui.close();
        }
        if ui.button(t(TextId::MENU_PRIVACY)).clicked() {
            actions.push(Action::ShowPrivacy);
            ui.close();
        }
        if ui.button(t(TextId::MENU_ABOUT)).clicked() {
            actions.push(Action::ShowAbout);
            ui.close();
        }
    });
}
