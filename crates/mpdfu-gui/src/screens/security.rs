//! Security-domain screen: protection status, AES-256 encryption,
//! password changes, and permission management.
//!
//! The screen renders over [`SecurityForm`], turns it into a
//! [`mpdfu_security::SecurityRequest`], and runs the request on the shared
//! [`JobManager`] so document work never blocks the UI thread. The work
//! itself lives in `mpdfu-security`/`mpdfu-engine` and is shared with the
//! CLI, so equivalent options give equivalent documents. Every
//! user-visible string is a [`TextId`], password fields are masked, and
//! destructive actions need an explicit confirmation.

use std::sync::{Arc, Mutex};

use eframe::egui;
use mpdfu_engine::Permission;
use mpdfu_runtime::command::CommandOutcome;
use mpdfu_runtime::{MpdfuError, ScreenSpec};
use mpdfu_security::controller::ProtectionSummary;
use mpdfu_security::{SecurityAction, SecurityForm, SecurityProgressObserver};

use crate::i18n::{TextId, t, t_args};
use crate::model::errors::ErrorReport;
use crate::model::jobs::{JobContext, JobId, JobManager, JobProgress};
use crate::screens::{ScreenContext, ScreenRegistry, ScreenView};

/// Shared slot the worker fills with its result before finishing.
type SharedResult = Arc<Mutex<Option<mpdfu_runtime::Result<CommandOutcome>>>>;

/// Register every screen the security domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in mpdfu_security::SCREENS {
        registry.register(*spec, |spec| Box::new(SecurityScreen::new(spec)));
    }
}

fn action_label(action: SecurityAction) -> TextId {
    match action {
        SecurityAction::Inspect => TextId::SECURITY_INSPECT,
        SecurityAction::Encrypt => TextId::SECURITY_ENCRYPT,
        SecurityAction::Update => TextId::SECURITY_UPDATE,
        SecurityAction::Decrypt => TextId::SECURITY_DECRYPT,
    }
}

fn permission_label(permission: Permission) -> TextId {
    match permission {
        Permission::Print => TextId::SECURITY_PERM_PRINT,
        Permission::Modify => TextId::SECURITY_PERM_MODIFY,
        Permission::Copy => TextId::SECURITY_PERM_COPY,
        Permission::Annotate => TextId::SECURITY_PERM_ANNOTATE,
        Permission::FillForms => TextId::SECURITY_PERM_FILL_FORMS,
        Permission::Accessibility => TextId::SECURITY_PERM_ACCESSIBILITY,
        Permission::Assemble => TextId::SECURITY_PERM_ASSEMBLE,
        Permission::HighQualityPrint => TextId::SECURITY_PERM_HIGH_QUALITY_PRINT,
    }
}

fn permission_detail(permission: Permission) -> TextId {
    match permission {
        Permission::Print => TextId::SECURITY_PERM_PRINT_DETAIL,
        Permission::Modify => TextId::SECURITY_PERM_MODIFY_DETAIL,
        Permission::Copy => TextId::SECURITY_PERM_COPY_DETAIL,
        Permission::Annotate => TextId::SECURITY_PERM_ANNOTATE_DETAIL,
        Permission::FillForms => TextId::SECURITY_PERM_FILL_FORMS_DETAIL,
        Permission::Accessibility => TextId::SECURITY_PERM_ACCESSIBILITY_DETAIL,
        Permission::Assemble => TextId::SECURITY_PERM_ASSEMBLE_DETAIL,
        Permission::HighQualityPrint => TextId::SECURITY_PERM_HIGH_QUALITY_PRINT_DETAIL,
    }
}

fn protection_status(encrypted: bool, version: Option<i64>, revision: Option<i64>) -> String {
    if !encrypted {
        return t(TextId::SECURITY_STATUS_PLAIN).to_owned();
    }
    let version = version.map_or_else(|| "?".to_owned(), |value| value.to_string());
    let revision = revision.map_or_else(|| "?".to_owned(), |value| value.to_string());
    t_args(
        TextId::SECURITY_STATUS_ENCRYPTED,
        &[("version", &version), ("revision", &revision)],
    )
}

