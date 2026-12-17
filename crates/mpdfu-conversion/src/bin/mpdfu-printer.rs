//! `mpdfu-printer`: headless virtual-printer helper.
//!
//! The OS spoolers invoke this binary with one finished print job:
//!
//! - CUPS (macOS/Linux) backends call it with the standard backend
//!   arguments (`--cups-backend job-id user title copies
//!   options [file]`); job data arrives in the named file or on stdin.
//! - The Windows watcher mode (`--watch-dir`) polls the spool folder
//!   the print queue writes into and processes each stable file.
//! - Manual/scripted use passes a job file (or `-`/stdin) plus options.
//!
//! It never uses the network and never spawns a shell: spooler-supplied
//! titles and options are parsed as data only. Exit codes follow the
//! shared runtime taxonomy (0 success, 2 usage, 3 missing input,
//! 5 unsupported/corrupt job, 9 internal/I/O).

use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use mpdfu_conversion::printer::{
    self, ColorMode, JobFormat, Orientation, PrintJobOptions, PrintScaling, PrinterPaper,
};
use mpdfu_runtime::{MpdfuError, Result};

const HELP: &str = "\
mpdfu-printer - headless virtual PDF printer helper (offline)

Usage:
  mpdfu-printer [OPTIONS] [INPUT]
  mpdfu-printer --cups-backend [OPTIONS] <job-id> <user> <title> <copies> <options> [file]
  mpdfu-printer --watch-dir <DIR> [--once] [--out-dir <DIR>] [--interval-ms <N>] [--stable-polls <N>]

INPUT is a PDF or plain-text print job file, '-' for stdin, or omitted
to read the job from stdin (CUPS backend protocol).

Options:
  --out-dir <DIR>        Output folder (default: $MPDFU_PRINT_OUTPUT_DIR or
                         ~/Documents/my-pdf-utils/printed)
  --title <TEXT>         Job title used for the output file name
  --paper <SIZE>         Letter, Legal, A4, A3, Tabloid, Executive,
                         11x17, or an explicit size such as 210x297mm
  --media <SIZE>         Alias of --paper (CUPS spelling)
  --orientation <VALUE>  portrait, landscape, reverse-portrait,
                         reverse-landscape (or IPP codes 3-6)
  --scale <PERCENT>      Scale percent 10-400, or 'fit' for fit-to-page
  --fit-to-page          Scale each page to fit the requested sheet
  --color <MODE>         color, grayscale, or monochrome
  --colour <MODE>        Alias of --color
  --color-model <MODE>   Alias of --color (CUPS spelling)
  --copies <N>           Number of copies (1-999)
  --format <FORMAT>      auto (default), pdf, text, or postscript
  --options <TEXT>       Spooler-style options, e.g.
                         'media=A4 orientation=landscape ColorModel=Gray'
  --user <NAME>          Submitting user (recorded, otherwise unused)
  --job-id <ID>          Spooler job id (recorded, otherwise unused)
  --watch-dir <DIR>       Poll a spool folder and process stable jobs
  --once                 With --watch-dir: run one pass and exit (for
                         scripts and smoke tests)
  --interval-ms <N>       Watch poll interval in milliseconds (default 500)
  --stable-polls <N>      Unchanged polls before a spool file is processed
  -h, --help             Show this help and exit 0
  -V, --version          Show version and exit 0

Exit codes: 0 success, 2 usage, 3 missing input, 4 password required,
5 unsupported/corrupt job, 6 output collision, 9 internal/I/O error.
";

struct Cli {
    options: PrintJobOptions,
    out_dir: Option<PathBuf>,
    input: Option<PathBuf>,
    cups_args: Option<Vec<String>>,
    watch_dir: Option<PathBuf>,
    watch_once: bool,
    interval_ms: u64,
    stable_polls: usize,
}

fn usage_err(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

/// How a flag token matched: bare `--flag` (value is the next argv
/// token) or inline `--flag=value`.
enum FlagHit<'a> {
    /// Bare flag; the value is the next argv token.
    Bare,
    /// Inline `--flag=value` spelling.
    Inline(&'a str),
}

/// Match `token` against flag spellings.
fn flag_match<'a>(token: &'a str, flags: &[&str]) -> Option<FlagHit<'a>> {
    for flag in flags {
        if token == *flag {
            return Some(FlagHit::Bare);
        }
        if let Some(value) = token.strip_prefix(&format!("{flag}=")) {
            return Some(FlagHit::Inline(value));
        }
    }
    None
}

