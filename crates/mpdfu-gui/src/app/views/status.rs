//! Status bar: offline badge, active view, document position, and jobs.

use eframe::egui;
use mpdfu_runtime::DomainRegistration;

use crate::branding::{self, ShellIcon};
use crate::i18n::{TextId, t, t_args};
use crate::locale::Locale;
use crate::model::jobs::JobManager;
use crate::model::workspace::{MainView, Workspace};
use crate::theme;

/// Draw the bottom status bar.
pub fn show_status_bar(
    ui: &mut egui::Ui,
    workspace: &Workspace,
    domains: &[DomainRegistration],
    jobs: &JobManager,
    locale: &Locale,
) {
    ui.horizontal(|ui| {
        branding::icon(
            ui,
            ShellIcon::Shield,
            14.0,
            theme::palette(ui.visuals().dark_mode).success.to_color32(),
        );
        ui.label(egui::RichText::new(t(TextId::STATUS_OFFLINE)).small())
            .on_hover_text(t(TextId::APP_OFFLINE_TOOLTIP));
        ui.separator();
        match workspace.view() {
            MainView::Home => {
                ui.label(egui::RichText::new(t(TextId::STATUS_READY)).small());
            }
            MainView::Screen(id) => {
                let name = domains
                    .iter()
                    .flat_map(|domain| domain.screens.iter())
                    .find(|spec| spec.id == id.as_str())
                    .map_or(id.as_str(), |spec| spec.title);
                ui.label(
                    egui::RichText::new(t_args(TextId::STATUS_SCREEN, &[("name", name)])).small(),
                );
            }
            MainView::Document(id) => {
                if let Some(tab) = workspace.tabs().get(*id) {
                    ui.label(
                        egui::RichText::new(t_args(
                            TextId::STATUS_DOCUMENT,
                            &[("name", &super::tabs::tab_title_text(tab.title()))],
                        ))
                        .small(),
                    );
                    ui.separator();
                    ui.label(
                        egui::RichText::new(t_args(
                            TextId::STATUS_PAGE,
                            &[
                                (
                                    "page",
                                    &locale.format_integer(u64::try_from(tab.page()).unwrap_or(0)),
                                ),
                                (
                                    "total",
                                    &locale.format_integer(
                                        u64::try_from(tab.page_count()).unwrap_or(0),
                                    ),
                                ),
                            ],
                        ))
                        .small(),
                    );
                    ui.label(
                        egui::RichText::new(t_args(
                            TextId::STATUS_ZOOM,
                            &[(
                                "percent",
                                &locale.format_number(f64::from(tab.zoom_percent()), 1),
                            )],
                        ))
                        .small(),
                    );
                } else {
                    ui.label(egui::RichText::new(t(TextId::STATUS_NO_DOCUMENT)).small());
                }
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let active = jobs.active_count();
            if active > 0 {
                ui.spinner();
                ui.label(
                    egui::RichText::new(t_args(
                        TextId::STATUS_JOBS,
                        &[("count", &active.to_string())],
                    ))
                    .small(),
                );
            } else {
                ui.label(egui::RichText::new(t(TextId::JOBS_NONE)).small().weak());
            }
        });
    });
}
