//! GUI frontend library (binary: `my-pdf-utils`).
//!
//! This crate is the aggregation point for screen registration: it lists
//! each domain's [`DomainRegistration`](mpdfu_runtime::DomainRegistration)
//! and renders their screens as navigation entries. A domain adds a screen
//! by extending its own `SCREENS` table; this file only gains one entry in
//! [`DOMAINS`]. Domain crates never depend on this crate.
//!
//! Toolkit: `eframe`/`egui` (glow renderer, no `wgpu` feature), chosen for
//! being pure Rust, cross-platform, high-DPI aware via the platform windowing
//! layer, and accessibility-capable through AccessKit (the `accesskit`
//! eframe feature is enabled). See `docs/architecture.md`.

use mpdfu_runtime::{DomainRegistration, ScreenSpec};

/// Every domain registration aggregated by the GUI frontend, in menu order.
pub const DOMAINS: &[DomainRegistration] = &[
    mpdfu_pages::REGISTRATION,
    mpdfu_editing::REGISTRATION,
    mpdfu_conversion::REGISTRATION,
    mpdfu_ocr::REGISTRATION,
    mpdfu_forms::REGISTRATION,
    mpdfu_security::REGISTRATION,
    mpdfu_batch::REGISTRATION,
];

/// Version line printed by `--version`.
#[must_use]
pub fn version_string() -> String {
    format!("my-pdf-utils {}", env!("CARGO_PKG_VERSION"))
}

/// Help text printed by `--help`.
#[must_use]
pub fn help_text() -> String {
    format!(
        "my-pdf-utils {}\n\
         \n\
         Usage: my-pdf-utils [OPTIONS]\n\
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
#[must_use]
pub fn smoke_message() -> String {
    format!(
        "my-pdf-utils smoke: ok ({} screens registered)",
        screens().len()
    )
}

/// Minimal shell window listing the registered screens. No feature screens
/// are implemented yet; each entry is a placeholder for its domain.
#[derive(Debug, Default)]
pub struct ShellApp;

impl eframe::App for ShellApp {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        eframe::egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("my-pdf-utils");
            ui.label("Offline PDF utility suite — bootstrap shell.");
            ui.separator();
            for domain in DOMAINS {
                for screen in domain.screens {
                    ui.label(format!("{} — {}", screen.title, screen.about));
                }
            }
            if screens().is_empty() {
                ui.label("No screens registered yet.");
            }
        });
    }
}

/// Open the shell window. Only reached without `--smoke-exit`,
/// `--help`, or `--version`, so CI never needs a display.
///
/// # Errors
/// Returns an error when the graphics context or window cannot be created.
pub fn run_gui() -> eframe::Result {
    let options = eframe::NativeOptions::default();
    eframe::run_native(
        "my-pdf-utils",
        options,
        Box::new(|_creation_context| Ok(Box::new(ShellApp))),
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
        assert!(smoke_message().contains("smoke: ok"));
        assert!(help_text().contains("--smoke-exit"));
        assert!(version_string().starts_with("my-pdf-utils "));
    }
}
