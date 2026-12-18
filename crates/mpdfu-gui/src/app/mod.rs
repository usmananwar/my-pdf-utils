//! The shell application: layout, state wiring, and action dispatch.
//!
//! [`Shell`] is the whole GUI as one plain struct - toolkit models
//! ([`crate::model`]) plus egui state - and [`ShellApp`] is the thin
//! [`eframe::App`] adapter. Keeping the shell out of the eframe trait means it
//! can be driven headlessly in tests with `egui::Context::run`.
//!
//! One frame runs in a fixed order: apply the theme, poll background jobs,
//! collect dropped files, resolve shortcuts, draw every surface, render
//! overlays (palette, picker, modals), then dispatch the queued actions.

#[cfg(test)]
mod a11y_tests;

pub mod dialogs;
pub mod file_picker;
pub mod palette;
pub mod shortcuts;
pub mod views;

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use mpdfu_runtime::MpdfuError;
use mpdfu_runtime::config::AppDirs;

use crate::action::Action;
use crate::i18n::{TextId, t, t_args};
use crate::locale::Locale;
use crate::model::errors::ErrorReport;
use crate::model::files::{expand_file_lists, plan_open};
use crate::model::jobs::{JobId, JobManager, JobStatus};
use crate::model::recent::RecentFilesStore;
use crate::model::settings::SettingsStore;
use crate::model::tabs::{CloseOutcome, TabId};
use crate::model::workspace::{MainView, Workspace};
use crate::screens::{
    DocumentSummary, ScreenContext, ScreenHost, ScreenRegistry, default_registry,
};
use crate::theme;

use dialogs::{Modal, ModalId, ModalOutcome, ModalStack};
use file_picker::{FilePicker, PickerOutcome, show_file_picker};
use palette::{PaletteState, all_commands, show_palette};
use shortcuts::ShortcutAction;
use views::tabs::DocumentCommand;

/// The GUI shell as a toolkit-independent struct plus egui state.
#[derive(Debug)]
pub struct Shell {
    workspace: Workspace,
    registry: ScreenRegistry,
    host: ScreenHost,
    recent: RecentFilesStore,
    settings: SettingsStore,
    jobs: JobManager,
    modals: ModalStack,
    palette: PaletteState,
    picker: Option<FilePicker>,
    actions: Vec<Action>,
    locale: Locale,
    system_dark: Option<bool>,
    applied_theme: Option<bool>,
    reported_failures: Vec<JobId>,
    last_modal: Option<ModalId>,
    allow_close: bool,
}

impl Shell {
    /// Build a shell using `dirs` for settings and recent files.
    ///
    /// Shows the first-run welcome when it was never dismissed.
    #[must_use]
    pub fn new(dirs: &AppDirs) -> Self {
        let mut shell = Self {
            workspace: Workspace::new(),
            registry: default_registry(),
            host: ScreenHost::new(),
            recent: RecentFilesStore::load(dirs.config_dir()),
            settings: SettingsStore::load(dirs.config_dir()),
            jobs: JobManager::new(),
            modals: ModalStack::new(),
            palette: PaletteState::new(),
            picker: None,
            actions: Vec::new(),
            locale: Locale::from_os(),
            system_dark: None,
            applied_theme: None,
            reported_failures: Vec::new(),
            last_modal: None,
            allow_close: false,
        };
        if !shell.settings.settings().welcome_dismissed {
            let id = shell.modals.next_id();
            shell.modals.push(Modal::welcome(id));
        }
        shell
    }

    /// Build a shell from the process environment.
    #[must_use]
    pub fn production() -> Self {
        Self::new(&AppDirs::from_env())
    }

    /// Workspace state (tabs and main view).
    #[must_use]
    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// Background job manager.
    #[must_use]
    pub fn jobs(&self) -> &JobManager {
        &self.jobs
    }

    /// Open files as if they were requested by the command line or a drop.
    pub fn open_files(&mut self, paths: &[PathBuf]) {
        self.open_paths(paths);
    }

    /// Draw and process one frame. Call once per eframe update.
    pub fn update_ui(&mut self, ctx: &egui::Context) {
        self.ensure_theme(ctx);
        self.poll_jobs();
        self.collect_dropped_files(ctx);
        self.handle_shortcuts(ctx);

        self.render_menu(ctx);
        self.render_tab_strip(ctx);
        self.render_navigation(ctx);
        self.render_status_bar(ctx);
        self.render_central(ctx);

        self.render_palette(ctx);
        self.render_picker(ctx);
        self.render_modals(ctx);
        Self::render_drop_overlay(ctx);

        self.dispatch_pending(ctx);
        self.handle_close_request(ctx);
    }

