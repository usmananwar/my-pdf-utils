//! `mpdfu` binary entry point. All logic lives in the library so it
//! can be tested without spawning a process; this file only wires the
//! real process environment, stdin, stdout, and stderr into it.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let stdin_is_tty = std::io::stdin().is_terminal();
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let env_lookup = |key: &str| std::env::var(key).ok();
    let code = mpdfu_cli::run_io(
        &args,
        &env_lookup,
        &mut stdin,
        stdin_is_tty,
        &mut stdout,
        &mut stderr,
    );
    let _ = stdout.flush();
    let _ = stderr.flush();
    ExitCode::from(code)
}