/// Worker-side observer bridging security progress to a GUI job.
struct JobObserver {
    ctx: JobContext,
}

impl SecurityProgressObserver for JobObserver {
    fn progress(&mut self, done: u32, total: u32, message: &str) {
        self.ctx.progress(done, total);
        if !message.is_empty() {
            self.ctx.message(message);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.is_cancelled()
    }
}

/// How a finished worker reports its terminal state.
enum Terminal {
    Succeeded,
    Cancelled,
    Failed(String),
}

impl JobObserver {
    fn finish(self, terminal: Terminal) {
        match terminal {
            Terminal::Succeeded => self.ctx.succeed(),
            Terminal::Cancelled => self.ctx.cancelled(),
            Terminal::Failed(message) => self.ctx.fail(message),
        }
    }
}

/// The security screen.
#[derive(Debug)]
pub struct SecurityScreen {
    spec: ScreenSpec,
    form: SecurityForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedResult>,
    outcome: Option<CommandOutcome>,
    error: Option<ErrorReport>,
    cancelled: bool,
}

impl SecurityScreen {
    /// Create the screen for a registered spec.
    #[must_use]
    pub fn new(spec: ScreenSpec) -> Self {
        Self {
            spec,
            form: SecurityForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            outcome: None,
            error: None,
            cancelled: false,
        }
    }

    /// The form behind the widgets (exposed for headless tests).
    #[must_use]
    pub fn form(&self) -> &SecurityForm {
        &self.form
    }

    /// Mutable form access for tests and integration code.
    pub fn form_mut(&mut self) -> &mut SecurityForm {
        &mut self.form
    }

    fn apply_outcome(&mut self, outcome: CommandOutcome) {
        self.form.apply_outcome(&outcome);
        self.outcome = Some(outcome);
        self.error = None;
        self.cancelled = false;
    }

    fn apply_error(&mut self, err: &MpdfuError) {
        if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled {
            self.cancelled = true;
            self.error = None;
        } else {
            self.cancelled = false;
            self.error = Some(ErrorReport::from_error(err, t(TextId::DOMAIN_SECURITY)));
        }
        self.outcome = None;
    }

    fn poll_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(crate::model::jobs::Job::status) else {
            return;
        };
        if !status.is_terminal() {
            return;
        }
        let result = self
            .shared
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.job = None;
        match result {
            Some(Ok(outcome)) => self.apply_outcome(outcome),
            Some(Err(err)) => self.apply_error(&err),
            None => {
                self.outcome = None;
                self.error = None;
            }
        }
    }

