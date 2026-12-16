//! Local file logging with rotation, redaction, and diagnostics export.
//!
//! [`Logger`] appends structured operational events (operation, duration,
//! outcome, exit code, plus arbitrary fields) to a file in the log
//! directory. The file rotates by size: when the current file would
//! exceed `max_bytes` (default 1 MiB) it is shifted into the `.1`, `.2`, …
//! chain, keeping at most `max_files` files (default 3).
//!
//! **Redaction.** Everything written passes through a [`Redactor`] first:
//!
//! - fields whose key looks sensitive (`password`, `passphrase`, `secret`,
//!   `token`, `key`, …) or document-like (`text`, `content`, `preview`,
//!   `preview`-style keys, …) are replaced with `<redacted>` in full;
//! - `-----BEGIN …-----` private-key blocks become `<redacted-key>`;
//! - absolute paths that are not under an allowed root become
//!   `<redacted-path>` (config/log/temp roots are allowed by default);
//! - control characters (including newlines) are flattened so no event
//!   can forge extra log lines.
//!
//! **Diagnostics.** [`export_diagnostics`] (and [`Logger::export_to`])
//! copy log files to a user-chosen local directory. This is a plain file
//! copy — no network, telemetry, or remote code exists in this module or
//! anywhere in the crate.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{MpdfuError, Result};

/// Default rotation cap for the current log file (1 MiB).
pub const DEFAULT_MAX_LOG_BYTES: u64 = 1024 * 1024;
/// Default number of log files kept (current + rotated).
pub const DEFAULT_MAX_LOG_FILES: usize = 3;
/// Default log file base name; rotated copies are `<name>.1`, `<name>.2`, …
pub const LOG_FILE_NAME: &str = "mpdfu.log";

/// Outcome recorded on an operational event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The operation finished successfully.
    Success,
    /// The operation failed.
    Failure,
    /// The operation was cancelled.
    Cancelled,
}

impl Outcome {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Cancelled => "cancelled",
        }
    }
}

/// One structured operational event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    operation: String,
    duration: Duration,
    outcome: Outcome,
    code: u8,
    fields: Vec<(String, String)>,
}

impl Event {
    /// An event for `operation` with its duration, outcome, and exit code.
    #[must_use]
    pub fn new(
        operation: impl Into<String>,
        duration: Duration,
        outcome: Outcome,
        code: u8,
    ) -> Self {
        Self {
            operation: operation.into(),
            duration,
            outcome,
            code,
            fields: Vec::new(),
        }
    }

    /// Attach one extra field (redacted before it is written).
    #[must_use]
    pub fn field(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.fields.push((key.into(), value.into()));
        self
    }
}

/// Redaction rules applied to every value written to a log file.
///
/// Build with [`Redactor::with_allowed_roots`] to permit specific path
/// roots (the config, log, and temp directories) to appear verbatim;
/// everything else that looks like an absolute path is replaced.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    allowed_roots: Vec<PathBuf>,
}

/// Field keys whose values are replaced wholesale (secret material).
const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passphrase",
    "secret",
    "token",
    "credential",
    "passcode",
    "private",
    "seed",
    "key",
];

/// Field keys whose values hold document text and must never be logged.
const DOCUMENT_KEYS: &[&str] = &[
    "text", "content", "preview", "snippet", "excerpt", "body", "document",
];

