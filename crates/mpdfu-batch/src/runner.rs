//! Item execution: local subprocess runner plus a deterministic test seam.
//!
//! The production executor launches the **local** `mpdfu` executable with an
//! explicit argv (never a shell, never a command string). It reads the
//! child's `--json` envelope to classify the outcome and collects the files
//! the child wrote into a per-item staging directory. Cancellation is
//! cooperative: the engine flips a [`CancelFlag`], the runner notices it
//! while polling `try_wait` (roughly every 50 ms), kills the child, and
//! acknowledges immediately. No network, shell, or interpolation of user
//! content into a command string is involved.

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, Result};

use crate::report::redact;
use crate::spec::{BatchItem, BatchJobSpec, ItemStatus};

/// Poll interval while a child runs. Short enough for the one-second cancel
/// acknowledgement budget and the once-per-second progress cadence.
pub const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Maximum characters copied from a child error into a report or log line.
pub const MAX_ERROR_CHARS: usize = 2000;

/// Cooperative cancellation state shared by the engine and the runner.
#[derive(Debug, Clone)]
pub struct CancelFlag {
    requested: Arc<AtomicBool>,
    acknowledged: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelFlag {
    /// An unrequested cancellation flag.
    #[must_use]
    pub fn new() -> Self {
        Self {
            requested: Arc::new(AtomicBool::new(false)),
            acknowledged: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether cancellation has been requested.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }

    /// Request cancellation. Repeated requests have no additional effect.
    pub fn request(&self) {
        self.requested.store(true, Ordering::Relaxed);
    }

    /// Whether a runner has acknowledged the request and stopped its child.
    #[must_use]
    pub fn is_acknowledged(&self) -> bool {
        self.acknowledged.load(Ordering::Relaxed)
    }

    /// Acknowledge a cancellation request after stopping all child work.
    pub fn acknowledge(&self) {
        self.acknowledged.store(true, Ordering::Relaxed);
    }

    /// Ask the optional cancel-file watcher to exit at the end of a run.
    /// This is an internal shutdown signal, not a user cancellation.
    pub fn stop_watcher(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Whether the watcher has been asked to shut down.
    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Relaxed)
    }
}

/// Global options handed to one child process.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean mirrors one independent global CLI flag"
)]
#[derive(Debug, Clone)]
pub struct ChildGlobals {
    /// Replace an existing staged target (staging is per item, so this is
    /// normally unnecessary but mirrors the user's choice).
    pub overwrite: bool,
    /// Pass `--dry-run` to the child.
    pub dry_run: bool,
    /// Pass `--deterministic` to the child.
    pub deterministic: bool,
    /// Pass `--quiet` to the child (its stdout is consumed by the runner).
    pub quiet: bool,
    /// Document password, forwarded as an environment variable, never argv.
    pub password: Option<Secret>,
}

impl ChildGlobals {
    /// Build child globals from the job specification and a resolved secret.
    #[must_use]
    pub fn from_spec(spec: &BatchJobSpec, password: Option<Secret>) -> Self {
        Self {
            overwrite: spec.overwrite,
            dry_run: spec.dry_run,
            deterministic: spec.deterministic,
            quiet: spec.quiet,
            password,
        }
    }
}

/// One item handed to an executor.
#[derive(Debug)]
pub struct ItemRequest<'a> {
    /// The job this item belongs to.
    pub spec: &'a BatchJobSpec,
    /// The item's inputs.
    pub item: &'a BatchItem,
    /// One-based item position.
    pub index: usize,
    /// Total number of items in the job.
    pub total: usize,
    /// Fresh, empty directory where the child must write its outputs.
    pub staging_dir: &'a Path,
    /// Shared global options.
    pub globals: &'a ChildGlobals,
}

/// Result of one executor call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorOutcome {
    /// Outcome status.
    pub status: ItemStatus,
    /// Files the child wrote into the staging directory.
    pub staged_outputs: Vec<PathBuf>,
    /// Redacted error text, when the item did not succeed.
    pub error: Option<String>,
    /// Child exit code, when a child was started.
    pub exit_code: Option<u8>,
}

impl ExecutorOutcome {
    /// A successful outcome with its staged files.
    #[must_use]
    pub fn ok(staged_outputs: Vec<PathBuf>) -> Self {
        Self {
            status: ItemStatus::Ok,
            staged_outputs,
            error: None,
            exit_code: Some(0),
        }
    }

