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
use mpdfu_security::controller::{ProtectionSummary, SigningAction, SigningForm};
use mpdfu_security::signing::verify_path;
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

/// Which workspace the security screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceMode {
    Protection,
    Sign,
    Verify,
}

/// Certificate management actions of the signing workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CertificateAction {
    List,
    Import,
    Generate,
    Delete,
}

/// The security screen.
#[derive(Debug)]
pub struct SecurityScreen {
    spec: ScreenSpec,
    mode: WorkspaceMode,
    form: SecurityForm,
    signing: SigningForm,
    jobs: JobManager,
    job: Option<JobId>,
    shared: Option<SharedResult>,
    signing_job: Option<JobId>,
    signing_shared: Option<SharedResult>,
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
            mode: WorkspaceMode::Protection,
            form: SecurityForm::default(),
            signing: SigningForm::default(),
            jobs: JobManager::new(),
            job: None,
            shared: None,
            signing_job: None,
            signing_shared: None,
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

    /// The signing form behind the signing workspace (headless tests).
    #[must_use]
    pub fn signing_form(&self) -> &SigningForm {
        &self.signing
    }

    /// Mutable signing form access.
    pub fn signing_form_mut(&mut self) -> &mut SigningForm {
        &mut self.signing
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
        if let Some(id) = self.signing_job {
            self.jobs.request_cancel(id);
        }
    }

    fn poll_signing_job(&mut self) {
        self.jobs.poll();
        let Some(id) = self.signing_job else {
            return;
        };
        let Some(status) = self.jobs.get(id).map(crate::model::jobs::Job::status) else {
            return;
        };
        if !status.is_terminal() {
            return;
        }
        let result = self
            .signing_shared
            .take()
            .and_then(|slot| slot.lock().ok().and_then(|mut guard| guard.take()));
        self.signing_job = None;
        match result {
            Some(Ok(outcome)) => {
                self.outcome = Some(outcome);
                self.error = None;
                self.cancelled = false;
            }
            Some(Err(err)) => self.apply_error(&err),
            None => {
                self.outcome = None;
                self.error = None;
            }
        }
    }