impl Redactor {
    /// A redactor that allows no paths through unredacted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A redactor that leaves paths under `roots` verbatim.
    #[must_use]
    pub fn with_allowed_roots<I, P>(roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            allowed_roots: roots.into_iter().map(Into::into).collect(),
        }
    }

    /// Allow paths under `root` to appear unredacted.
    pub fn allow_root(&mut self, root: impl Into<PathBuf>) {
        self.allowed_roots.push(root.into());
    }

    /// Redact one field value according to its key and the path rules.
    #[must_use]
    pub fn redact_field(&self, key: &str, value: &str) -> String {
        let normalized: String = key
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let sensitive = SENSITIVE_KEYS
            .iter()
            .chain(DOCUMENT_KEYS.iter())
            .any(|marker| normalized.contains(marker));
        if sensitive {
            return "<redacted>".to_owned();
        }
        self.redact_text(value)
    }

    /// Redact free text: private-key blocks, absolute paths outside the
    /// allowed roots, and control characters.
    #[must_use]
    pub fn redact_text(&self, text: &str) -> String {
        let without_keys = redact_pem_blocks(text);
        let without_paths = self.redact_paths(&without_keys);
        sanitize_control_chars(&without_paths)
    }

    fn redact_paths(&self, text: &str) -> String {
        text.split_whitespace()
            .map(|token| {
                let bare = token.trim_matches(|c: char| {
                    matches!(
                        c,
                        '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';' | ':'
                    )
                });
                if looks_absolute(bare) && !self.is_allowed(bare) {
                    "<redacted-path>".to_owned()
                } else {
                    token.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn is_allowed(&self, path: &str) -> bool {
        let candidate = Path::new(path);
        self.allowed_roots
            .iter()
            .any(|root| candidate.starts_with(root))
    }
}

fn looks_absolute(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn redact_pem_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN") {
        out.push_str(&rest[..start]);
        out.push_str("<redacted-key>");
        let tail = &rest[start..];
        rest = match tail.find("-----END") {
            Some(end) => {
                let after = &tail[end + "-----END".len()..];
                match after.find("-----") {
                    Some(close) => &after[close + "-----".len()..],
                    None => "",
                }
            }
            None => "",
        };
    }
    out.push_str(rest);
    out
}

fn sanitize_control_chars(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Where and how a [`Logger`] writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogConfig {
    /// Directory holding the log files (created on open).
    pub dir: PathBuf,
    /// Base file name, e.g. `mpdfu.log`.
    pub file_name: String,
    /// Rotate before the current file would exceed this many bytes.
    pub max_bytes: u64,
    /// Total number of log files kept (current + rotated); minimum 1.
    pub max_files: usize,
    /// Path roots that may appear unredacted in log lines.
    pub allowed_roots: Vec<PathBuf>,
}

impl LogConfig {
    /// Defaults (1 MiB, 3 files) rooted at `dir`, which is also an
    /// allowed path root.
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            allowed_roots: vec![dir.clone()],
            dir,
            file_name: LOG_FILE_NAME.to_owned(),
            max_bytes: DEFAULT_MAX_LOG_BYTES,
            max_files: DEFAULT_MAX_LOG_FILES,
        }
    }
}

/// Thread-safe local file logger.
///
/// Cheap to clone: clones share the same file through an internal lock,
/// so any number of threads can record events concurrently.
#[derive(Debug, Clone)]
pub struct Logger {
    path: PathBuf,
    file_name: String,
    inner: Arc<Mutex<LoggerState>>,
}

#[derive(Debug)]
struct LoggerState {
    file: File,
    config: LogConfig,
    redactor: Redactor,
    written: u64,
}

impl Logger {
    /// Open (creating as needed) the log file described by `config`.
    ///
    /// # Errors
    /// - [`MpdfuError::InvalidInput`] when `max_files` is 0.
    /// - [`MpdfuError::Io`] when the directory or file cannot be opened.
    pub fn open(config: LogConfig) -> Result<Self> {
        if config.max_files == 0 {
            return Err(MpdfuError::usage("log max_files must be at least 1"));
        }
        fs::create_dir_all(&config.dir)?;
        let path = config.dir.join(&config.file_name);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata()?.len();
        let redactor = Redactor::with_allowed_roots(config.allowed_roots.clone());
        let file_name = config.file_name.clone();
        Ok(Self {
            path,
            file_name,
            inner: Arc::new(Mutex::new(LoggerState {
                file,
                config,
                redactor,
                written,
            })),
        })
    }

    /// Path of the current log file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one event (redacted, size-checked, rotated if needed) and
    /// flush it to the OS.
    ///
    /// # Errors
    /// Returns an error when the log file cannot be written or rotated.
    pub fn event(&self, event: &Event) -> Result<()> {
        let mut state = self.lock()?;
        let line = state.render(event);
        let line_len = u64::try_from(line.len()).unwrap_or(u64::MAX);
        if state.written > 0 && state.written.saturating_add(line_len) > state.config.max_bytes {
            state.rotate()?;
        }
        state.file.write_all(line.as_bytes())?;
        state.file.flush()?;
        state.written = state.written.saturating_add(line_len);
        Ok(())
    }

    /// Flush pending writes to the OS.
    ///
    /// # Errors
    /// Returns an error when the flush fails.
    pub fn flush(&self) -> Result<()> {
        self.lock()?.file.flush()?;
        Ok(())
    }

    /// Copy this logger's files to `destination` (local disk only).
    ///
    /// # Errors
    /// Returns an error when the files cannot be read or copied.
    pub fn export_to(&self, destination: &Path) -> Result<PathBuf> {
        let source = self.path.parent().unwrap_or_else(|| Path::new("."));
        copy_log_files(source, &self.file_name, destination)
    }

    fn lock(&self) -> Result<MutexGuard<'_, LoggerState>> {
        self.inner
            .lock()
            .map_err(|_| MpdfuError::internal("log file lock was poisoned"))
    }
}

