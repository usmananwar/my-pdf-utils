//! Home/start screen: brand, primary actions, recent files, and grouped tools.

use std::path::PathBuf;

use eframe::egui;
use mpdfu_runtime::DomainRegistration;

use crate::action::Action;
use crate::branding;
use crate::i18n::{TextId, domain_title, t};
use crate::theme::{self, FONT_TITLE};

use super::{file_name, parent_dir};

/// Draw the home screen.
pub fn show_home(
    ui: &mut egui::Ui,
    recent: &[PathBuf],
    domains: &[DomainRegistration],
    actions: &mut Vec<Action>,
) {
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.add_space(theme::SPACING.l);
        ui.horizontal(|ui| {
            branding::mark(ui, 56.0);
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t(TextId::HOME_TITLE))
                            .size(FONT_TITLE)
                            .strong(),
                    )
                    .selectable(false),
                );
                ui.label(egui::RichText::new(t(TextId::APP_SUBTITLE)).weak());
            });
        });
        ui.add_space(theme::SPACING.s);
        ui.label(t(TextId::HOME_BODY));
        ui.add_space(theme::SPACING.m);
        if ui.button(t(TextId::HOME_OPEN_FILE)).clicked() {
            actions.push(Action::OpenFilePicker);
        }
        ui.add_space(theme::SPACING.l);
        ui.separator();

        ui.heading(t(TextId::HOME_RECENT));
        if recent.is_empty() {
            ui.label(egui::RichText::new(t(TextId::HOME_NO_RECENT)).weak());
        } else {
            for path in recent {
                let response = ui
                    .horizontal(|ui| {
                        let label = format!("{}  ·  {}", file_name(path), parent_dir(path));
                        ui.link(label)
                    })
                    .inner;
                if response.clicked() {
                    actions.push(Action::OpenRecent(path.clone()));
                }
                response.on_hover_text(path.display().to_string());
            }
            if ui.button(t(TextId::HOME_CLEAR_RECENT)).clicked() {
                actions.push(Action::ClearRecent);
            }
        }
        ui.add_space(theme::SPACING.l);
        ui.separator();

        ui.heading(t(TextId::HOME_TOOLS));
        for domain in domains {
            if domain.screens.is_empty() {
                continue;
            }
            let name = domain_title(domain.domain)
                .map_or_else(|| domain.domain.to_owned(), |id| t(id).to_owned());
            ui.label(egui::RichText::new(name).strong().small());
            ui.horizontal_wrapped(|ui| {
                for screen in domain.screens {
                    if ui.button(screen.title).clicked() {
                        actions.push(Action::ShowScreen(screen.id.to_owned()));
                    }
                }
            });
            ui.add_space(theme::SPACING.s);
        }
        ui.add_space(theme::SPACING.m);
        ui.label(egui::RichText::new(t(TextId::HOME_DROP_HINT)).weak());
    });
}