    fn start_signing_job(&mut self, action: SigningAction) {
        let request = match self.signing.build_request(action) {
            Ok(request) => request,
            Err(err) => {
                self.apply_error(&err);
                return;
            }
        };
        let context = self.signing.operation_context();
        let shared: SharedResult = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&shared);
        let label = t_args(
            TextId::SECURITY_JOB_LABEL,
            &[(
                "action",
                t(match action {
                    SigningAction::Sign => TextId::SIGNING_SIGN_BUTTON,
                    SigningAction::Verify => TextId::SIGNING_VERIFY_BUTTON,
                    SigningAction::Clear => TextId::SIGNING_CLEAR_BUTTON,
                }),
            )],
        );
        let id = self.jobs.spawn(label, move |ctx| {
            let mut observer = JobObserver { ctx };
            let result =
                mpdfu_security::signing::execute_signing_request(&request, &context, &mut observer);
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
        self.signing_shared = Some(shared);
        self.signing_job = Some(id);
        self.outcome = None;
        self.error = None;
        self.cancelled = false;
    }

    /// Verify synchronously and keep the full report (including negative
    /// results, which the CLI reports as exit code 1).
    fn run_verify(&mut self) {
        let request = match self.signing.build_request(SigningAction::Verify) {
            Ok(request) => request,
            Err(err) => {
                self.apply_error(&err);
                return;
            }
        };
        let mpdfu_security::signing::SigningRequest::Verify(request) = request else {
            return;
        };
        let password = self.signing.operation_context().password_text();
        match verify_path(
            &request.input,
            password.as_deref(),
            &request.trust,
            request.revocation.as_deref(),
        ) {
            Ok(report) => {
                self.signing.set_verification(report);
                self.error = None;
                self.outcome = None;
                self.cancelled = false;
            }
            Err(err) => self.apply_error(&err),
        }
    }

    /// Certificate management actions run synchronously (explicit clicks
    /// on short key-store operations).
    fn manage_certificates(&mut self, action: CertificateAction) {
        let result = match action {
            CertificateAction::List => self.signing.list_certificates().map(|_| ()),
            CertificateAction::Import => self.signing.import_pkcs12().map(|_| ()),
            CertificateAction::Generate => self.signing.generate_certificate().map(|_| ()),
            CertificateAction::Delete => self.signing.delete_certificate(),
        };
        match result {
            Ok(()) => self.error = None,
            Err(err) => self.apply_error(&err),
        }
    }

    fn render_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(
                &mut self.mode,
                WorkspaceMode::Protection,
                t(TextId::SIGNING_TAB_PROTECTION),
            );
            ui.selectable_value(
                &mut self.mode,
                WorkspaceMode::Sign,
                t(TextId::SIGNING_TAB_SIGN),
            );
            ui.selectable_value(
                &mut self.mode,
                WorkspaceMode::Verify,
                t(TextId::SIGNING_TAB_VERIFY),
            );
        });
        ui.separator();
    }

    fn render_signing_paths(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("signing_paths")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SECURITY_INPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.input)
                        .hint_text(t(TextId::SECURITY_INPUT_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_INPUT));
                ui.end_row();

                ui.label(t(TextId::SECURITY_CURRENT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.current_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_CURRENT_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_CURRENT_PASSWORD));
                ui.end_row();

                ui.label(t(TextId::SECURITY_OUTPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.output)
                        .hint_text(t(TextId::SECURITY_OUTPUT_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_OUTPUT));
                ui.end_row();

                ui.label(t(TextId::SECURITY_OUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.out_dir)
                        .hint_text(t(TextId::SECURITY_OUT_DIR_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_OUT_DIR));
                ui.end_row();
            });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.signing.overwrite, t(TextId::SECURITY_OVERWRITE));
            ui.checkbox(&mut self.signing.dry_run, t(TextId::SECURITY_DRY_RUN));
        });
    }

    #[allow(clippy::too_many_lines)] // One cohesive certificate panel.
    fn render_certificates(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SIGNING_CERTIFICATES));
        ui.label(
            egui::RichText::new(t(TextId::A11Y_SIGNING_CERTIFICATES))
                .small()
                .weak(),
        );
        egui::Grid::new("signing_keystore")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SIGNING_KEYSTORE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.keystore_dir)
                        .hint_text(t(TextId::SIGNING_KEYSTORE_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_KEYSTORE));
                ui.end_row();

                ui.label(t(TextId::SIGNING_KEYSTORE_PASSPHRASE));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.keystore_passphrase)
                        .password(true)
                        .hint_text(t(TextId::SIGNING_KEYSTORE_PASSPHRASE_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_KEYSTORE_PASSPHRASE));
                ui.end_row();

                ui.label(t(TextId::SIGNING_CERT_LABEL));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.cert_label)
                        .hint_text(t(TextId::SIGNING_CERT_LABEL_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_CERT_LABEL));
                ui.end_row();
            });
        ui.horizontal_wrapped(|ui| {
            if ui.button(t(TextId::SIGNING_LIST_CERTS)).clicked() {
                self.manage_certificates(CertificateAction::List);
            }
            if ui.button(t(TextId::SIGNING_DELETE_CERT)).clicked() {
                self.manage_certificates(CertificateAction::Delete);
            }
        });
        if self.signing.certificates.is_empty() {
            ui.label(egui::RichText::new(t(TextId::SIGNING_NO_CERTIFICATES)).weak());
        } else {
            egui::ScrollArea::vertical()
                .id_salt("signing_cert_list")
                .max_height(120.0)
                .show(ui, |ui| {
                    for info in &self.signing.certificates {
                        ui.monospace(format!(
                            "{} | {} | {} | {}",
                            info.label, info.subject, info.key_algorithm, info.not_after
                        ));
                    }
                });
        }
        if let Some(status) = &self.signing.management_message {
            ui.label(t_args(
                TextId::SIGNING_MANAGEMENT_STATUS,
                &[("status", status)],
            ));
        }

        ui.separator();
        ui.heading(t(TextId::SIGNING_IMPORT));
        egui::Grid::new("signing_import")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SIGNING_IMPORT_P12));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.import_pkcs12)
                        .hint_text(t(TextId::SIGNING_IMPORT_P12_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_IMPORT_P12));
                ui.end_row();

                ui.label(t(TextId::SIGNING_IMPORT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.import_password)
                        .password(true)
                        .hint_text(t(TextId::SIGNING_IMPORT_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_IMPORT_PASSWORD));
                ui.end_row();
            });
        if ui.button(t(TextId::SIGNING_IMPORT)).clicked() {
            self.manage_certificates(CertificateAction::Import);
        }

        ui.separator();
        ui.checkbox(&mut self.signing.generate, t(TextId::SIGNING_GENERATE));
        if self.signing.generate {
            egui::Grid::new("signing_generate")
                .num_columns(2)
                .show(ui, |ui| {
                    let row = |ui: &mut egui::Ui, label: TextId, value: &mut String| {
                        ui.label(t(label));
                        let response = ui.text_edit_singleline(value);
                        crate::a11y::name_text(&response, t(label));
                        ui.end_row();
                    };
                    row(ui, TextId::SIGNING_SUBJECT_CN, &mut self.signing.subject_cn);
                    row(ui, TextId::SIGNING_SUBJECT_O, &mut self.signing.subject_o);
                    row(ui, TextId::SIGNING_SUBJECT_OU, &mut self.signing.subject_ou);
                    row(ui, TextId::SIGNING_SUBJECT_C, &mut self.signing.subject_c);
                    row(ui, TextId::SIGNING_SUBJECT_ST, &mut self.signing.subject_st);
                    row(ui, TextId::SIGNING_SUBJECT_L, &mut self.signing.subject_l);
                    row(
                        ui,
                        TextId::SIGNING_SUBJECT_EMAIL,
                        &mut self.signing.subject_email,
                    );
                    row(
                        ui,
                        TextId::SIGNING_VALIDITY_DAYS,
                        &mut self.signing.validity_days,
                    );
                    row(
                        ui,
                        TextId::SIGNING_KEY_ALGORITHM,
                        &mut self.signing.key_algorithm,
                    );
                    row(ui, TextId::SIGNING_KEY_BITS, &mut self.signing.key_bits);
                });
            if ui.button(t(TextId::SIGNING_GENERATE_BUTTON)).clicked() {
                self.manage_certificates(CertificateAction::Generate);
            }
        }
    }

    fn render_signature_options(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SIGNING_TAB_SIGN));
        ui.checkbox(&mut self.signing.visible, t(TextId::SIGNING_VISIBLE));
        egui::Grid::new("signing_options")
            .num_columns(2)
            .show(ui, |ui| {
                if self.signing.visible {
                    ui.label(t(TextId::SIGNING_PAGE));
                    let response = ui.text_edit_singleline(&mut self.signing.page);
                    crate::a11y::name_text(&response, t(TextId::SIGNING_PAGE));
                    ui.end_row();
                    ui.label(t(TextId::SIGNING_RECT));
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.signing.rect)
                            .hint_text(t(TextId::SIGNING_RECT_HINT)),
                    );
                    crate::a11y::name_text(&response, t(TextId::SIGNING_RECT));
                    ui.end_row();
                    ui.label(t(TextId::SIGNING_LABEL));
                    let response = ui.text_edit_singleline(&mut self.signing.label);
                    crate::a11y::name_text(&response, t(TextId::SIGNING_LABEL));
                    ui.end_row();
                }
                ui.label(t(TextId::SIGNING_NAME));
                let response = ui.text_edit_singleline(&mut self.signing.name);
                crate::a11y::name_text(&response, t(TextId::SIGNING_NAME));
                ui.end_row();
                ui.label(t(TextId::SIGNING_REASON));
                let response = ui.text_edit_singleline(&mut self.signing.reason);
                crate::a11y::name_text(&response, t(TextId::SIGNING_REASON));
                ui.end_row();
                ui.label(t(TextId::SIGNING_LOCATION));
                let response = ui.text_edit_singleline(&mut self.signing.location);
                crate::a11y::name_text(&response, t(TextId::SIGNING_LOCATION));
                ui.end_row();
            });
        let running = self.signing_job.is_some();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!running, egui::Button::new(t(TextId::SIGNING_SIGN_BUTTON)))
                .clicked()
            {
                self.start_signing_job(SigningAction::Sign);
            }
            if ui
                .add_enabled(running, egui::Button::new(t(TextId::SECURITY_CANCEL)))
                .clicked()
            {
                self.request_cancel();
            }
        });
        self.render_signing_progress(ui);
    }

    fn render_verify_panel(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SIGNING_TAB_VERIFY));
        egui::Grid::new("verify_paths")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SIGNING_TRUST));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.trust)
                        .hint_text(t(TextId::SIGNING_TRUST_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_TRUST));
                ui.end_row();
                ui.label(t(TextId::SIGNING_REVOCATION));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.signing.revocation)
                        .hint_text(t(TextId::SIGNING_REVOCATION_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SIGNING_REVOCATION));
                ui.end_row();
            });
        if ui.button(t(TextId::SIGNING_VERIFY_BUTTON)).clicked() {
            self.run_verify();
        }
        self.render_signing_report(ui);

        ui.separator();
        ui.heading(t(TextId::SIGNING_CLEAR_BUTTON));
        ui.checkbox(&mut self.signing.clear_all, t(TextId::SIGNING_CLEAR_ALL));
        if !self.signing.clear_all {
            ui.label(t(TextId::SIGNING_CLEAR_SELECTED));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.signing.clear_signatures)
                    .hint_text(t(TextId::SIGNING_CLEAR_SELECTION_HINT)),
            );
            crate::a11y::name_text(&response, t(TextId::SIGNING_CLEAR_SELECTED));
        }
        ui.checkbox(
            &mut self.signing.confirmed_clear,
            t(TextId::SIGNING_CONFIRM_CLEAR),
        );
        let running = self.signing_job.is_some();
        if ui
            .add_enabled(
                !running && self.signing.confirmed_clear,
                egui::Button::new(t(TextId::SIGNING_CLEAR_BUTTON)),
            )
            .clicked()
        {
            self.start_signing_job(SigningAction::Clear);
        }
        self.render_signing_progress(ui);
    }

    fn render_signing_progress(&mut self, ui: &mut egui::Ui) {
        let progress = self.signing_job.and_then(|id| self.jobs.get(id));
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

    fn render_signing_report(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.heading(t(TextId::SIGNING_REPORT_TITLE));
        let Some(report) = &self.signing.verification else {
            ui.label(egui::RichText::new(t(TextId::SIGNING_NO_REPORT)).weak());
            return;
        };
        if report.no_signatures {
            ui.label(t(TextId::SIGNING_REPORT_EMPTY));
            return;
        }
        if report.all_valid_and_trusted {
            ui.label(t(TextId::SIGNING_REPORT_ALL_OK));
        } else {
            ui.label(egui::RichText::new(t(TextId::SIGNING_REPORT_NEGATIVE)).strong());
        }
        egui::ScrollArea::vertical()
            .id_salt("signing_report")
            .max_height(220.0)
            .show(ui, |ui| {
                for signature in &report.signatures {
                    ui.monospace(format!(
                        "#{} {}",
                        signature.index,
                        signature.field.as_deref().unwrap_or("(unnamed)")
                    ));
                    ui.label(format!(
                        "{}: {}",
                        t(TextId::SIGNING_SIGNER),
                        signature.signer.as_deref().unwrap_or("(unknown)")
                    ));
                    ui.label(format!(
                        "{}: {} | {}: {} | {}: {} | {}: {}",
                        t(TextId::SIGNING_INTEGRITY_STATUS),
                        signature.integrity,
                        t(TextId::SIGNING_TRUST_STATUS),
                        signature.trust,
                        t(TextId::SIGNING_CERTIFICATE_STATUS),
                        signature.certificate,
                        t(TextId::SIGNING_MODIFICATION),
                        signature.modification
                    ));
                    if let (Some(not_before), Some(not_after)) =
                        (&signature.not_before, &signature.not_after)
                    {
                        ui.label(format!(
                            "{}: {} - {}",
                            t(TextId::SIGNING_VALIDITY),
                            not_before,
                            not_after
                        ));
                    }
                    if let Some(time) = &signature.signing_time {
                        ui.label(format!("{}: {}", t(TextId::SIGNING_SIGNING_TIME), time));
                    }
                    if let Some(detail) = &signature.detail {
                        ui.label(egui::RichText::new(detail).small().weak());
                    }
                    ui.separator();
                }
            });
    }

    fn render_inputs(&mut self, ui: &mut egui::Ui) {
        ui.heading(t(TextId::SECURITY_INPUT));
        egui::Grid::new("security_inputs")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label(t(TextId::SECURITY_INPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.input)
                        .hint_text(t(TextId::SECURITY_INPUT_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_INPUT));
                ui.end_row();

                ui.label(t(TextId::SECURITY_CURRENT_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.current_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_CURRENT_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_CURRENT_PASSWORD));
                ui.end_row();

                ui.label(t(TextId::SECURITY_OUTPUT));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.output)
                        .hint_text(t(TextId::SECURITY_OUTPUT_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_OUTPUT));
                ui.end_row();

                ui.label(t(TextId::SECURITY_OUT_DIR));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.out_dir)
                        .hint_text(t(TextId::SECURITY_OUT_DIR_HINT))
                        .desired_width(320.0),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_OUT_DIR));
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
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.user_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_USER_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_USER_PASSWORD));
                ui.end_row();

                ui.label(t(TextId::SECURITY_OWNER_PASSWORD));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.form.owner_password)
                        .password(true)
                        .hint_text(t(TextId::SECURITY_OWNER_PASSWORD_HINT)),
                );
                crate::a11y::name_text(&response, t(TextId::SECURITY_OWNER_PASSWORD));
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
        self.poll_signing_job();
        egui::ScrollArea::vertical()
            .id_salt("security_screen_scroll")
            .show(ui, |ui| {
                ui.heading(self.spec.title);
                ui.label(t(TextId::SECURITY_SUBTITLE));
                ui.separator();
                self.render_tabs(ui);
                match self.mode {
                    WorkspaceMode::Protection => {
                        self.render_inputs(ui);
                        self.render_passwords(ui);
                        self.render_permissions(ui);
                        self.render_actions(ui);
                        self.render_protection(ui);
                    }
                    WorkspaceMode::Sign => {
                        ui.label(t(TextId::SIGNING_SUBTITLE));
                        self.render_signing_paths(ui);
                        self.render_certificates(ui);
                        self.render_signature_options(ui);
                    }
                    WorkspaceMode::Verify => {
                        ui.label(t(TextId::SIGNING_SUBTITLE));
                        self.render_signing_paths(ui);
                        self.render_verify_panel(ui);
                    }
                }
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

    /// Run one signing action synchronously and keep the verification
    /// report even when the overall result is negative.
    fn run_signing_blocking(
        &mut self,
        action: SigningAction,
    ) -> mpdfu_runtime::Result<CommandOutcome> {
        let request = self.signing.build_request(action)?;
        let context = self.signing.operation_context();
        if let mpdfu_security::signing::SigningRequest::Verify(verify) = &request {
            if let Ok(report) = verify_path(
                &verify.input,
                context.password_text().as_deref(),
                &verify.trust,
                verify.revocation.as_deref(),
            ) {
                self.signing.set_verification(report);
            }
        }
        let mut observer = mpdfu_security::NoopObserver;
        let result =
            mpdfu_security::signing::execute_signing_request(&request, &context, &mut observer);
        match &result {
            Ok(outcome) => {
                self.outcome = Some(outcome.clone());
                self.error = None;
            }
            Err(err) => self.apply_error(err),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SecurityScreen, WorkspaceMode, permission_detail, permission_label, protection_status,
    };
    use crate::a11y::test_support::{
        assert_named_role, assert_reached, assert_toggled, render_frames,
    };
    use crate::i18n::{TextId, t};
    use crate::locale::Locale;
    use crate::screens::{ScreenContext, ScreenView, default_registry};
    use eframe::egui;
    use mpdfu_engine::{Document, EncryptionWriteOptions, PdfEngine, Permission, PermissionSet};
    use mpdfu_runtime::key_store::Secret;
    use mpdfu_runtime::{CommandInvocation, OperationContext};
    use mpdfu_security::SecurityAction;
    use mpdfu_security::certificate::CertificateStore;
    use mpdfu_security::controller::SigningAction;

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

    /// All three security workspaces (Protection, Sign, Verify) expose their
    /// tabs, action buttons and toggles with bundle names and AccessKit states.
    /// Protection's destructive unprotect action keeps its confirmation toggle.
    #[test]
    // i18n-exempt: clippy allow reason, not UI copy.
    #[allow(
        clippy::too_many_lines,
        reason = "one regression asserts names, roles, states and focus across all security workspaces"
    )]
    fn security_workspaces_expose_names_roles_states_and_focus() {
        use mpdfu_engine::Permission;
        let button = egui::accesskit::Role::Button;
        let unchecked = egui::accesskit::Toggled::False;
        let cases: &[(WorkspaceMode, &[TextId], TextId)] = &[
            (
                WorkspaceMode::Protection,
                &[
                    TextId::SECURITY_INSPECT,
                    TextId::SECURITY_ENCRYPT,
                    TextId::SECURITY_UPDATE,
                    TextId::SECURITY_DECRYPT,
                ],
                TextId::SECURITY_INSPECT,
            ),
            (
                WorkspaceMode::Sign,
                &[
                    TextId::SIGNING_IMPORT,
                    TextId::SIGNING_LIST_CERTS,
                    TextId::SIGNING_DELETE_CERT,
                    TextId::SIGNING_SIGN_BUTTON,
                ],
                TextId::SIGNING_IMPORT,
            ),
            (
                WorkspaceMode::Verify,
                &[TextId::SIGNING_VERIFY_BUTTON, TextId::SIGNING_CLEAR_BUTTON],
                TextId::SIGNING_VERIFY_BUTTON,
            ),
        ];
        for (mode, buttons, action) in cases {
            let mut screen = screen();
            screen.mode = *mode;
            let locale = Locale::from_tag("en-US");
            let mut actions = Vec::new();
            let snapshot = render_frames(140, |ui| {
                let mut context = ScreenContext {
                    locale: &locale,
                    active_document: None,
                    actions: &mut actions,
                };
                screen.render(ui, &mut context);
            });

            assert_ne!(t(*action), action.key());
            for tab in [
                TextId::SIGNING_TAB_PROTECTION,
                TextId::SIGNING_TAB_SIGN,
                TextId::SIGNING_TAB_VERIFY,
            ] {
                assert_named_role(&snapshot, t(tab), button);
            }
            for id in *buttons {
                assert_named_role(&snapshot, t(*id), button);
            }
            // Signing and verification share the document path fields; assert
            // their names/roles instead of relying on button-only coverage.
            for id in [
                TextId::SECURITY_INPUT,
                TextId::SECURITY_OUTPUT,
                TextId::SECURITY_OUT_DIR,
            ] {
                assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
            }
            assert_named_role(
                &snapshot,
                t(TextId::SECURITY_CURRENT_PASSWORD),
                egui::accesskit::Role::PasswordInput,
            );
            assert_toggled(&snapshot, t(TextId::SECURITY_OVERWRITE), unchecked);
            assert_toggled(&snapshot, t(TextId::SECURITY_DRY_RUN), unchecked);
            if *mode == WorkspaceMode::Sign {
                for id in [
                    TextId::SIGNING_KEYSTORE,
                    TextId::SIGNING_CERT_LABEL,
                    TextId::SIGNING_IMPORT_P12,
                    TextId::SIGNING_REASON,
                ] {
                    assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
                }
                for id in [
                    TextId::SIGNING_KEYSTORE_PASSPHRASE,
                    TextId::SIGNING_IMPORT_PASSWORD,
                ] {
                    assert_named_role(&snapshot, t(id), egui::accesskit::Role::PasswordInput);
                }
            }
            if *mode == WorkspaceMode::Verify {
                // `SIGNING_CLEAR_SELECTED` is conditional (hidden while
                // "clear all" is checked), so the always-present trust and
                // revocation fields are the representative Verify assertions.
                for id in [TextId::SIGNING_TRUST, TextId::SIGNING_REVOCATION] {
                    assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
                }
            }
            if *mode == WorkspaceMode::Protection {
                for permission in Permission::ALL {
                    assert_toggled(
                        &snapshot,
                        t(permission_label(permission)),
                        egui::accesskit::Toggled::True,
                    );
                }
                for id in [
                    TextId::SECURITY_OVERWRITE,
                    TextId::SECURITY_DRY_RUN,
                    TextId::SECURITY_CONFIRM_REMOVE,
                ] {
                    assert_toggled(&snapshot, t(id), unchecked);
                }
                for id in [
                    TextId::SECURITY_INPUT,
                    TextId::SECURITY_OUTPUT,
                    TextId::SECURITY_OUT_DIR,
                ] {
                    assert_named_role(&snapshot, t(id), egui::accesskit::Role::TextInput);
                }
                for id in [
                    TextId::SECURITY_CURRENT_PASSWORD,
                    TextId::SECURITY_USER_PASSWORD,
                    TextId::SECURITY_OWNER_PASSWORD,
                ] {
                    assert_named_role(&snapshot, t(id), egui::accesskit::Role::PasswordInput);
                }
                assert!(
                    snapshot.has_text(t(TextId::A11Y_SECURITY_PERMISSIONS)),
                    "the permission group name must be exposed; nodes: {:?}",
                    snapshot.labels()
                );
            }
            assert_reached(&snapshot, t(*action));
            assert!(
                snapshot.reached().len() >= 5,
                "{mode:?} Tab must cross many controls; focused: {:?}",
                snapshot.focused
            );
        }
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

    #[test]
    fn signing_workspace_signs_verifies_and_clears() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let input = plain_fixture(dir.path())?;
        let keys = dir.path().join("keys");
        let mut screen = screen();
        screen.mode = super::WorkspaceMode::Sign;
        {
            let form = screen.signing_form_mut();
            form.input = input.display().to_string();
            form.keystore_dir = keys.display().to_string();
            form.keystore_passphrase = "store-pass".to_owned();
            form.subject_cn = "GUI Signer".to_owned();
            form.generate = true;
            form.visible = true;
            form.reason = "gui test".to_owned();
            form.location = "desk".to_owned();
        }
        screen.manage_certificates(super::CertificateAction::Generate);
        assert!(screen.error.is_none(), "generation failed");
        screen.signing_form_mut().generate = false;
        screen.signing_form_mut().cert_label = "GUI Signer".to_owned();
        render(&mut screen);

        let signed = screen.run_signing_blocking(SigningAction::Sign)?;
        let output = signed.outputs.first().cloned().ok_or("no signed output")?;
        assert_eq!(
            signed.data.as_ref().and_then(|data| data["field"].as_str()),
            Some("Signature1")
        );

        // Verify through the same report the panel renders.
        let material =
            CertificateStore::new(&keys, &Secret::from_text("store-pass")).load("GUI Signer")?;
        let trust = dir.path().join("trust.pem");
        std::fs::write(&trust, material.chain_pem()?)?;
        screen.mode = super::WorkspaceMode::Verify;
        screen.signing_form_mut().input = output.display().to_string();
        screen.signing_form_mut().trust = trust.display().to_string();
        let _ = screen.run_signing_blocking(SigningAction::Verify)?;
        render(&mut screen);
        let report = screen
            .signing_form()
            .verification
            .as_ref()
            .ok_or("no verification report")?;
        assert!(report.all_valid_and_trusted, "{report:?}");

        // Clearing needs explicit confirmation, then removes the signature.
        screen.signing_form_mut().input = output.display().to_string();
        screen.signing_form_mut().clear_all = true;
        assert!(
            screen
                .signing_form()
                .build_request(SigningAction::Clear)
                .is_err()
        );
        screen.signing_form_mut().confirmed_clear = true;
        let cleared = screen.run_signing_blocking(SigningAction::Clear)?;
        let cleared_path = cleared
            .outputs
            .first()
            .cloned()
            .ok_or("no cleared output")?;
        let raw = std::fs::read(&cleared_path)?;
        assert!(
            !raw.windows(b"/ByteRange".len())
                .any(|window| window == b"/ByteRange"),
            "cleared output still carries a signature"
        );
        Ok(())
    }

    #[test]
    fn signing_workspace_renders_the_error_state() {
        let mut screen = screen();
        screen.mode = super::WorkspaceMode::Sign;
        {
            let form = screen.signing_form_mut();
            form.input = "definitely-missing.pdf".to_owned();
            form.keystore_dir = "keys".to_owned();
            form.keystore_passphrase = "x".to_owned();
            form.cert_label = "none".to_owned();
        }
        assert!(screen.run_signing_blocking(SigningAction::Sign).is_err());
        render(&mut screen);
        assert!(screen.error.is_some());
    }
}