impl LoggerState {
    fn render(&self, event: &Event) -> String {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        let operation = quote(&self.redactor.redact_text(&event.operation));
        let mut line = format!(
            "ts_ms={ts_ms} op={operation} duration_ms={} outcome={} code={}",
            event.duration.as_millis(),
            event.outcome.as_str(),
            event.code,
        );
        for (key, value) in &event.fields {
            let key: String = key
                .chars()
                .map(|c| if c.is_whitespace() { '_' } else { c })
                .collect();
            let value = self.redactor.redact_field(&key, value);
            line.push(' ');
            line.push_str(&key);
            line.push('=');
            line.push_str(&quote(&value));
        }
        line.push('\n');
        line
    }

    fn rotate(&mut self) -> io::Result<()> {
        let dir = &self.config.dir;
        let base = &self.config.file_name;
        if self.config.max_files <= 1 {
            remove_if_exists(&dir.join(base))?;
        } else {
            remove_if_exists(&dir.join(format!("{base}.{}", self.config.max_files - 1)))?;
            for index in (1..self.config.max_files - 1).rev() {
                rename_if_exists(
                    &dir.join(format!("{base}.{index}")),
                    &dir.join(format!("{base}.{}", index + 1)),
                )?;
            }
            rename_if_exists(&dir.join(base), &dir.join(format!("{base}.1")))?;
        }
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(base))?;
        self.written = 0;
        Ok(())
    }
}

