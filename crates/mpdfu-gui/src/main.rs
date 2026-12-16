//! `my-pdf-utils` binary entry point.
//!
//! `--smoke-exit`, `--help`, and `--version` are handled before any window
//! is created, so the binary is safe to launch in headless CI.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{}", mpdfu_gui::help_text());
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("{}", mpdfu_gui::version_string());
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|arg| arg == "--smoke-exit") {
        println!("{}", mpdfu_gui::smoke_message());
        return ExitCode::SUCCESS;
    }
    match mpdfu_gui::run_gui() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("my-pdf-utils: failed to start GUI: {err}");
            ExitCode::FAILURE
        }
    }
}