    fn start_job(&mut self, action: SecurityAction) {
        let request = match self.form.build_request(action) {
            Ok(request) => request,
            Err(err) => {
                self.apply_error(&err);
                return;
            }
        };
        let context = self.form.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t_args(
            TextId::SECURITY_JOB_LABEL,
            &[("action", t(action_label(action)))],
        );
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result = mpdfu_security::execute_request(&request, &context, &mut observer);
            let terminal = match &result {
                Ok(_) => Terminal::Succeeded,
                Err(err) if err.category() == mpdfu_runtime::error::ErrorCategory::Cancelled => {
                    Terminal::Cancelled
                }
                Err(err) => Terminal::Failed(err.to_string()),
            };
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(result);
            }
            observer.finish(terminal);
        });
        self.shared = Some(shared);
        self.job = Some(id);
        self.outcome = None;
        self.error = None;
        self.cancelled = false;
    }

    fn request_cancel(&mut self) {
        if let Some(id) = self.job {
            self.jobs.request_cancel(id);
        }
    }

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::SECURITY_INPUT));
        egui::Grid::new("security_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SECURITY_INPUT));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.input)
                        .hint_text(t(TextId::SECURITY_INPUT_HINT))
                        .desired_width(320.0),
                );
                ui.end_row();

                ui.label(t(TextId::SECURITY_CURRENT_PASSWORD));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.current_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_CURRENT_PASSWORD_HINT)),
                );
                ui.end_row();

                ui.label(t(TextId::SECURITY_OUTPUT));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.output)
                        .hint_text(t(TextId::SECURITY_OUTPUT_HINT))
                        .desired_width(320.0),
                );
                ui.end_row();

                ui.label(t(TextId::SECURITY_OUT_DIR));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.out_dir)
                        .hint_text(t(TextId::SECURITY_OUT_DIR_HINT))
                        .desired_width(320.0),
                );
                ui.end_row();
            });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.form.overwrite, t(TextId::SECURITY_OVERWRITE));
            ui.checkbox(&mut self.form.dry_run, t(TextId::SECURITY_DRY_RUN));
        });
    }

    fn render_passwords(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SECURITY_NEW_PASSWORDS));
        ui.label(
            egui::RichText::new(t(TextId::A11Y_SECURITY_PASSWORDS))
                .small()
                .weak(),
        );
        egui::Grid::new("security_passwords")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SECURITY_USER_PASSWORD));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.user_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_USER_PASSWORD_HINT)),
                );
                ui.end_row();

                ui.label(t(TextId::SECURITY_OWNER_PASSWORD));
                ui.add(
                    egui::TextEdit::singleline(&mut self.form.owner_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_OWNER_PASSWORD_HINT)),
                );
                ui.end_row();
            });
        if self.form.user_password.is_empty() {
            ui.label(
                egui::RichText::new(t(TextId::SECURITY_EMPTY_USER_WARNING))
                    .small()
                    .weak(),
            );
        }
        if self.form.owner_password.is_empty() {
            ui.label(
                egui::RichText::new(t(TextId::SECURITY_EMPTY_OWNER_WARNING))
                    .small()
                    .weak(),
            );
        }
    }

    fn render_permissions(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SECURITY_PERMISSIONS));
        ui.label(
            egui::RichText::new(t(TextId::A11Y_SECURITY_PERMISSIONS))
                .small()
                .weak(),
        );
        ui.label(egui::RichText::new(t(TextId::SECURITY_PERMISSIONS_HINT)).small());
        egui::Grid::new("security_permissions")
            .num_columns(2)
            .show(ui, |ui| {
                for permission in Permission::ALL {
                    let mut allowed = self.form.permissions.allows(permission);
                    if ui
                        .checkbox(&mut allowed, t(permission_label(permission)))
                        .changed()
                    {
                        self.form.permissions = self.form.permissions.with(permission, allowed);
                    }
                    ui.label(
                        egui::RichText::new(t(permission_detail(permission)))
                            .small()
                            .weak(),
                    );
                    ui.end_row();
                }
            });
    }

    fn render_actions(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        let running = self.job.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!running, egui::Button::new(t(TextId::SECURITY_INSPECT)))
                .clicked()
            {
                self.start_job(SecurityAction::Inspect);
            }
            if ui
                .add_enabled(!running, egui::Button::new(t(TextId::SECURITY_ENCRYPT)))
                .clicked()
            {
                self.start_job(SecurityAction::Encrypt);
            }
            if ui
                .add_enabled(
                    !running && self.form.inspected_permissions.is_some(),
                    egui::Button::new(t(TextId::SECURITY_UPDATE)),
                )
                .clicked()
            {
                self.start_job(SecurityAction::Update);
            }
            if ui
                .add_enabled(
                    !running && self.form.confirmed,
                    egui::Button::new(t(TextId::SECURITY_DECRYPT)),
                )
                .clicked()
            {
                self.start_job(SecurityAction::Decrypt);
            }
            if ui
                .add_enabled(running, egui::Button::new(t(TextId::SECURITY_CANCEL)))
                .clicked()
            {
                self.request_cancel();
            }
        });
        ui.checkbox(&mut self.form.confirmed, t(TextId::SECURITY_CONFIRM_REMOVE));
        self.render_progress(ui);
    }

    fn render_progress(&mut self, ui: &mut egui::Ui) {
        let progress = self.job.and_then(|id| self.jobs.get(id));
        match progress {
            Some(job) => match job.progress() {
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
                        ui.label(t(TextId::JOBS_INDETERMINATE));
                    });
                }
            },
            None => {
                ui.label(egui::RichText::new(t(TextId::SECURITY_IDLE)).weak());
            }
        }
    }

    fn render_protection(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SECURITY_PROTECTION));
        let summary = self
            .outcome
            .as_ref()
            .and_then(SecurityForm::protection_from_outcome);
        match summary {
            None => {
                ui.label(egui::RichText::new(t(TextId::SECURITY_NOT_INSPECTED)).weak());
            }
            Some(ProtectionSummary {
                input_encrypted,
                input_version,
                input_revision,
                output_encrypted,
                ..
            }) => {
                ui.label(t_args(
                    TextId::SECURITY_PROTECTION_INPUT,
                    &[(
                        "status",
                        &protection_status(input_encrypted, input_version, input_revision),
                    )],
                ));
                if let Some(output_encrypted) = output_encrypted {
                    ui.label(t_args(
                        TextId::SECURITY_PROTECTION_OUTPUT,
                        &[("status", &protection_status(output_encrypted, None, None))],
                    ));
                }
            }
        }
    }

    fn render_result(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SECURITY_RESULT));
        if self.cancelled {
            ui.label(t(TextId::SECURITY_CANCELLED));
        }
        if let Some(error) = &self.error {
            ui.label(egui::RichText::new(t(error.title)).strong());
            ui.label(&error.cause);
            ui.label(&error.next_action);
            ui.collapsing(t(TextId::ERROR_DETAILS), |ui| {
                ui.code(&error.technical);
            });
        }
        if let Some(outcome) = self.outcome.clone() {
            ui.label(&outcome.summary);
            if !outcome.outputs.is_empty() {
                let heading = if self.form.dry_run {
                    TextId::SECURITY_PLAN_ONLY
                } else {
                    TextId::SECURITY_OUTPUTS
                };
                ui.label(egui::RichText::new(t(heading)).strong());
                for output in &outcome.outputs {
                    ui.monospace(output.display().to_string());
                }
            }
            if !outcome.warnings.is_empty() {
                ui.collapsing(t(TextId::SECURITY_WARNINGS), |ui| {
                    for warning in &outcome.warnings {
                        ui.label(warning);
                    }
                });
            }
        }
    }
}