fn quote(value: &str) -> String {
    if value.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn rename_if_exists(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// Initialise the process-wide logger in the environment log directory
/// (see [`crate::config::log_dir`]).
///
/// The first successful call wins; later calls are no-ops. Tests and
/// embedders should prefer [`Logger::open`] with an explicit
/// [`LogConfig`] instead of the global.
///
/// # Errors
/// Returns an error when the log directory or file cannot be opened.
pub fn init() -> Result<()> {
    if GLOBAL.get().is_some() {
        return Ok(());
    }
    let logger = Logger::open(LogConfig::in_dir(crate::config::log_dir()))?;
    let _ = GLOBAL.set(logger);
    Ok(())
}

/// The process-wide logger, if [`init`] has run.
#[must_use]
pub fn global() -> Option<&'static Logger> {
    GLOBAL.get()
}

/// Record `event` on the process-wide logger; a no-op until [`init`] runs.
///
/// # Errors
/// Returns an error when the event cannot be written.
pub fn record(event: &Event) -> Result<()> {
    match GLOBAL.get() {
        Some(logger) => logger.event(event),
        None => Ok(()),
    }
}

/// Copy every log file in `source_dir` (files starting with
/// [`LOG_FILE_NAME`]) into `destination`.
///
/// This is a local file copy for user-initiated diagnostics; it performs
/// no network access. `destination` is created if needed and existing
/// files with the same names are replaced.
///
/// # Errors
/// Returns an error when the source directory cannot be read (exit `3`)
/// or a file cannot be copied.
pub fn export_diagnostics(source_dir: &Path, destination: &Path) -> Result<PathBuf> {
    copy_log_files(source_dir, LOG_FILE_NAME, destination)
}

fn copy_log_files(source_dir: &Path, prefix: &str, destination: &Path) -> Result<PathBuf> {
    fs::create_dir_all(destination)?;
    let entries = fs::read_dir(source_dir).map_err(|err| MpdfuError::input_io(source_dir, &err))?;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(prefix) {
            continue;
        }
        fs::copy(entry.path(), destination.join(name))?;
    }
    Ok(destination.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{Event, LOG_FILE_NAME, LogConfig, Logger, Outcome, Redactor, export_diagnostics};
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    fn read_log(logger: &Logger) -> String {
        fs::read_to_string(logger.path()).unwrap_or_default()
    }

    fn count_log_files(dir: &std::path::Path) -> usize {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(LOG_FILE_NAME)
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn events_are_written_and_flushed() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let logger = Logger::open(LogConfig::in_dir(dir.path()))?;
        let event = Event::new("merge", Duration::from_millis(12), Outcome::Success, 0)
            .field("inputs", "3");
        logger.event(&event)?;
        logger.flush()?;

        let text = read_log(&logger);
        assert!(text.contains("op=merge"));
        assert!(text.contains("duration_ms=12"));
        assert!(text.contains("outcome=success"));
        assert!(text.contains("code=0"));
        assert!(text.contains("inputs=3"));
        Ok(())
    }

    #[test]
    fn rotation_caps_size_and_file_count() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut config = LogConfig::in_dir(dir.path());
        config.max_bytes = 500;
        config.max_files = 3;
        let logger = Logger::open(config)?;

        for index in 0..30 {
            let operation = if index == 0 {
                "first-event-sentinel".to_owned()
            } else {
                format!("op{index}")
            };
            let event = Event::new(operation, Duration::from_millis(1), Outcome::Success, 0)
                .field("note", "x".repeat(200));
            logger.event(&event)?;
        }

        let files = count_log_files(dir.path());
        assert!(
            (2..=3).contains(&files),
            "rotation expected, got {files} files"
        );

        let mut first_seen = false;
        for entry in fs::read_dir(dir.path())? {
            let entry = entry?;
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with(LOG_FILE_NAME)
            {
                continue;
            }
            let bytes = fs::read(entry.path())?;
            assert!(
                bytes.len() <= 500,
                "{} exceeds cap: {} bytes",
                entry.file_name().to_string_lossy(),
                bytes.len()
            );
            let text = String::from_utf8_lossy(&bytes);
            if text.contains("first-event-sentinel") {
                first_seen = true;
            }
        }
        assert!(!first_seen, "oldest event must rotate out of the chain");
        Ok(())
    }

    #[test]
    fn single_file_mode_keeps_only_the_current_log()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut config = LogConfig::in_dir(dir.path());
        config.max_bytes = 100;
        config.max_files = 1;
        let logger = Logger::open(config)?;
        for index in 0..10 {
            logger.event(&Event::new(
                format!("op{index}"),
                Duration::from_millis(1),
                Outcome::Success,
                0,
            ))?;
        }
        assert_eq!(count_log_files(dir.path()), 1);
        Ok(())
    }

    #[test]
    fn redaction_removes_sentinel_secrets() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let logger = Logger::open(LogConfig::in_dir(dir.path()))?;

        let allowed = dir.path().join("mpdfu.log");
        let event = Event::new(
            "redact-check",
            Duration::from_millis(1),
            Outcome::Success,
            0,
        )
        .field("password", "SENTINEL-PASSWORD-9f3a")
        .field("preview", "SENTINEL-DOC-TEXT")
        .field(
            "note",
            "material -----BEGIN PRIVATE KEY-----SENTINEL-KEY-----END PRIVATE KEY----- done",
        )
        .field("found", "/elsewhere/SENTINEL-PATH.pdf")
        .field("kept", allowed.display().to_string());
        logger.event(&event)?;

        let text = read_log(&logger);
        assert!(!text.contains("SENTINEL-PASSWORD-9f3a"), "password leaked");
        assert!(!text.contains("SENTINEL-DOC-TEXT"), "document text leaked");
        assert!(!text.contains("SENTINEL-KEY"), "private key leaked");
        assert!(!text.contains("SENTINEL-PATH"), "unrelated path leaked");
        assert!(text.contains("<redacted>"));
        assert!(text.contains("<redacted-key>"));
        assert!(text.contains("<redacted-path>"));
        assert!(
            text.contains(&allowed.display().to_string()),
            "allowed root path must survive redaction"
        );
        Ok(())
    }

    #[test]
    fn control_chars_cannot_forge_extra_log_lines()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let logger = Logger::open(LogConfig::in_dir(dir.path()))?;

        for index in 0..3 {
            let event = Event::new("op", Duration::from_millis(1), Outcome::Success, 0)
                .field("note", format!("line{index}\nforged-line-{index}\r\n"));
            logger.event(&event)?;
        }

        let text = read_log(&logger);
        let lines = text.lines().count();
        assert_eq!(lines, 3, "one event must produce exactly one line");
        assert!(
            !text.contains("forged-line-0\n"),
            "newline must be flattened"
        );
        Ok(())
    }

    #[test]
    fn threads_record_concurrently() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let logger = Arc::new(Logger::open(LogConfig::in_dir(dir.path()))?);

        let mut handles = Vec::new();
        for thread_id in 0..4u32 {
            let logger = Arc::clone(&logger);
            handles.push(std::thread::spawn(move || {
                for index in 0..25u32 {
                    let event = Event::new("worker", Duration::from_millis(1), Outcome::Success, 0)
                        .field("thread", thread_id.to_string())
                        .field("index", index.to_string());
                    logger.event(&event)?;
                }
                Ok::<(), crate::MpdfuError>(())
            }));
        }
        for handle in handles {
            handle.join().map_err(|_| "worker thread panicked")??;
        }

        let text = read_log(&logger);
        assert_eq!(text.lines().count(), 100, "every event must be recorded");
        Ok(())
    }

    #[test]
    fn diagnostics_export_copies_logs_locally()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let log_dir = tempfile::tempdir()?;
        let export_dir = tempfile::tempdir()?;
        let logger = Logger::open(LogConfig::in_dir(log_dir.path()))?;
        logger.event(&Event::new(
            "export-me",
            Duration::from_millis(1),
            Outcome::Success,
            0,
        ))?;

        let copied = logger.export_to(export_dir.path())?;
        assert_eq!(copied, export_dir.path());
        let text = fs::read_to_string(export_dir.path().join(LOG_FILE_NAME))?;
        assert!(text.contains("op=export-me"));

        // The free-standing helper copies from an explicit source dir too.
        let second = export_dir.path().join("nested");
        let copied = export_diagnostics(log_dir.path(), &second)?;
        assert_eq!(copied, second);
        assert!(second.join(LOG_FILE_NAME).is_file());
        Ok(())
    }

    #[test]
    fn zero_file_limit_is_rejected_as_usage() {
        let mut config = LogConfig::in_dir(".");
        config.max_files = 0;
        let result = Logger::open(config);
        assert!(result.is_err());
        if let Err(err) = result {
            assert_eq!(err.exit_code(), 2);
        }
    }

    #[test]
    fn redactor_handles_pem_edges_and_control_text() {
        let redactor = Redactor::new();

        // A block without an end marker drops everything after BEGIN.
        let out = redactor.redact_text("before -----BEGIN PRIVATE KEY-----SENTINEL");
        assert!(out.starts_with("before <redacted-key>"));
        assert!(!out.contains("SENTINEL"));

        // Balanced markers keep the trailing text.
        let out = redactor.redact_text("a -----BEGIN X-----inside-----END X----- b");
        assert_eq!(out, "a <redacted-key> b");

        // Control characters (including newline/tab) are flattened.
        let out = redactor.redact_text("one\ntwo\tthree");
        assert_eq!(out, "one two three");

        // Sensitive keys redact regardless of value shape.
        assert_eq!(
            redactor.redact_field("passphrase", "anything"),
            "<redacted>"
        );
        assert_eq!(
            redactor.redact_field("private_key", "anything"),
            "<redacted>"
        );
        assert_eq!(redactor.redact_field("page_text", "anything"), "<redacted>");
        // Benign keys fall through to the text rules.
        assert_eq!(redactor.redact_field("count", "17"), "17");
    }
}