    /// A failed outcome (no staged files are committed).
    #[must_use]
    pub fn failed(error: impl Into<String>, exit_code: Option<u8>) -> Self {
        Self {
            status: ItemStatus::Failed,
            staged_outputs: Vec::new(),
            error: Some(error.into()),
            exit_code,
        }
    }

    /// A cancelled outcome (the runner has removed its partial work).
    #[must_use]
    pub fn cancelled() -> Self {
        Self {
            status: ItemStatus::Cancelled,
            staged_outputs: Vec::new(),
            error: None,
            exit_code: None,
        }
    }

    /// An unsupported-verb outcome with an actionable message.
    #[must_use]
    pub fn unsupported(error: impl Into<String>) -> Self {
        Self {
            status: ItemStatus::Unsupported,
            staged_outputs: Vec::new(),
            error: Some(error.into()),
            exit_code: Some(2),
        }
    }
}

/// Executor seam: the engine depends only on this trait, so headless tests
/// can inject deterministic operations while production uses
/// [`SubprocessExecutor`].
pub trait ItemExecutor: fmt::Debug + Send + Sync {
    /// Execute one item, reporting at least one `tick` while a long child
    /// runs and honouring `cancel` at every poll.
    fn execute(
        &self,
        request: &ItemRequest<'_>,
        cancel: &CancelFlag,
        tick: &mut dyn FnMut(),
    ) -> ExecutorOutcome;
}

/// Resolve the local `mpdfu` executable.
///
/// Precedence: explicit path, `MPDFU_CLI_BIN`, the current executable when it
/// is `mpdfu`, then a sibling `mpdfu`/`mpdfu.exe` (the GUI case). The path
/// must exist as a file; otherwise a clear usage error with the remedy is
/// returned.
///
/// # Errors
/// `usage` (exit `2`) when no existing executable can be found.
pub fn resolve_cli_binary(explicit: Option<&Path>, current_exe: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return require_executable(path);
    }
    if let Ok(value) = std::env::var("MPDFU_CLI_BIN") {
        if !value.trim().is_empty() {
            return require_executable(Path::new(&value));
        }
    }
    if let Some(exe) = current_exe {
        let name = exe
            .file_stem()
            .map_or_else(String::new, |stem| stem.to_string_lossy().to_lowercase());
        if name == "mpdfu" {
            return require_executable(exe);
        }
        if let Some(parent) = exe.parent() {
            for candidate in ["mpdfu", "mpdfu.exe"] {
                let path = parent.join(candidate);
                if path.is_file() {
                    return Ok(path);
                }
            }
        }
    }
    Err(MpdfuError::usage(
        "could not locate the local mpdfu executable; set MPDFU_CLI_BIN to its path \
         or pass --cli-bin (the batch runner never uses the network or a shell)",
    ))
}

fn require_executable(path: &Path) -> Result<PathBuf> {
    if path.is_file() {
        Ok(path.to_path_buf())
    } else {
        Err(MpdfuError::usage(format!(
            "batch CLI executable '{}' does not exist; check --cli-bin or MPDFU_CLI_BIN",
            path.display()
        )))
    }
}

/// Production executor: run one job item as a child `mpdfu` process.
#[derive(Debug, Clone)]
pub struct SubprocessExecutor {
    binary: PathBuf,
    password: Option<Secret>,
}

impl SubprocessExecutor {
    /// Build an executor for `binary`, forwarding `password` via the child
    /// environment (never in argv, logs, or reports).
    #[must_use]
    pub fn new(binary: PathBuf, password: Option<Secret>) -> Self {
        Self { binary, password }
    }

    /// Build the explicit argv for one item.
    ///
    /// The `--` terminator protects dynamic input tokens from being parsed as
    /// flags; every token is a separate argv element, so a file name that
    /// contains spaces, quotes, or shell metacharacters stays plain data.
    #[must_use]
    pub fn build_argv(request: &ItemRequest<'_>) -> Vec<String> {
        let spec = request.spec;
        let mut args: Vec<String> = vec!["--json".to_owned(), "--yes".to_owned()];
        if spec.deterministic {
            args.push("--deterministic".to_owned());
        }
        if spec.dry_run {
            args.push("--dry-run".to_owned());
        }
        if spec.overwrite {
            args.push("--overwrite".to_owned());
        }
        if request.globals.quiet {
            args.push("--quiet".to_owned());
        }
        args.push("--out-dir".to_owned());
        args.push(request.staging_dir.to_string_lossy().into_owned());
        args.push(spec.verb.clone());
        for token in &spec.arg_template {
            if token == "{input}" {
                args.push("--".to_owned());
            }
            args.extend(spec.expand_token(token, request.item, request.index));
        }
        if !spec.arg_template.iter().any(|token| token == "{input}") {
            args.push("--".to_owned());
            for input in &request.item.inputs {
                args.push(input.to_string_lossy().into_owned());
            }
        }
        args
    }