    fn ensure_theme(&mut self, ctx: &egui::Context) {
        if let Some(theme) = ctx.system_theme() {
            self.system_dark = Some(theme == egui::Theme::Dark);
        }
        let dark = self
            .settings
            .settings()
            .theme
            .is_dark(self.system_dark.unwrap_or(true));
        if self.applied_theme != Some(dark) {
            theme::apply(ctx, dark);
            self.applied_theme = Some(dark);
        }
    }

    fn palette_tokens(&self) -> &'static theme::Palette {
        theme::palette(self.applied_theme.unwrap_or(true))
    }

    fn poll_jobs(&mut self) {
        let _ = self.jobs.poll();
        let failures: Vec<(JobId, String)> = self
            .jobs
            .jobs()
            .filter(|job| job.status() == JobStatus::Failed)
            .filter(|job| !self.reported_failures.contains(&job.id()))
            .filter_map(|job| job.message().map(|message| (job.id(), message.to_owned())))
            .collect();
        for (id, detail) in failures {
            self.reported_failures.push(id);
            let error = MpdfuError::internal(detail);
            let report = ErrorReport::from_error(&error, t(TextId::JOBS_TITLE));
            let modal_id = self.modals.next_id();
            self.modals.push(Modal::error(modal_id, report));
        }
    }

    fn collect_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        // Minimal additive hook: when the Batch screen is active, dropped
        // files become queue items instead of opened tabs. Every other view
        // keeps the original drop behaviour.
        let batch_active = matches!(
            self.workspace.view(),
            MainView::Screen(id) if id == "batch"
        );
        self.actions.push(if batch_active {
            Action::BatchAddInputs(dropped)
        } else {
            Action::OpenFiles(dropped)
        });
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|input| input.events.clone());
        let modal_blocked = self.modals.is_open() || self.picker.is_some();
        for event in events {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            if key == egui::Key::Escape {
                self.handle_escape();
                continue;
            }
            if modal_blocked || self.palette.is_open() {
                continue;
            }
            if let Some(shortcut) = shortcuts::resolve(key, modifiers) {
                self.on_shortcut(shortcut);
            }
        }
    }

    fn on_shortcut(&mut self, shortcut: ShortcutAction) {
        match shortcut {
            ShortcutAction::OpenFile => self.actions.push(Action::OpenFilePicker),
            ShortcutAction::CommandPalette => self.actions.push(Action::OpenPalette),
            ShortcutAction::CloseTab => self.actions.push(Action::CloseActiveTab),
            ShortcutAction::CloseOthers => self.actions.push(Action::CloseOtherTabs),
            ShortcutAction::NextTab => self.actions.push(Action::NextTab),
            ShortcutAction::PrevTab => self.actions.push(Action::PrevTab),
            ShortcutAction::MoveTabLeft => self.actions.push(Action::MoveActiveTabLeft),
            ShortcutAction::MoveTabRight => self.actions.push(Action::MoveActiveTabRight),
            ShortcutAction::Home => self.actions.push(Action::ShowHome),
            ShortcutAction::ToggleTheme => self.actions.push(Action::ToggleTheme),
            ShortcutAction::About => self.actions.push(Action::ShowAbout),
            ShortcutAction::Help => self.actions.push(Action::ShowShortcuts),
            ShortcutAction::Escape => self.handle_escape(),
        }
    }

    fn handle_escape(&mut self) {
        if self.picker.is_some() {
            self.picker = None;
            return;
        }
        if self.palette.is_open() {
            self.palette.close();
            return;
        }
        if self.modals.is_open() {
            if let Some(outcome) = self.modals.escape_outcome() {
                self.modals.pop();
                self.apply_outcome(outcome);
            }
        }
    }

    fn render_menu(&mut self, ctx: &egui::Context) {
        let recent = self.recent.entries();
        let actions = &mut self.actions;
        egui::TopBottomPanel::top("shell_menu").show(ctx, |ui| {
            views::menu::show_menu_bar(ui, recent, crate::DOMAINS, actions);
        });
    }

    fn render_tab_strip(&mut self, ctx: &egui::Context) {
        if self.workspace.tabs().is_empty() {
            return;
        }
        let tabs = self.workspace.tabs();
        let actions = &mut self.actions;
        egui::TopBottomPanel::top("shell_tabs").show(ctx, |ui| {
            views::tabs::show_tab_strip(ui, tabs, actions);
        });
    }

    fn render_navigation(&mut self, ctx: &egui::Context) {
        let view = self.workspace.view();
        let jobs = &self.jobs;
        let palette = self.palette_tokens();
        let actions = &mut self.actions;
        egui::SidePanel::left("shell_navigation")
            .resizable(true)
            .default_width(theme::SPACING.nav_width)
            .width_range(160.0..=320.0)
            .show(ctx, |ui| {
                views::navigation::show_navigation(
                    ui,
                    view,
                    crate::DOMAINS,
                    jobs,
                    palette,
                    actions,
                );
            });
    }

    fn render_status_bar(&mut self, ctx: &egui::Context) {
        let workspace = &self.workspace;
        let jobs = &self.jobs;
        let locale = &self.locale;
        egui::TopBottomPanel::bottom("shell_status").show(ctx, |ui| {
            views::status::show_status_bar(ui, workspace, crate::DOMAINS, jobs, locale);
        });
    }

    fn render_central(&mut self, ctx: &egui::Context) {
        let view = self.workspace.view().clone();
        let locale = &self.locale;
        let recent = self.recent.entries();
        let registry = &self.registry;
        let host = &mut self.host;
        let workspace = &mut self.workspace;
        let actions = &mut self.actions;
        let saved_session = self.settings.settings().reader_session.clone();
        let mut session_update: Option<String> = None;
        egui::CentralPanel::default().show(ctx, |ui| match view {
            MainView::Home => {
                views::home::show_home(ui, recent, crate::DOMAINS, actions);
            }
            MainView::Screen(id) => {
                if let Some(screen) = host.screen_mut(registry, &id) {
                    if let Some(saved) = saved_session.as_deref() {
                        screen.restore_session(saved);
                    }
                    let active_document =
                        workspace.tabs().active_tab().map(DocumentSummary::from_tab);
                    let mut screen_ctx = ScreenContext {
                        locale,
                        active_document,
                        actions,
                    };
                    screen.render(ui, &mut screen_ctx);
                    session_update = screen.take_session_update();
                } else {
                    ui.label(t(TextId::SCREEN_NOT_IMPLEMENTED));
                }
            }
            MainView::Document(id) => {
                let mut commands = Vec::new();
                if let Some(tab) = workspace.tabs().get(id) {
                    views::tabs::show_document(ui, tab, locale, &mut commands);
                } else {
                    ui.label(t(TextId::DOC_NO_SELECTION));
                }
                for command in commands {
                    match command {
                        DocumentCommand::SetPage(page) => {
                            workspace.tabs_mut().set_page(id, page);
                        }
                        DocumentCommand::SetZoom(zoom) => {
                            workspace.tabs_mut().set_zoom(id, zoom);
                        }
                        DocumentCommand::SetMode(mode) => {
                            workspace.tabs_mut().set_mode(id, mode);
                        }
                    }
                }
            }
        });
        if let Some(json) = session_update {
            self.settings.settings_mut().reader_session = Some(json);
            if let Err(error) = self.settings.save() {
                self.push_error(&error, t(TextId::OPERATION_SAVE_SETTINGS));
            }
        }
    }

    fn render_palette(&mut self, ctx: &egui::Context) {
        if !self.palette.is_open() {
            return;
        }
        let commands = all_commands(crate::DOMAINS);
        if let Some(action) = show_palette(ctx, &mut self.palette, &commands) {
            self.actions.push(action);
        }
    }

    fn render_picker(&mut self, ctx: &egui::Context) {
        let outcome = match self.picker.as_mut() {
            Some(picker) => show_file_picker(ctx, picker, &self.locale),
            None => return,
        };
        match outcome {
            Some(PickerOutcome::Open(path)) => {
                let dir = self
                    .picker
                    .as_ref()
                    .map(|picker| picker.dir().to_path_buf());
                self.picker = None;
                if let Some(dir) = dir {
                    if let Err(error) = self.settings.set_last_directory(dir) {
                        self.push_error(&error, t(TextId::OPERATION_SAVE_SETTINGS));
                    }
                }
                self.open_paths(&[path]);
            }
            Some(PickerOutcome::Cancel) => self.picker = None,
            None => {}
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.modals.top().cloned() else {
            self.last_modal = None;
            return;
        };
        if self.last_modal != Some(modal.id()) {
            self.last_modal = Some(modal.id());
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
        }
        let palette = self.palette_tokens();
        if let Some(outcome) = dialogs::show_modal(ctx, &modal, palette) {
            self.modals.pop();
            self.apply_outcome(outcome);
        }
    }

    fn render_drop_overlay(ctx: &egui::Context) {
        let hovering = ctx.input(|input| !input.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }
        egui::Area::new(egui::Id::new("shell_drop_overlay"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(egui::RichText::new(t(TextId::FILES_DROP_TO_OPEN)).strong());
                });
            });
    }

    fn dispatch_pending(&mut self, ctx: &egui::Context) {
        let mut rounds = 0_u32;
        while !self.actions.is_empty() && rounds < 32 {
            rounds = rounds.saturating_add(1);
            let pending = std::mem::take(&mut self.actions);
            for action in pending {
                self.dispatch(ctx, action);
            }
        }
        if rounds > 0 {
            ctx.request_repaint();
        }
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.allow_close
            || !self.workspace.tabs().has_modified()
            || !ctx.input(|input| input.viewport().close_requested())
        {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.request_quit(ctx);
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let modified = self
            .workspace
            .tabs()
            .tabs()
            .iter()
            .filter(|tab| tab.modified())
            .count();
        if modified > 0 {
            let id = self.modals.next_id();
            self.modals.push(Modal::quit(id, modified));
        } else {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn push_error(&mut self, error: &MpdfuError, operation: impl Into<String>) {
        let report = ErrorReport::from_error(error, operation);
        let id = self.modals.next_id();
        self.modals.push(Modal::error(id, report));
    }

    fn push_info(&mut self, title: TextId, text: String) {
        let id = self.modals.next_id();
        self.modals.push(Modal::info(id, title, text));
    }

    fn open_paths(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        // Opening a file normally switches to the document view. The reader
        // screen is a workspace over tabs, so stay on it when it is active.
        let reader_active = matches!(
            self.workspace.view(),
            MainView::Screen(id) if id == "reader"
        );
        let (expanded, list_errors) = expand_file_lists(paths);
        let had_list_errors = !list_errors.is_empty();
        for error in list_errors {
            self.push_error(&error.error, t(TextId::OPERATION_OPEN_FILES));
        }
        if expanded.is_empty() {
            if !had_list_errors {
                self.push_info(TextId::FILES_LIST_EMPTY, String::new());
            }
            return;
        }
        let tabs = self.workspace.tabs();
        let plan = plan_open(
            &expanded,
            |path| tabs.opened_paths().any(|open| open == path),
            std::path::Path::is_file,
        );
        for path in &plan.already_open {
            let id = self.workspace.tabs_mut().open_path(path).tab();
            let _ = self.workspace.show_document(id);
        }
        for path in &plan.open {
            self.workspace.open_path(path.clone());
            if let Err(error) = self.recent.record(path.clone()) {
                self.push_error(&error, t(TextId::OPERATION_SAVE_RECENT));
            }
        }
        if !plan.unsupported.is_empty() || !plan.missing.is_empty() {
            let mut lines = Vec::new();
            for path in &plan.unsupported {
                lines.push(t_args(
                    TextId::FILES_SKIPPED_UNSUPPORTED,
                    &[("name", &path.display().to_string())],
                ));
            }
            for path in &plan.missing {
                lines.push(t_args(
                    TextId::FILES_SKIPPED_MISSING,
                    &[("name", &path.display().to_string())],
                ));
            }
            self.push_info(TextId::FILES_SKIPPED_TITLE, lines.join("\n"));
        }
        if reader_active {
            self.workspace.show_screen("reader");
        }
    }

    fn close_tab(&mut self, id: TabId) {
        match self.workspace.close_tab(id) {
            CloseOutcome::Closed { .. } | CloseOutcome::NotFound => {}
            CloseOutcome::NeedsConfirmation { id, title } => {
                let title = views::tabs::tab_title_text(&title);
                let modal_id = self.modals.next_id();
                self.modals.push(Modal::unsaved_close(modal_id, id, title));
            }
        }
    }

    fn close_others(&mut self, keep: TabId) {
        let plan = self.workspace.tabs().close_others(keep);
        if plan.is_empty() {
            return;
        }
        if plan.needs_confirmation.is_empty() {
            for id in plan.closable {
                self.workspace.force_close_tab(id);
            }
            let _ = self.workspace.show_document(keep);
        } else {
            let total = plan.closable.len() + plan.needs_confirmation.len();
            let modal_id = self.modals.next_id();
            self.modals.push(Modal::close_others(modal_id, keep, total));
        }
    }

    fn start_demo_job(&mut self) {
        let label = t(TextId::JOBS_DEMO).to_owned();
        self.jobs.spawn(label, |ctx| {
            const STEPS: u32 = 100;
            for step in 1..=STEPS {
                if ctx.is_cancelled() {
                    ctx.cancelled();
                    return;
                }
                ctx.progress(step, STEPS);
                std::thread::sleep(Duration::from_millis(30));
            }
            if ctx.is_cancelled() {
                ctx.cancelled();
            } else {
                ctx.succeed();
            }
        });
    }

    fn apply_outcome(&mut self, outcome: ModalOutcome) {
        match outcome {
            ModalOutcome::Dismiss | ModalOutcome::Acknowledge => {}
            ModalOutcome::DiscardTab(id) => {
                self.workspace.force_close_tab(id);
            }
            ModalOutcome::CloseOthersConfirmed(keep) => {
                self.workspace.force_close_others(keep);
            }
            ModalOutcome::ClearRecentConfirmed => {
                if let Err(error) = self.recent.clear() {
                    self.push_error(&error, t(TextId::OPERATION_SAVE_RECENT));
                }
            }
            ModalOutcome::DismissWelcome => {
                if let Err(error) = self.settings.dismiss_welcome() {
                    self.push_error(&error, t(TextId::OPERATION_SAVE_SETTINGS));
                }
            }
            ModalOutcome::QuitConfirmed => {
                self.allow_close = true;
                self.actions.push(Action::Quit);
            }
        }
    }

    fn dispatch(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::OpenFilePicker
            | Action::OpenFiles(_)
            | Action::OpenRecent(_)
            | Action::ClearRecent
            | Action::Quit => self.dispatch_files(ctx, action),
            Action::ActivateTab(_)
            | Action::CloseTab(_)
            | Action::CloseActiveTab
            | Action::CloseOthers(_)
            | Action::CloseOtherTabs
            | Action::MoveTabLeft(_)
            | Action::MoveTabRight(_)
            | Action::MoveActiveTabLeft
            | Action::MoveActiveTabRight
            | Action::NextTab
            | Action::PrevTab => self.dispatch_tabs(&action),
            other => self.dispatch_shell(other),
        }
    }

    fn dispatch_files(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::OpenFilePicker => self.open_picker(),
            Action::OpenFiles(paths) => self.open_paths(&paths),
            Action::OpenRecent(path) => self.open_paths(std::slice::from_ref(&path)),
            Action::ClearRecent => {
                if !self.recent.is_empty() {
                    let id = self.modals.next_id();
                    self.modals
                        .push(Modal::clear_recent(id, self.recent.entries().len()));
                }
            }
            Action::Quit => self.request_quit(ctx),
            _ => {}
        }
    }

    fn dispatch_tabs(&mut self, action: &Action) {
        match action {
            Action::ActivateTab(id) => {
                let _ = self.workspace.show_document(*id);
            }
            Action::CloseTab(id) => self.close_tab(*id),
            Action::CloseActiveTab => {
                if let Some(id) = self.workspace.tabs().active() {
                    self.close_tab(id);
                }
            }
            Action::CloseOthers(id) => self.close_others(*id),
            Action::CloseOtherTabs => {
                if let Some(id) = self.workspace.tabs().active() {
                    self.close_others(id);
                }
            }
            Action::MoveTabLeft(id) => {
                self.workspace.tabs_mut().move_left(*id);
            }
            Action::MoveTabRight(id) => {
                self.workspace.tabs_mut().move_right(*id);
            }
            Action::MoveActiveTabLeft => {
                if let Some(id) = self.workspace.tabs().active() {
                    self.workspace.tabs_mut().move_left(id);
                }
            }
            Action::MoveActiveTabRight => {
                if let Some(id) = self.workspace.tabs().active() {
                    self.workspace.tabs_mut().move_right(id);
                }
            }
            Action::NextTab => {
                if let Some(id) = self.workspace.tabs_mut().next_tab() {
                    let _ = self.workspace.show_document(id);
                }
            }
            Action::PrevTab => {
                if let Some(id) = self.workspace.tabs_mut().prev_tab() {
                    let _ = self.workspace.show_document(id);
                }
            }
            _ => {}
        }
    }

    fn dispatch_shell(&mut self, action: Action) {
        match action {
            Action::ShowHome => self.workspace.show_home(),
            Action::ShowScreen(id) => self.workspace.show_screen(id),
            Action::ShowAbout => {
                let version = env!("CARGO_PKG_VERSION").to_owned();
                let build = format!(
                    "{} Â· {}-{}",
                    env!("CARGO_PKG_NAME"),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                );
                let id = self.modals.next_id();
                self.modals.push(Modal::about(id, version, build));
            }
            Action::ShowPrivacy => {
                let config_dir = self.settings.dir().display().to_string();
                let id = self.modals.next_id();
                self.modals.push(Modal::privacy(id, config_dir));
            }
            Action::ShowShortcuts => {
                let id = self.modals.next_id();
                self.modals.push(Modal::shortcuts(id));
            }
            Action::ShowWelcome => {
                let id = self.modals.next_id();
                self.modals.push(Modal::welcome(id));
            }
            Action::DismissWelcome => {
                if let Err(error) = self.settings.dismiss_welcome() {
                    self.push_error(&error, t(TextId::OPERATION_SAVE_SETTINGS));
                }
            }
            Action::OpenPalette => self.palette.open(),
            Action::ToggleTheme => {
                let dark = self.applied_theme.unwrap_or(true);
                let next = self.settings.settings().theme.toggled(dark);
                if let Err(error) = self.settings.set_theme(next) {
                    self.push_error(&error, t(TextId::OPERATION_SAVE_SETTINGS));
                }
                self.applied_theme = None;
            }
            Action::DemoJob => self.start_demo_job(),
            Action::BatchAddInputs(paths) => {
                if let Some(screen) = self.host.screen_mut(&self.registry, "batch") {
                    screen.accept_dropped_files(&paths);
                }
            }
            Action::CancelJob(id) => {
                let _ = self.jobs.request_cancel(id);
            }
            Action::ClearFinishedJobs => {
                self.jobs.clear_finished();
                self.reported_failures.clear();
            }
            Action::OpenExternalUrl(url) => self.open_external(&url),
            Action::UpdateTabView {
                id,
                page,
                zoom_percent,
            } => {
                if let Some(page) = page {
                    self.workspace.tabs_mut().set_page(id, page);
                }
                if let Some(percent) = zoom_percent {
                    self.workspace
                        .tabs_mut()
                        .set_zoom(id, f32::from(percent) / 100.0);
                }
            }
            _ => {}
        }
    }

    /// Hand a validated address to the OS browser; the product itself never
    /// fetches it.
    fn open_external(&mut self, url: &str) {
        let platform = mpdfu_reader::Platform::current();
        let outcome = mpdfu_reader::platform::open_external(platform, url)
            .and_then(|command| command.spawn().map(|_| ()));
        if let Err(error) = outcome {
            self.push_error(&error, t(TextId::READER_LINK_OPEN));
        }
    }

    fn open_picker(&mut self) {
        let start = self
            .settings
            .settings()
            .last_directory
            .clone()
            .filter(|dir| dir.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        self.picker = Some(FilePicker::open(start));
    }
}

/// eframe adapter around [`Shell`].
#[derive(Debug)]
pub struct ShellApp {
    shell: Shell,
}

impl ShellApp {
    /// Wrap a shell.
    #[must_use]
    pub fn new(shell: Shell) -> Self {
        Self { shell }
    }

    /// The wrapped shell (for integration code and tests).
    #[must_use]
    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    /// Mutable access to the wrapped shell.
    pub fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }
}

