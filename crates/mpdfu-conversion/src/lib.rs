//! Conversion domain.
//!
//! Owns import/export conversion operations: `image2pdf`, `scan`, and
//! `convert`. This crate depends only on `mpdfu-engine` and
//! `mpdfu-runtime`; it must not depend on either frontend or on other
//! domain crates. Its CLI handler module ([`cli`]) owns the verbs while
//! they are stubs.

/// Domain-owned CLI handlers for the conversion verbs.
pub mod cli;
/// PDF-to-document/image/PDF-A conversion task model.
pub mod convert;
/// Local OCR assistant for convert (explicit `mpdfu ocr` argv).
pub mod convert_ocr;
/// PDF-to-document/image/PDF-A export implementations.
pub mod convert_ops;
/// Image-to-PDF creation: decoding, layout, PDF build and OCR integration.
pub mod image2pdf;
/// Local OCR step supplied by a frontend (subprocess to the `ocr` verb).
pub mod ocr_hook;
/// Headless virtual-printer job handling (`mpdfu-printer` helper).
pub mod printer;
/// Scanner capture controller shared by the CLI and GUI.
pub mod scan;
/// Scanner backend trait, platform adapters and deterministic mock.
pub mod scanner;
/// Minimal stored-ZIP writer used by the OOXML exporters.
mod ziputil;

pub use cli::{HANDLERS, parse_image_args, plan_image_output, plan_scan_output};
pub use convert::{ConvertFormat, ConvertOptions, ConvertTask, PageSelection, PdfaProfile};
pub use convert_ops::{
    ConvertOcrAssistant, ConvertOutcome, execute_convert, execute_convert_with_observer,
};
pub use image2pdf::{
    BuiltImagePdf, ConversionObserver, FitMode, Image2PdfForm, Image2PdfOutcome, Image2PdfTask,
    ImageLayout, Limits, NoOcr, NoopConversionObserver, OcrAssistant, OcrRequest, OcrRun,
    OrderMode, PageOrientation, PagePlacement, PageSizeOption, build_document, build_document_with,
    build_document_with_limits, image_page_count,
};
pub use ocr_hook::CliOcrAssistant;
pub use printer::{
    ColorMode, JobFormat, Orientation, PrintJobOptions, PrintScaling, PrinterPaper,
    WatchPassOutcome, collision_safe_path, default_output_dir, options_from_cups_argv,
    parse_cups_options, parse_print_options, process_job_bytes, process_job_file,
    process_job_reader, process_watch_dir_once, process_watch_file, sanitize_stem,
};
pub use scan::{BuiltScan, ScanForm, ScanOutcome, ScanTask, run_scan, run_scan_with_default_ocr};
pub use scanner::{
    CaptureObserver, CapturePreferences, CaptureSettings, DuplexMode, ImageCaptureBackend,
    MockBackend, NoopCaptureObserver, SaneBackend, ScanColorMode, ScannerBackend,
    ScannerCapabilities, ScannerDevice, WiaBackend, absent_backend_message, backend_by_id,
    default_backend_id, load_preferences, load_preferences_from_env, platform_backends,
    save_preferences, save_preferences_to_env,
};

use mpdfu_runtime::{CommandSpec, DomainRegistration, Result, ScreenSpec, not_implemented};

/// CLI verbs registered by this domain.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        verb: "image2pdf",
        about: "Create a PDF from image files",
    },
    CommandSpec {
        verb: "scan",
        about: "Scan pages into a PDF",
    },
    CommandSpec {
        verb: "convert",
        about: "Convert a document to another format",
    },
];

/// GUI screens registered by this domain.
pub const SCREENS: &[ScreenSpec] = &[ScreenSpec {
    id: "conversion",
    title: "Convert",
    about: "Convert documents between supported formats",
}];

/// Registration consumed by the CLI and GUI frontends.
pub const REGISTRATION: DomainRegistration = DomainRegistration {
    domain: "conversion",
    commands: COMMANDS,
    screens: SCREENS,
};

/// Run a stub conversion operation. Kept for compatibility with older
/// callers; new work goes through [`cli::dispatch`].
///
/// # Errors
/// Always returns a "not implemented" error while this is a stub.
pub fn run_stub(verb: &str) -> Result<()> {
    let _engine = mpdfu_engine::PdfEngine::new();
    Err(not_implemented(&format!("conversion operation '{verb}'")))
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION, cli, run_stub};

    #[test]
    fn registration_covers_the_conversion_verbs() {
        assert_eq!(REGISTRATION.domain, "conversion");
        let verbs: Vec<&str> = REGISTRATION.commands.iter().map(|c| c.verb).collect();
        assert_eq!(verbs, vec!["image2pdf", "scan", "convert"]);
        assert_eq!(REGISTRATION.screens.len(), 1);
        assert_eq!(REGISTRATION.screens[0].id, "conversion");
        let handler_verbs: Vec<&str> = cli::HANDLERS.iter().map(|h| h.verb).collect();
        assert_eq!(handler_verbs, verbs);
    }

    #[test]
    fn stub_returns_not_implemented() {
        assert!(run_stub("convert").is_err());
    }
}