    fn spawn_child(
        &self,
        _request: &ItemRequest<'_>,
        args: &[String],
    ) -> Result<std::process::Child> {
        let mut command = Command::new(&self.binary);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("MPDFU_PASSWORD");
        if let Some(secret) = &self.password {
            // The secret is exposed only at this point of use, and the child
            // receives it through the environment rather than argv.
            if let Ok(text) = std::str::from_utf8(secret.expose()) {
                command.env("MPDFU_PASSWORD", text);
            }
        }
        command.spawn().map_err(|err| {
            MpdfuError::internal(format!(
                "could not start the batch CLI executable '{}': {err}",
                self.binary.display()
            ))
        })
    }

    fn secrets(&self) -> Vec<String> {
        self.password
            .as_ref()
            .and_then(|secret| std::str::from_utf8(secret.expose()).ok())
            .map_or_else(Vec::new, |text| vec![text.to_owned()])
    }
}

impl ItemExecutor for SubprocessExecutor {
    fn execute(
        &self,
        request: &ItemRequest<'_>,
        cancel: &CancelFlag,
        tick: &mut dyn FnMut(),
    ) -> ExecutorOutcome {
        let args = Self::build_argv(request);
        let mut child = match self.spawn_child(request, &args) {
            Ok(child) => child,
            Err(err) => {
                return ExecutorOutcome::failed(redact(&err.to_string(), &self.secrets()), None);
            }
        };

        let stdout_rx = pipe_reader(child.stdout.take());
        let stderr_rx = pipe_reader(child.stderr.take());

        let status: Option<std::process::ExitStatus> = loop {
            if cancel.is_set() {
                let _killed = child.kill();
                let _waited = child.wait();
                cancel.acknowledge();
                return ExecutorOutcome::cancelled();
            }
            match child.try_wait() {
                Ok(Some(exit_status)) => {
                    break Some(exit_status);
                }
                Ok(None) => {}
                Err(err) => {
                    let _killed = child.kill();
                    let _waited = child.wait();
                    return ExecutorOutcome::failed(
                        redact(&format!("child wait failed: {err}"), &self.secrets()),
                        None,
                    );
                }
            }
            tick();
            thread::sleep(POLL_INTERVAL);
        };
        tick();
        let _waited = child.wait();

        let stdout = stdout_rx.recv().unwrap_or_default();
        let stderr = stderr_rx.recv().unwrap_or_default();
        let code = status
            .and_then(|status| status.code())
            .and_then(|value| u8::try_from(value).ok());
        let envelope: serde_json::Value =
            serde_json::from_slice(&stdout).unwrap_or(serde_json::Value::Null);
        let mut staged = staged_outputs(request.staging_dir);
        if staged.is_empty() {
            // Dry runs create no files; the child's envelope carries the
            // planned paths instead.
            staged = envelope
                .get("outputs")
                .and_then(serde_json::Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default();
        }

        if code == Some(0) && envelope.is_object() {
            return ExecutorOutcome::ok(staged);
        }

        let message = error_message(&envelope, &stderr, code, &self.secrets());
        if code == Some(2) && message.contains("not implemented yet") {
            return ExecutorOutcome::unsupported(message);
        }
        ExecutorOutcome::failed(message, code)
    }
}

fn pipe_reader<R: Read + Send + 'static>(reader: Option<R>) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    if let Some(mut reader) = reader {
        let _handle = thread::Builder::new()
            .name("mpdfu-batch-pipe".to_owned())
            .spawn(move || {
                let mut bytes = Vec::new();
                let _read = reader.read_to_end(&mut bytes);
                let _sent = sender.send(bytes);
            });
    } else {
        let _sent = sender.send(Vec::new());
    }
    receiver
}

fn staged_outputs(dir: &Path) -> Vec<PathBuf> {
    let mut outputs = Vec::new();
    collect_files(dir, &mut outputs);
    outputs.sort();
    outputs
}

fn collect_files(dir: &Path, outputs: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, outputs);
        } else if path.is_file() {
            outputs.push(path);
        }
    }
}

