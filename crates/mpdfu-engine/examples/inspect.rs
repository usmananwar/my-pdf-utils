//! Minimal diagnostic example for the engine crate (not a CLI verb).
//!
//! Usage:
//!   cargo run -p mpdfu-engine --example inspect -- <path-to-pdf> [--password PASS] [--dpi N]
//!
//! Prints a short inspection summary. With `--dpi`, it also renders
//! page 1 at that resolution and reports the pixel dimensions and how
//! many pixels are not white. Exit code is the runtime taxonomy exit
//! code of any engine error (for example 4 for a password problem).

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;

use mpdfu_engine::{PdfEngine, RenderOptions};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            match err.downcast::<mpdfu_runtime::MpdfuError>() {
                Ok(engine_err) => ExitCode::from(engine_err.exit_code()),
                Err(other) => {
                    eprintln!("{other}");
                    ExitCode::from(9)
                }
            }
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut path: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut dpi: Option<f64> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--password" => {
                password = args.next();
            }
            "--dpi" => {
                let value = args.next().ok_or("missing value for --dpi")?;
                dpi = Some(value.parse::<f64>()?);
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option {other}").into());
            }
            other => {
                path = Some(PathBuf::from(other));
            }
        }
    }

    let Some(path) = path else {
        return Err("usage: inspect <path-to-pdf> [--password PASS] [--dpi N]".into());
    };

    let engine = PdfEngine::new();
    let document = engine.open(&path, password.as_deref())?;
    let info = document.inspect();
    println!("pages: {}", info.page_count);
    println!("pdf_version: {}", info.pdf_version);
    println!("encrypted: {}", info.encryption.encrypted);
    println!("linearized: {}", info.linearized);
    println!("tagged: {}", info.tagged);
    println!(
        "title: {}",
        info.metadata.title.as_deref().unwrap_or("(none)")
    );
    for page in &info.pages {
        println!(
            "page {}: {:.0}x{:.0} pt, rotation {} deg, {} annotation(s)",
            page.page_number,
            page.width_points,
            page.height_points,
            page.rotation_degrees,
            page.annotation_count
        );
    }
    println!("outlines: {}", info.outlines.len());
    println!("form_fields: {}", info.form_fields.len());
    println!("embedded_files: {}", info.embedded_files.len());
    println!("has_signatures: {}", info.has_signatures);

    if let Some(dpi) = dpi {
        if info.page_count == 0 {
            println!("render: skipped (no pages)");
        } else {
            let rendered = document.render_page(1, &RenderOptions::new(dpi))?;
            let non_white = rendered
                .rgba8
                .chunks_exact(4)
                .filter(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
                .count();
            println!(
                "render page 1 @ {dpi} dpi: {}x{} px, {non_white} non-white pixel(s)",
                rendered.width_px, rendered.height_px
            );
        }
    }
    Ok(())
}