impl ScreenView for SecurityScreen {
    fn render(&mut self, ui: &mut egui::Ui, _ctx: &mut ScreenContext<'_>) {
        self.poll_job();
        egui::ScrollArea::vertical()
            .id_salt("security_screen_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                ui.label(t(TextId::SECURITY_SUBTITLE));
                ui.separator();
                self.render_inputs(ui);
                self.render_passwords(ui);
                self.render_permissions(ui);
                self.render_actions(ui);
                self.render_protection(ui);
                self.render_result(ui);
            });
    }
}

#[cfg(test)]
impl SecurityScreen {
    /// Run one action synchronously, as the headless tests do.
    fn run_blocking(&mut self, action: SecurityAction) -> mpdfu_runtime::Result<CommandOutcome> {
        let request = self.form.build_request(action)?;
        let context = self.form.operation_context();
        let mut observer = mpdfu_security::NoopObserver;
        let result = mpdfu_security::execute_request(&request, &context, &mut observer);
        match &result {
            Ok(outcome) => self.apply_outcome(outcome.clone()),
            Err(err) => self.apply_error(err),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{SecurityScreen, permission_detail, permission_label, protection_status};
    use crate::i18n::t;
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_engine::{Document, EncryptionWriteOptions, PdfEngine, Permission, PermissionSet};
    use mpdfu_runtime::key_store::Secret;
    use mpdfu_runtime::{CommandInvocation, OperationContext};
    use mpdfu_security::SecurityAction;

    /// Minimal one-page PDF.
    fn raw_pdf() -> Vec<u8> {
        let content = "BT /F1 12 Tf 50 700 Td (page) Tj ET";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> >>".to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
        ];
        let mut out: Vec<u8> = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn plain_fixture(
        dir: &std::path::Path,
    ) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let input = dir.join("plain.pdf");
        std::fs::write(&input, raw_pdf())?;
        Ok(input)
    }

    fn encrypted_fixture(
        dir: &std::path::Path,
        user: &str,
        owner: &str,
    ) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let input = plain_fixture(dir)?;
        let output = dir.join("protected.pdf");
        let mut document = Document::open(&input, None)?;
        let options =
            EncryptionWriteOptions::new(Secret::from_text(user), Secret::from_text(owner))
                .permissions(PermissionSet::all().with(Permission::Copy, false));
        document.save_encrypted_as(
            &output,
            &options,
            &mpdfu_runtime::atomic_io::WriteOptions::new(),
        )?;
        Ok(output)
    }