fn error_message(
    envelope: &serde_json::Value,
    stderr: &[u8],
    code: Option<u8>,
    secrets: &[String],
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(errors) = envelope.get("errors").and_then(serde_json::Value::as_array) {
        for error in errors {
            if let Some(message) = error.get("message").and_then(serde_json::Value::as_str) {
                parts.push(message.to_owned());
            }
            if let Some(next) = error.get("next_step").and_then(serde_json::Value::as_str) {
                parts.push(format!("Next: {next}"));
            }
        }
    }
    if parts.is_empty() {
        let text = String::from_utf8_lossy(stderr).trim().to_owned();
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        parts.push(match code {
            Some(code) => format!("child exited with status {code} without a structured error"),
            None => "child exited without a structured error".to_owned(),
        });
    }
    let joined = parts.join(" ");
    let bounded: String = joined.chars().take(MAX_ERROR_CHARS).collect();
    redact(&bounded, secrets)
}

/// Test executor driven by a caller-supplied closure. It performs no I/O of
/// its own; the closure writes any files that represent the fake operation
/// into `request.staging_dir`.
#[derive(Clone)]
pub struct MockExecutor<F> {
    run: F,
}

impl<F> MockExecutor<F>
where
    F: Fn(&ItemRequest<'_>, &CancelFlag, &mut dyn FnMut()) -> ExecutorOutcome + Send + Sync,
{
    /// Wrap a deterministic item operation.
    #[must_use]
    pub fn new(run: F) -> Self {
        Self { run }
    }
}

impl<F> fmt::Debug for MockExecutor<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MockExecutor")
    }
}

impl<F> ItemExecutor for MockExecutor<F>
where
    F: Fn(&ItemRequest<'_>, &CancelFlag, &mut dyn FnMut()) -> ExecutorOutcome + Send + Sync,
{
    fn execute(
        &self,
        request: &ItemRequest<'_>,
        cancel: &CancelFlag,
        tick: &mut dyn FnMut(),
    ) -> ExecutorOutcome {
        (self.run)(request, cancel, tick)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CancelFlag, ChildGlobals, ExecutorOutcome, ItemRequest, SubprocessExecutor,
        resolve_cli_binary,
    };
    use crate::spec::{BatchItem, BatchJobSpec, ItemStatus};
    use std::path::Path;

    fn request<'a>(
        spec: &'a BatchJobSpec,
        item: &'a BatchItem,
        staging: &'a Path,
        globals: &'a ChildGlobals,
    ) -> ItemRequest<'a> {
        ItemRequest {
            spec,
            item,
            index: 1,
            total: 1,
            staging_dir: staging,
            globals,
        }
    }

    #[test]
    fn argv_is_explicit_and_never_a_command_string() {
        let mut spec = BatchJobSpec::new("rotate");
        spec.arg_template = vec!["--angle".to_owned(), "90".to_owned(), "{input}".to_owned()];
        spec.deterministic = true;
        let item = BatchItem::single("--weird name; rm -rf.pdf");
        let globals = ChildGlobals::from_spec(&spec, None);
        let args =
            SubprocessExecutor::build_argv(&request(&spec, &item, Path::new("/stage"), &globals));
        assert!(args.contains(&"--json".to_owned()));
        assert!(args.contains(&"--deterministic".to_owned()));
        assert!(args.contains(&"--".to_owned()));
        assert!(args.contains(&"--weird name; rm -rf.pdf".to_owned()));
        assert_eq!(
            args.iter()
                .filter(|token| token.as_str() == "--weird name; rm -rf.pdf")
                .count(),
            1,
            "dynamic input stays one argv element"
        );
    }

    #[test]
    fn explicit_binary_resolution_is_checked() {
        assert!(resolve_cli_binary(Some(Path::new("/definitely/not/here")), None).is_err());
        let dir = tempfile::tempdir();
        if let Ok(dir) = dir {
            let value = dir.path().join("mpdfu-probe");
            if std::fs::write(&value, b"x").is_ok() {
                assert_eq!(resolve_cli_binary(Some(&value), None).ok(), Some(value));
            }
        }
    }

    #[test]
    fn cancel_flag_tracks_request_and_acknowledgement() {
        let flag = CancelFlag::new();
        assert!(!flag.is_set());
        flag.request();
        assert!(flag.is_set());
        assert!(!flag.is_acknowledged());
        flag.acknowledge();
        assert!(flag.is_acknowledged());
        assert_eq!(ExecutorOutcome::cancelled().status, ItemStatus::Cancelled);
    }
}