fn flag_value(
    args: &[OsString],
    index: &mut usize,
    hit: &FlagHit<'_>,
    flag: &str,
) -> Result<String> {
    if let FlagHit::Inline(value) = hit {
        return Ok((*value).to_owned());
    }
    *index += 1;
    args.get(*index)
        .map(|value| value.to_string_lossy().into_owned())
        .ok_or_else(|| usage_err(format!("option {flag} needs a value")))
}

fn parse_number<T>(value: &str, flag: &str) -> Result<T>
where
    T: std::str::FromStr,
{
    value
        .parse::<T>()
        .map_err(|_| usage_err(format!("{flag} '{value}' is not a whole number")))
}

fn truncate_token(token: &str) -> String {
    let shortened: String = token.chars().take(64).collect();
    if shortened.chars().count() < token.chars().count() {
        format!("{shortened}...")
    } else {
        shortened
    }
}

/// `--options` supplies defaults without clobbering explicit flags that
/// were already parsed (a later explicit flag still overwrites).
fn merge_option_defaults(current: &mut PrintJobOptions, parsed: PrintJobOptions) {
    if current.paper.is_none() {
        current.paper = parsed.paper;
    }
    if current.orientation.is_none() {
        current.orientation = parsed.orientation;
    }
    if current.scaling.is_identity() {
        current.scaling = parsed.scaling;
    }
    if current.color == ColorMode::Color {
        current.color = parsed.color;
    }
    if current.copies == 1 {
        current.copies = parsed.copies;
    }
    if current.title.is_none() {
        current.title = parsed.title;
    }
    if current.user.is_none() {
        current.user = parsed.user;
    }
    if current.job_id.is_none() {
        current.job_id = parsed.job_id;
    }
    if current.format_hint.is_none() {
        current.format_hint = parsed.format_hint;
    }
}

enum ParseOutcome {
    Cli(Box<Cli>),
    Exit(u8),
}

