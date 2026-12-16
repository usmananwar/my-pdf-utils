//! Side navigation: the registered tools of every domain plus the background
//! job panel.

use eframe::egui;
use mpdfu_runtime::DomainRegistration;

use crate::action::Action;
use crate::branding;
use crate::i18n::{TextId, domain_title, t, t_args};
use crate::model::jobs::{JobManager, JobProgress, JobStatus};
use crate::model::workspace::MainView;
use crate::theme::{self, Palette};

/// Draw the navigation panel.
pub fn show_navigation(
    ui: &mut egui::Ui,
    view: &MainView,
    domains: &[DomainRegistration],
    jobs: &JobManager,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    ui.add_space(theme::SPACING.s);
    ui.horizontal(|ui| {
        branding::mark(ui, 24.0);
        ui.label(egui::RichText::new(t(TextId::APP_TITLE)).strong());
    });
    ui.add_space(theme::SPACING.s);
    if ui
        .selectable_label(matches!(view, MainView::Home), t(TextId::NAV_HOME))
        .clicked()
    {
        actions.push(Action::ShowHome);
    }
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("navigation_tools")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(egui::RichText::new(t(TextId::NAV_TITLE)).small().strong());
            for domain in domains {
                if domain.screens.is_empty() {
                    continue;
                }
                let name = domain_title(domain.domain)
                    .map_or_else(|| domain.domain.to_owned(), |id| t(id).to_owned());
                ui.add_space(theme::SPACING.xs);
                ui.label(egui::RichText::new(name).small().weak());
                for screen in domain.screens {
                    let active = matches!(view, MainView::Screen(id) if id == screen.id);
                    let response = ui.selectable_label(active, screen.title);
                    if response.on_hover_text(screen.about).clicked() {
                        actions.push(Action::ShowScreen(screen.id.to_owned()));
                    }
                }
            }
        });
    ui.separator();
    show_jobs_panel(ui, jobs, palette, actions);
}

fn show_jobs_panel(
    ui: &mut egui::Ui,
    jobs: &JobManager,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    ui.label(egui::RichText::new(t(TextId::JOBS_TITLE)).small().strong());
    let mut has_finished = false;
    if jobs.jobs().count() == 0 {
        ui.label(egui::RichText::new(t(TextId::JOBS_NONE)).weak().small());
    }
    egui::ScrollArea::vertical()
        .id_salt("jobs_scroll")
        .max_height(180.0)
        .show(ui, |ui| {
            for job in jobs.jobs() {
                ui.label(egui::RichText::new(job.label()).small());
                match job.status() {
                    JobStatus::Running | JobStatus::Cancelling => {
                        match job.progress() {
                            JobProgress::Determinate { done, total } => {
                                let fraction = job.progress().fraction().unwrap_or(0.0);
                                ui.add(egui::ProgressBar::new(fraction).text(t_args(
                                    TextId::JOBS_PROGRESS,
                                    &[("done", &done.to_string()), ("total", &total.to_string())],
                                )));
                            }
                            JobProgress::Indeterminate => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        egui::RichText::new(t(TextId::JOBS_INDETERMINATE)).small(),
                                    );
                                });
                            }
                        }
                        if job.status() == JobStatus::Cancelling {
                            ui.label(egui::RichText::new(t(TextId::JOBS_CANCELLING)).small());
                        } else {
                            let cancel = ui.button(t(TextId::JOBS_CANCEL));
                            cancel.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    true,
                                    t_args(TextId::A11Y_CANCEL_JOB, &[("name", job.label())]),
                                )
                            });
                            if cancel
                                .on_hover_text(t_args(
                                    TextId::A11Y_CANCEL_JOB,
                                    &[("name", job.label())],
                                ))
                                .clicked()
                            {
                                actions.push(Action::CancelJob(job.id()));
                            }
                        }
                    }
                    JobStatus::Cancelled => {
                        has_finished = true;
                        ui.label(
                            egui::RichText::new(format!("× {}", t(TextId::JOBS_CANCELLED)))
                                .small()
                                .weak(),
                        );
                    }
                    JobStatus::Succeeded => {
                        has_finished = true;
                        ui.label(
                            egui::RichText::new(format!("✓ {}", t(TextId::JOBS_DONE)))
                                .small()
                                .color(palette.success.to_color32()),
                        );
                    }
                    JobStatus::Failed => {
                        has_finished = true;
                        let detail = job.message().unwrap_or_default();
                        ui.label(
                            egui::RichText::new(t_args(
                                TextId::JOBS_FAILED_DETAIL,
                                &[("detail", detail)],
                            ))
                            .small()
                            .color(ui.visuals().error_fg_color),
                        );
                    }
                }
                ui.separator();
            }
        });
    if has_finished && ui.button(t(TextId::JOBS_CLEAR_FINISHED)).clicked() {
        actions.push(Action::ClearFinishedJobs);
    }
    if ui.button(t(TextId::JOBS_DEMO)).clicked() {
        actions.push(Action::DemoJob);
    }
}
