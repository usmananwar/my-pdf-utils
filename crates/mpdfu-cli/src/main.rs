//! `mpdfu` binary entry point. All logic lives in the library so it can be
//! tested without spawning a process.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (code, output) = mpdfu_cli::execute(&args);
    if code == 0 {
        print!("{output}");
    } else {
        eprint!("{output}");
    }
    ExitCode::from(code)
}