    fn screen() -> SecurityScreen {
        let registry = default_registry();
        assert!(registry.find("security").is_some());
        SecurityScreen::new(mpdfu_security::SCREENS[0])
    }

    fn render(screen: &mut SecurityScreen) {
        let context = egui::Context::default();
        let locale = Locale::from_tag("en-US");
        let mut actions = Vec::new();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut screen_ctx = ScreenContext {
                    locale: &locale,
                    active_document: None,
                    actions: &mut actions,
                };
                screen.render(ui, &mut screen_ctx);
            });
        });
        assert!(actions.is_empty(), "the security screen requests nothing");
    }

    #[test]
    fn default_screen_renders_without_an_inspection() {
        let mut screen = screen();
        render(&mut screen);
        assert!(screen.form().inspected_permissions.is_none());
        assert!(screen.outcome.is_none());
    }

    #[test]
    fn inspect_reports_protection_and_fills_permissions() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let input = encrypted_fixture(dir.path(), "open-secret", "owner-secret")?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        screen.form_mut().current_password = "open-secret".to_owned();
        let outcome = screen.run_blocking(SecurityAction::Inspect)?;
        assert_eq!(
            outcome.data.as_ref().and_then(|d| d["operation"].as_str()),
            Some("inspect")
        );
        render(&mut screen);
        let inspected = screen
            .form()
            .inspected_permissions
            .ok_or("permissions missing")?;
        assert!(!inspected.allows(Permission::Copy));
        assert!(inspected.allows(Permission::Print));
        Ok(())
    }

    #[test]
    fn inspect_without_a_password_is_the_password_error() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let input = encrypted_fixture(dir.path(), "open-secret", "owner-secret")?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        let err = screen
            .run_blocking(SecurityAction::Inspect)
            .err()
            .ok_or("must fail")?;
        assert_eq!(err.exit_code(), 4);
        render(&mut screen);
        Ok(())
    }

    #[test]
    fn encrypt_update_and_decrypt_workflow_renders() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = plain_fixture(dir.path())?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        screen.form_mut().user_password = "new-open".to_owned();
        screen.form_mut().owner_password = "new-owner".to_owned();
        screen.form_mut().permissions = PermissionSet::all().with(Permission::Modify, false);
        let encrypted = screen.run_blocking(SecurityAction::Encrypt)?;
        let protected = encrypted.outputs.first().cloned().ok_or("no output")?;
        render(&mut screen);

        // Re-inspect the protected output, then update its permissions.
        screen.form_mut().input = protected.display().to_string();
        screen.form_mut().current_password = "new-open".to_owned();
        screen.form_mut().user_password.clear();
        screen.form_mut().owner_password.clear();
        screen.run_blocking(SecurityAction::Inspect)?;
        screen.form_mut().permissions = screen.form().permissions.with(Permission::Modify, true);
        let updated = screen.run_blocking(SecurityAction::Update)?;
        assert_eq!(
            updated
                .data
                .as_ref()
                .and_then(|d| d["permissions_changed"].as_bool()),
            Some(true)
        );
        render(&mut screen);

        // Remove protection (explicit confirmation).
        screen.form_mut().input = protected.display().to_string();
        screen.form_mut().confirmed = true;
        let decrypted = screen.run_blocking(SecurityAction::Decrypt)?;
        let plain = decrypted.outputs.first().cloned().ok_or("no output")?;
        let reopened = PdfEngine::new().open(&plain, None)?;
        assert!(!reopened.inspect().encryption.encrypted);
        render(&mut screen);
        Ok(())
    }

    #[test]
    fn decrypt_needs_confirmation_and_update_needs_inspection()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = plain_fixture(dir.path())?;
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        assert!(
            screen
                .form()
                .build_request(SecurityAction::Decrypt)
                .is_err()
        );
        assert!(screen.form().build_request(SecurityAction::Update).is_err());
        screen.form_mut().confirmed = true;
        assert!(screen.form().build_request(SecurityAction::Decrypt).is_ok());
        Ok(())
    }

    #[test]
    fn missing_input_renders_the_error_state() {
        let mut screen = screen();
        screen.form_mut().input = "definitely-missing.pdf".to_owned();
        assert!(screen.run_blocking(SecurityAction::Inspect).is_err());
        render(&mut screen);
        assert!(screen.error.is_some());
    }

    #[test]
    fn every_permission_has_a_label_and_detail() {
        for permission in Permission::ALL {
            assert!(!t(permission_label(permission)).is_empty());
            assert!(!t(permission_detail(permission)).is_empty());
        }
    }

    #[test]
    fn status_text_covers_plain_and_encrypted() {
        assert!(protection_status(false, None, None).contains("not encrypted"));
        let encrypted = protection_status(true, Some(5), Some(6));
        assert!(encrypted.contains('5'));
        assert!(encrypted.contains('6'));
    }

    #[test]
    fn gui_and_cli_paths_produce_equivalent_documents() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = plain_fixture(dir.path())?;
        let gui_output = dir.path().join("gui.pdf");
        let cli_output = dir.path().join("cli.pdf");

        // GUI controller path.
        let mut screen = screen();
        screen.form_mut().input = input.display().to_string();
        screen.form_mut().output = gui_output.display().to_string();
        screen.form_mut().user_password = "eq-open".to_owned();
        screen.form_mut().owner_password = "eq-owner".to_owned();
        screen.form_mut().permissions = PermissionSet::all().with(Permission::Annotate, false);
        let gui_outcome = screen.run_blocking(SecurityAction::Encrypt)?;

        // CLI handler path with the same settings.
        let context = OperationContext::new();
        let cli_outcome = mpdfu_security::cli::dispatch(&CommandInvocation::new(
            "encrypt",
            vec![
                input.display().to_string(),
                "--out".to_owned(),
                cli_output.display().to_string(),
                "--user-password".to_owned(),
                "eq-open".to_owned(),
                "--owner-password".to_owned(),
                "eq-owner".to_owned(),
                "--deny-annotate".to_owned(),
            ],
            context,
        ))?;

        let strip = |outcome: &mpdfu_runtime::CommandOutcome| {
            let data = outcome.data.clone().unwrap_or_default();
            (
                data["operation"].clone(),
                data["permissions"].clone(),
                data["output_encryption"].clone(),
            )
        };
        assert_eq!(strip(&gui_outcome), strip(&cli_outcome));

        // Both outputs reopen identically with the same password.
        let engine = PdfEngine::new();
        let gui_doc = engine.open(&gui_output, Some("eq-open"))?;
        let cli_doc = engine.open(&cli_output, Some("eq-open"))?;
        assert_eq!(gui_doc.inspect().encryption, cli_doc.inspect().encryption);
        assert_eq!(
            gui_doc.encryption_permissions(),
            cli_doc.encryption_permissions()
        );
        assert_eq!(
            gui_doc.encryption_permissions(),
            Some(PermissionSet::all().with(Permission::Annotate, false))
        );
        Ok(())
    }
}