#[allow(
    clippy::too_many_lines,
    reason = "the flat spooler flag table is clearer as one dispatch loop"
)]
fn parse_cli(args: &[OsString]) -> Result<ParseOutcome> {
    let mut cli = Cli {
        options: PrintJobOptions::default(),
        out_dir: None,
        input: None,
        cups_args: None,
        watch_dir: None,
        watch_once: false,
        interval_ms: 500,
        stable_polls: 3,
    };
    let mut seen_separator = false;
    let mut index = 0;
    while index < args.len() {
        let token_os = &args[index];
        let token = token_os.to_string_lossy().into_owned();
        if !seen_separator && token == "--cups-backend" {
            let rest: Vec<String> = args[index + 1..]
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect();
            cli.cups_args = Some(rest);
            break;
        }
        if !seen_separator && token == "--" {
            seen_separator = true;
            index += 1;
            continue;
        }
        if !seen_separator && (token == "-h" || token == "--help") {
            print!("{HELP}");
            return Ok(ParseOutcome::Exit(0));
        }
        if !seen_separator && (token == "-V" || token == "--version") {
            println!("mpdfu-printer {}", env!("CARGO_PKG_VERSION"));
            return Ok(ParseOutcome::Exit(0));
        }
        if seen_separator {
            if cli.input.is_some() {
                return Err(usage_err(format!(
                    "unexpected extra input '{}': the printer helper processes one job at a time",
                    truncate_token(&token)
                )));
            }
            cli.input = Some(PathBuf::from(token_os.clone()));
            index += 1;
            continue;
        }
        if let Some(hit) = flag_match(&token, &["--out-dir"]) {
            cli.out_dir = Some(PathBuf::from(flag_value(
                args,
                &mut index,
                &hit,
                "--out-dir",
            )?));
        } else if let Some(hit) = flag_match(&token, &["--title"]) {
            cli.options.title = Some(flag_value(args, &mut index, &hit, "--title")?);
        } else if let Some(hit) = flag_match(&token, &["--paper", "--media"]) {
            let value = flag_value(args, &mut index, &hit, "--paper")?;
            cli.options.paper = Some(PrinterPaper::parse(&value)?);
        } else if let Some(hit) = flag_match(&token, &["--orientation"]) {
            let value = flag_value(args, &mut index, &hit, "--orientation")?;
            cli.options.orientation = Some(Orientation::parse(&value)?);
        } else if let Some(hit) = flag_match(&token, &["--color", "--colour", "--color-model"]) {
            let value = flag_value(args, &mut index, &hit, "--color")?;
            cli.options.color = ColorMode::parse(&value)?;
        } else if let Some(hit) = flag_match(&token, &["--scale"]) {
            let value = flag_value(args, &mut index, &hit, "--scale")?;
            if value.eq_ignore_ascii_case("fit") {
                cli.options.scaling = PrintScaling::FitToPage;
            } else {
                let percent: f64 = value.parse().map_err(|_| {
                    usage_err(format!(
                        "print scaling '{value}' is not a number: use a percentage such as 90, or 'fit'"
                    ))
                })?;
                cli.options.scaling = PrintScaling::Percent(percent);
            }
        } else if token == "--fit-to-page" {
            cli.options.scaling = PrintScaling::FitToPage;
        } else if let Some(hit) = flag_match(&token, &["--copies"]) {
            let value = flag_value(args, &mut index, &hit, "--copies")?;
            cli.options.copies = parse_number(&value, "--copies")?;
        } else if let Some(hit) = flag_match(&token, &["--format"]) {
            let value = flag_value(args, &mut index, &hit, "--format")?;
            cli.options.format_hint = JobFormat::parse(&value)?;
        } else if let Some(hit) = flag_match(&token, &["--user"]) {
            cli.options.user = Some(flag_value(args, &mut index, &hit, "--user")?);
        } else if let Some(hit) = flag_match(&token, &["--job-id"]) {
            cli.options.job_id = Some(flag_value(args, &mut index, &hit, "--job-id")?);
        } else if let Some(hit) = flag_match(&token, &["--options"]) {
            let value = flag_value(args, &mut index, &hit, "--options")?;
            let parsed = printer::parse_print_options(&value)?;
            for warning in parsed.warnings {
                eprintln!("mpdfu-printer: warning: {warning}");
            }
            merge_option_defaults(&mut cli.options, parsed.options);
        } else if let Some(hit) = flag_match(&token, &["--watch-dir"]) {
            let value = flag_value(args, &mut index, &hit, "--watch-dir")?;
            cli.watch_dir = Some(PathBuf::from(value));
        } else if token == "--once" {
            cli.watch_once = true;
        } else if let Some(hit) = flag_match(&token, &["--interval-ms"]) {
            let value = flag_value(args, &mut index, &hit, "--interval-ms")?;
            cli.interval_ms = parse_number(&value, "--interval-ms")?;
        } else if let Some(hit) = flag_match(&token, &["--stable-polls"]) {
            let value = flag_value(args, &mut index, &hit, "--stable-polls")?;
            cli.stable_polls = parse_number(&value, "--stable-polls")?;
        } else if token.starts_with('-') && token != "-" {
            return Err(usage_err(format!(
                "unknown option '{}': run 'mpdfu-printer --help' for the supported options",
                truncate_token(&token)
            )));
        } else {
            if cli.input.is_some() {
                return Err(usage_err(format!(
                    "unexpected extra input '{}': the printer helper processes one job at a time",
                    truncate_token(&token)
                )));
            }
            cli.input = Some(PathBuf::from(token_os.clone()));
        }
        index += 1;
    }
    cli.options.validate()?;
    if cli.interval_ms == 0 {
        return Err(usage_err("--interval-ms must be at least 1"));
    }
    if cli.stable_polls == 0 {
        return Err(usage_err("--stable-polls must be at least 1"));
    }
    if cli.watch_once && cli.watch_dir.is_none() {
        return Err(usage_err("--once is only valid with --watch-dir"));
    }
    Ok(ParseOutcome::Cli(Box::new(cli)))
}

fn report_success(outcome: &printer::PrintJobOutcome) {
    for output in &outcome.outputs {
        println!(
            "mpdfu-printer: wrote {} ({} page(s), {})",
            output.display(),
            outcome.pages,
            outcome.format.as_str()
        );
    }
    for warning in &outcome.warnings {
        eprintln!("mpdfu-printer: warning: {warning}");
    }
}

fn read_stdin_job(options: &PrintJobOptions, out_dir: &Path) -> Result<printer::PrintJobOutcome> {
    let stdin = io::stdin();
    let mut handle = stdin.lock();
    printer::process_job_reader(&mut handle, options, out_dir)
}