impl eframe::App for ShellApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.shell.update_ui(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::Shell;
    use crate::action::Action;
    use crate::i18n::{TextId, t};
    use crate::model::jobs::{Job, JobStatus};
    use crate::model::tabs::{DocumentState, DocumentTab};
    use crate::model::workspace::MainView;
    use eframe::egui;
    use mpdfu_runtime::MpdfuError;
    use mpdfu_runtime::config::AppDirs;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn headless_shell(dir: &Path) -> Shell {
        let dirs = AppDirs::new(dir, dir, dir);
        let mut shell = Shell::new(&dirs);
        shell.settings.settings_mut().welcome_dismissed = true;
        shell.modals.clear();
        shell
    }

    fn raw(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        }
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn frame(ctx: &egui::Context, shell: &mut Shell, events: Vec<egui::Event>) -> egui::FullOutput {
        ctx.run(raw(events), |ctx| shell.update_ui(ctx))
    }

    fn wait_for(shell: &mut Shell, budget: Duration, predicate: impl Fn(&Shell) -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < budget {
            let _ = shell.jobs.poll();
            if predicate(shell) {
                return true;
            }
            std::thread::yield_now();
        }
        false
    }

    #[test]
    fn shortcut_opens_palette_headlessly() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        let ctx = egui::Context::default();
        let _ = frame(
            &ctx,
            &mut shell,
            vec![key(egui::Key::K, egui::Modifiers::COMMAND)],
        );
        assert!(shell.palette.is_open(), "Ctrl/Cmd+K must open the palette");

        let _ = frame(
            &ctx,
            &mut shell,
            vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(!shell.palette.is_open(), "Escape must close the palette");
        Ok(())
    }

    #[test]
    fn dropped_files_open_tabs_in_order() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("z.pdf");
        let second = dir.path().join("a.pdf");
        std::fs::write(&first, b"%PDF-1.4")?;
        std::fs::write(&second, b"%PDF-1.4")?;
        let mut shell = headless_shell(dir.path());
        let ctx = egui::Context::default();
        let dropped = vec![
            egui::DroppedFile {
                path: Some(first.clone()),
                ..Default::default()
            },
            egui::DroppedFile {
                path: Some(second.clone()),
                ..Default::default()
            },
        ];
        let mut input = raw(Vec::new());
        input.dropped_files = dropped;
        let _ = ctx.run(input, |ctx| shell.update_ui(ctx));

        let names: Vec<String> = shell
            .workspace
            .tabs()
            .tabs()
            .iter()
            .map(|tab| tab.title().file_name().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(names, vec!["z.pdf", "a.pdf"], "drop order is preserved");
        assert_eq!(shell.recent.entries().len(), 2);
        Ok(())
    }

    #[test]
    fn opening_unsupported_files_reports_a_summary()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let good = dir.path().join("good.pdf");
        let bad = dir.path().join("bad.txt");
        std::fs::write(&good, b"%PDF-1.4")?;
        std::fs::write(&bad, b"text")?;
        let mut shell = headless_shell(dir.path());
        shell.open_files(&[good, bad]);
        assert_eq!(shell.workspace.tabs().len(), 1);
        assert!(shell.modals.is_open(), "skipped files must be reported");
        Ok(())
    }

    #[test]
    fn reopening_a_file_focuses_its_tab() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4")?;
        let mut shell = headless_shell(dir.path());
        shell.open_files(&[path.clone()]);
        shell.open_files(&[path]);
        assert_eq!(shell.workspace.tabs().len(), 1);
        Ok(())
    }

    #[test]
    fn unsaved_close_needs_confirmation_then_discards()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4")?;
        let mut shell = headless_shell(dir.path());
        shell.open_files(&[path]);
        let id = shell.workspace.tabs().active();
        assert!(id.is_some());
        let Some(id) = id else { return Ok(()) };
        shell.workspace.tabs_mut().set_modified(id, true);
        shell.close_tab(id);
        assert_eq!(shell.workspace.tabs().len(), 1);
        assert!(shell.modals.is_open());

        let outcome = shell.modals.escape_outcome();
        assert!(
            matches!(outcome, Some(super::dialogs::ModalOutcome::Dismiss)),
            "Escape cancels the close"
        );
        shell.modals.pop();
        assert_eq!(shell.workspace.tabs().len(), 1);

        shell.close_tab(id);
        shell.modals.pop();
        shell.apply_outcome(super::dialogs::ModalOutcome::DiscardTab(id));
        assert_eq!(shell.workspace.tabs().len(), 0);
        Ok(())
    }

    #[test]
    fn close_others_confirmation_keeps_one_tab()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        for name in ["a.pdf", "b.pdf", "c.pdf"] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"%PDF-1.4")?;
            shell.open_files(&[path]);
        }
        let keep = shell.workspace.tabs().active();
        assert!(keep.is_some());
        let Some(keep) = keep else { return Ok(()) };
        let modified = shell.workspace.tabs().tabs()[0].id();
        shell.workspace.tabs_mut().set_modified(modified, true);
        shell.close_others(keep);
        assert!(shell.modals.is_open());
        shell.modals.pop();
        shell.apply_outcome(super::dialogs::ModalOutcome::CloseOthersConfirmed(keep));
        assert_eq!(shell.workspace.tabs().len(), 1);
        assert_eq!(shell.workspace.tabs().active(), Some(keep));
        Ok(())
    }

    #[test]
    fn recent_clear_requires_confirmation() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4")?;
        let mut shell = headless_shell(dir.path());
        shell.open_files(&[path]);
        assert_eq!(shell.recent.entries().len(), 1);
        shell.dispatch(&egui::Context::default(), Action::ClearRecent);
        assert!(shell.modals.is_open());
        shell.modals.pop();
        shell.apply_outcome(super::dialogs::ModalOutcome::ClearRecentConfirmed);
        assert!(shell.recent.is_empty());
        assert!(crate::model::recent::RecentFilesStore::load(dir.path()).is_empty());
        Ok(())
    }

    #[test]
    fn theme_toggle_cycles_and_persists() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        let ctx = egui::Context::default();
        let _ = frame(&ctx, &mut shell, Vec::new());
        let first = shell.settings.settings().theme;
        let _ = frame(
            &ctx,
            &mut shell,
            vec![key(
                egui::Key::L,
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
            )],
        );
        let second = shell.settings.settings().theme;
        assert_ne!(first, second);
        let reloaded = crate::model::settings::SettingsStore::load(dir.path());
        assert_eq!(reloaded.settings().theme, second);
        Ok(())
    }

    #[test]
    fn welcome_is_shown_once_then_persisted() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let dirs = AppDirs::new(dir.path(), dir.path(), dir.path());
        let mut shell = Shell::new(&dirs);
        assert!(shell.modals.is_open(), "first run shows the welcome");
        shell.modals.pop();
        shell.apply_outcome(super::dialogs::ModalOutcome::DismissWelcome);

        let dirs = AppDirs::new(dir.path(), dir.path(), dir.path());
        let shell = Shell::new(&dirs);
        assert!(!shell.modals.is_open(), "dismissal is persisted");
        Ok(())
    }

    #[test]
    fn demo_job_reports_progress_and_cancels() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        shell.dispatch(&egui::Context::default(), Action::DemoJob);
        let saw_progress = wait_for(&mut shell, Duration::from_secs(1), |shell| {
            shell
                .jobs
                .jobs()
                .any(|job| job.progress().fraction().is_some())
        });
        assert!(saw_progress, "progress must appear within one second");

        let id = shell.jobs.jobs().next().map(Job::id);
        assert!(id.is_some());
        if let Some(id) = id {
            assert!(shell.jobs.request_cancel(id));
            let stopped = wait_for(&mut shell, Duration::from_secs(1), |shell| {
                shell
                    .jobs
                    .get(id)
                    .is_some_and(|job| job.status() == JobStatus::Cancelled)
            });
            assert!(stopped, "cancel must be acknowledged within one second");
            let latency = shell.jobs.get(id).and_then(Job::cancel_latency);
            assert!(latency.is_some_and(|latency| latency < Duration::from_secs(1)));
        }
        Ok(())
    }

    #[test]
    fn shell_renders_headlessly_at_100_150_200_percent()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4")?;
        shell.open_files(&[path]);
        if let Some(id) = shell.workspace.tabs().active() {
            shell.workspace.tabs_mut().set_page_count(id, 10);
        }
        let ctx = egui::Context::default();
        for scale in [1.0_f32, 1.5, 2.0] {
            ctx.set_pixels_per_point(scale);
            let output = frame(&ctx, &mut shell, Vec::new());
            assert!(
                !output.shapes.is_empty(),
                "the shell must paint something at {scale}x"
            );
        }
        Ok(())
    }

    #[test]
    fn keyboard_can_reach_menus_and_tabs() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        for name in ["a.pdf", "b.pdf"] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"%PDF-1.4")?;
            shell.open_files(&[path]);
        }
        let ctx = egui::Context::default();
        let _ = frame(&ctx, &mut shell, Vec::new());
        let first = shell.workspace.tabs().active();
        let _ = frame(
            &ctx,
            &mut shell,
            vec![key(egui::Key::Tab, egui::Modifiers::COMMAND)],
        );
        let second = shell.workspace.tabs().active();
        assert!(first.is_some() && second.is_some() && first != second);
        let _ = frame(
            &ctx,
            &mut shell,
            vec![key(egui::Key::Home, egui::Modifiers::ALT)],
        );
        assert_eq!(shell.workspace.view(), &MainView::Home);
        Ok(())
    }

    #[test]
    fn document_view_commands_update_per_tab_state()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"%PDF-1.4")?;
        shell.open_files(&[path]);
        let id = shell.workspace.tabs().active();
        assert!(id.is_some());
        if let Some(id) = id {
            shell.workspace.tabs_mut().set_page_count(id, 5);
            shell.workspace.tabs_mut().set_page(id, 3);
            shell.workspace.tabs_mut().set_zoom(id, 1.5);
            let tab = shell.workspace.tabs().get(id);
            assert!(tab.is_some());
            if let Some(tab) = tab {
                assert_eq!(tab.page(), 3);
                assert!((tab.zoom() - 1.5).abs() < f32::EPSILON);
                assert_eq!(tab.state(), DocumentState::Placeholder);
                assert_eq!(tab.mode(), crate::model::tabs::ViewMode::Read);
            }
            shell
                .workspace
                .tabs_mut()
                .set_mode(id, crate::model::tabs::ViewMode::Annotate);
            assert_eq!(
                shell.workspace.tabs().get(id).map(DocumentTab::mode),
                Some(crate::model::tabs::ViewMode::Annotate)
            );
        }
        Ok(())
    }

    #[test]
    fn screen_navigation_hosts_registered_screens()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        let id = shell.registry.ids().next().map(str::to_owned);
        assert!(id.is_some());
        if let Some(id) = id {
            shell.dispatch(&egui::Context::default(), Action::ShowScreen(id.clone()));
            assert_eq!(shell.workspace.view(), &MainView::Screen(id.clone()));
            let ctx = egui::Context::default();
            let _ = frame(&ctx, &mut shell, Vec::new());
            assert!(shell.host.created_count() >= 1);
        }
        Ok(())
    }

    #[test]
    fn error_action_shows_structured_dialog() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let mut shell = headless_shell(dir.path());
        let error = MpdfuError::input_unavailable("/docs/missing.pdf", "not found");
        shell.push_error(&error, t(TextId::OPERATION_OPEN_FILES));
        let top = shell.modals.top();
        assert!(top.is_some());
        if let Some(modal) = top {
            assert!(matches!(modal.body, super::dialogs::ModalBody::Error(_)));
        }
        Ok(())
    }
}
