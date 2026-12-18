//! GUI frontend library (binary: `my-pdf-utils`).
//!
//! This crate is the aggregation point for screen registration: it lists each
//! domain's [`DomainRegistration`] and hosts their screens in one shell. A
//! domain adds a screen by extending its own `SCREENS` table plus its own
//! module under [`screens`]; this crate's `screens/mod.rs` only lists domain
//! modules, so feature work never edits another domain's screen.
//!
//! Architecture overview (details in `crates/mpdfu-gui/README.md` and the
//! module docs):
//!
//! - [`app`]: the shell - layout, actions, dialogs, command palette, picker.
//! - [`model`]: toolkit-independent state machines (tabs, jobs, recent files,
//!   settings, error mapping) with headless tests.
//! - [`screens`]: the [`screens::ScreenView`] registration seam and one module
//!   per domain.
//! - [`i18n`]: every user-visible string, keyed by stable identifiers.
//! - [`locale`]: OS-locale-aware number/date/file-size formatting.
//! - [`theme`]: original color/spacing/type tokens and contrast tests.
//! - [`branding`]: painter-drawn original mark and glyphs (no image assets).
//!
//! Toolkit: `eframe`/`egui` (glow renderer, no `wgpu` feature), chosen for
//! being pure Rust, cross-platform, high-DPI aware, and accessibility-capable
//! through AccessKit (the `accesskit` eframe feature is enabled). See
//! `docs/architecture.md` for the workspace-level decision.

pub mod a11y;
pub mod action;
pub mod app;
pub mod branding;
pub mod i18n;
pub mod locale;
pub mod model;
pub mod screens;
pub mod theme;

use std::path::PathBuf;

use mpdfu_runtime::{DomainRegistration, ScreenSpec};

pub use app::{Shell, ShellApp};

/// Every domain registration aggregated by the GUI frontend, in menu order.
pub const DOMAINS: &[DomainRegistration] = &[
    mpdfu_pages::REGISTRATION,
    mpdfu_editing::REGISTRATION,
    mpdfu_conversion::REGISTRATION,
    mpdfu_ocr::REGISTRATION,
    mpdfu_forms::REGISTRATION,
    mpdfu_security::REGISTRATION,
    mpdfu_batch::REGISTRATION,
    mpdfu_reader::REGISTRATION,
];

/// Version line printed by `--version`.
#[must_use]
pub fn version_string() -> String {
    // i18n-exempt: CLI output, not GUI copy (the CLI is English-only).
    format!("my-pdf-utils {}", env!("CARGO_PKG_VERSION"))
}

/// Help text printed by `--help`.
#[must_use]
pub fn help_text() -> String {
    format!(
        "my-pdf-utils {}\n\
         \n\
         Usage: my-pdf-utils [OPTIONS] [FILES]...\n\
         \n\
         FILES are opened as tabs in the GUI (PDF documents or .csv path lists).\n\
         \n\
         Options:\n  \
         -h, --help        Show this help\n  \
         -V, --version     Show version\n  \
         --smoke-exit      Validate startup headlessly and exit 0 (for CI)\n",
        env!("CARGO_PKG_VERSION")
    )
}

/// All screens registered by all domains, in menu order.
#[must_use]
pub fn screens() -> Vec<ScreenSpec> {
    DOMAINS
        .iter()
        .flat_map(|domain| domain.screens.iter().copied())
        .collect()
}

/// Message printed by the headless `--smoke-exit` path.
///
/// Builds the real screen registry (no window) to prove every declared screen
/// is hosted, then reports the ids.
#[must_use]
pub fn smoke_message() -> String {
    let registry = screens::default_registry();
    let ids: Vec<&str> = registry.ids().collect();
    // i18n-exempt: CLI/CI output, not GUI copy.
    format!(
        "my-pdf-utils smoke: ok ({} screens registered: {})",
        ids.len(),
        ids.join(", ")
    )
}

/// Open the shell window.
///
/// # Errors
/// Returns an error when the graphics context or window cannot be created.
pub fn run_gui() -> eframe::Result {
    run_gui_with_files(Vec::new())
}

/// Open the shell window and open `files` as tabs.
///
/// # Errors
/// Returns an error when the graphics context or window cannot be created.
pub fn run_gui_with_files(files: Vec<PathBuf>) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(i18n::t(i18n::TextId::APP_TITLE))
            .with_min_inner_size(theme::minimum_window_size())
            .with_app_id("my-pdf-utils"),
        ..Default::default()
    };
    eframe::run_native(
        "my-pdf-utils",
        options,
        Box::new(move |_creation_context| {
            let mut shell = Shell::production();
            if !files.is_empty() {
                shell.open_files(&files);
            }
            Ok(Box::new(ShellApp::new(shell)))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::{DOMAINS, help_text, screens, smoke_message, version_string};

    #[test]
    fn every_domain_registers_a_screen() {
        for domain in DOMAINS {
            assert!(
                !domain.screens.is_empty(),
                "domain {} registers no screen",
                domain.domain
            );
        }
        assert_eq!(screens().len(), DOMAINS.len());
    }

    #[test]
    fn smoke_message_reports_registered_screens() {
        let message = smoke_message();
        assert!(message.contains("smoke: ok"));
        for spec in screens() {
            assert!(
                message.contains(spec.id),
                "missing {} in {message}",
                spec.id
            );
        }
        assert!(help_text().contains("--smoke-exit"));
        assert!(help_text().contains("[FILES]"));
        assert!(version_string().starts_with("my-pdf-utils "));
    }
}