fn run_watch(cli: &Cli, out_dir: &Path) -> Result<()> {
    let Some(spool) = &cli.watch_dir else {
        return Err(usage_err("--watch-dir needs a spool directory"));
    };
    std::fs::create_dir_all(spool).map_err(MpdfuError::Io)?;
    let mut seen: HashMap<PathBuf, (u64, Option<SystemTime>, usize)> = HashMap::new();
    let mut failed: HashSet<(PathBuf, u64, Option<SystemTime>)> = HashSet::new();
    loop {
        let mut files: Vec<PathBuf> = Vec::new();
        match std::fs::read_dir(spool) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let is_file = entry
                        .file_type()
                        .map(|kind| kind.is_file())
                        .unwrap_or(false);
                    let hidden = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with('.'));
                    if is_file && !hidden {
                        files.push(path);
                    }
                }
            }
            Err(err) => {
                eprintln!(
                    "mpdfu-printer: cannot list spool dir {}: {err}",
                    spool.display()
                );
            }
        }
        files.sort();
        seen.retain(|path, _| files.contains(path));
        for file in &files {
            let Ok(metadata) = std::fs::metadata(file) else {
                continue;
            };
            let size = metadata.len();
            let modified = metadata.modified().ok();
            if failed.contains(&(file.clone(), size, modified)) {
                continue;
            }
            let stable = match seen.get(file) {
                Some((prev_size, prev_modified, count))
                    if *prev_size == size && *prev_modified == modified =>
                {
                    count + 1
                }
                _ => 1,
            };
            seen.insert(file.clone(), (size, modified, stable));
            if stable >= cli.stable_polls {
                match printer::process_watch_file(file, &cli.options, out_dir) {
                    Ok(outcome) => {
                        report_success(&outcome);
                        seen.remove(file);
                    }
                    Err(err) => {
                        eprintln!("mpdfu-printer: job {} failed: {err}", file.display());
                        failed.insert((file.clone(), size, modified));
                        seen.remove(file);
                    }
                }
            }
        }
        if cli.watch_once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(cli.interval_ms));
    }
}

/// CUPS-supplied values override helper defaults; explicit helper
/// flags already present in `current` are kept only for fields the
/// spooler did not supply with a non-default value.
fn merge_cups_options(current: &mut PrintJobOptions, cups: PrintJobOptions) {
    if cups.paper.is_some() {
        current.paper = cups.paper;
    }
    if cups.orientation.is_some() {
        current.orientation = cups.orientation;
    }
    if !cups.scaling.is_identity() {
        current.scaling = cups.scaling;
    }
    if cups.color != ColorMode::Color {
        current.color = cups.color;
    }
    current.copies = cups.copies;
    if cups.title.is_some() {
        current.title = cups.title;
    }
    if cups.user.is_some() {
        current.user = cups.user;
    }
    if cups.job_id.is_some() {
        current.job_id = cups.job_id;
    }
    if cups.format_hint.is_some() {
        current.format_hint = cups.format_hint;
    }
}

fn run() -> u8 {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let cli = match parse_cli(&args) {
        Ok(ParseOutcome::Exit(code)) => return code,
        Ok(ParseOutcome::Cli(cli)) => cli,
        Err(err) => {
            eprintln!("mpdfu-printer: {err}");
            eprintln!("Run 'mpdfu-printer --help' for usage.");
            return err.exit_code();
        }
    };
    let out_dir = cli
        .out_dir
        .clone()
        .unwrap_or_else(printer::default_output_dir);

    let result: Result<()> = (|| {
        if let Some(cups_args) = &cli.cups_args {
            let (cups_options, source) = printer::options_from_cups_argv(cups_args)?;
            let mut merged = cli.options.clone();
            merge_cups_options(&mut merged, cups_options);
            let outcome = match &source {
                Some(path) if path.as_os_str() != "-" => {
                    printer::process_job_file(path, &merged, &out_dir)?
                }
                _ => read_stdin_job(&merged, &out_dir)?,
            };
            report_success(&outcome);
            return Ok(());
        }
        if cli.watch_dir.is_some() {
            return run_watch(&cli, &out_dir);
        }
        match &cli.input {
            Some(path) if path.as_os_str() == "-" => {
                let outcome = read_stdin_job(&cli.options, &out_dir)?;
                report_success(&outcome);
            }
            Some(path) => {
                let outcome = printer::process_job_file(path, &cli.options, &out_dir)?;
                report_success(&outcome);
            }
            None => {
                if io::stdin().is_terminal() {
                    eprint!("{HELP}");
                    return Err(usage_err(
                        "no print job was supplied: pass a job file, '-' to read stdin, or use --cups-backend/--watch-dir",
                    ));
                }
                let outcome = read_stdin_job(&cli.options, &out_dir)?;
                report_success(&outcome);
            }
        }
        Ok(())
    })();

    match result {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("mpdfu-printer: {err}");
            err.exit_code()
        }
    }
}

fn main() -> ExitCode {
    ExitCode::from(run())
}

#[cfg(test)]
mod tests {
    // The integration tests in tests/printer.rs exercise the binary
    // end to end; the help text contract is checked there too.
    #[test]
    fn help_text_mentions_exit_codes() {
        assert!(super::HELP.contains("Exit codes"));
        assert!(super::HELP.contains("--cups-backend"));
        assert!(super::HELP.contains("--watch-dir"));
    }
}
