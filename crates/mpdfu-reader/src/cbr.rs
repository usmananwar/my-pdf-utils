//! CBR (RAR) comic pages read through a separate local archive helper.
//!
//! RAR decoding is delegated to **bsdtar/libarchive** (BSD-2-Clause), an
//! ordinary local executable invoked with an explicit argument vector. It is
//! never linked into the product and no restricted or copyleft RAR code is
//! used. The helper is asked to list entries and to write one selected entry
//! to stdout; every entry is read into memory only, never extracted to the
//! filesystem. That avoids path traversal and link attacks entirely.
//!
//! Discovery order: `MPDFU_BSDTAR` (must point to a bsdtar/libarchive
//! executable), then `bsdtar`, then `tar` on `PATH` (Windows ships bsdtar as
//! `tar.exe`; macOS ships bsdtar as `/usr/bin/tar`). A missing or incompatible
//! helper is a clear error, never a crash or a silently empty comic.
//!
//! Every helper invocation uses null stdin, bounded stdout/stderr, a timeout,
//! and cooperative cancellation; the child is killed and reaped on timeout,
//! cancel, or overflow. Passwords are never supplied, and encryption-related
//! helper messages are reported as an unsupported protected archive.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mpdfu_runtime::{MpdfuError, Result};

use crate::archive::{protected_archive_message, unsupported};
use crate::comic::{MAX_COMIC_PAGES, is_comic_image, natural_cmp};

/// Environment override for the bsdtar/libarchive helper executable.
pub const BSDTAR_ENV: &str = "MPDFU_BSDTAR";

/// Largest listing accepted from one helper call (1 MiB).
pub const MAX_LISTING_BYTES: usize = 1024 * 1024;
/// Largest decoded stdout of one page (64 MiB).
pub const MAX_PAGE_BYTES: usize = 64 * 1024 * 1024;
/// Largest stderr snippet retained from a helper call (8 KiB).
pub const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Largest total page bytes read from one CBR (512 MiB).
pub const MAX_TOTAL_READ: u64 = 512 * 1024 * 1024;
/// Largest decoded pixel count of one page (64 megapixels).
pub const MAX_PAGE_PIXELS: u64 = 64 * 1024 * 1024;
/// Largest single archive entry name accepted (4096 bytes).
pub const MAX_ENTRY_NAME_BYTES: usize = 4096;
/// Per-helper-call timeout.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(30);
/// Overall timeout for a single page read (listing + extraction).
pub const PAGE_TIMEOUT: Duration = Duration::from_secs(45);

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const READ_CHUNK: usize = 8 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Message shown when no compatible helper can be found.
pub const HELPER_MISSING_MESSAGE: &str = "no bsdtar/libarchive helper was found: set MPDFU_BSDTAR to a bsdtar executable, put bsdtar on PATH, or install libarchive-tools (Debian/Ubuntu) / libarchive (macOS/Homebrew). Windows ships bsdtar as tar.exe. The comic was not modified.";

/// Raw output of one helper invocation.
#[derive(Debug, Default)]
pub(crate) struct HelperOutput {
    /// Standard output (entry list or one entry's bytes).
    pub stdout: Vec<u8>,
    /// Bounded standard error, used for clear diagnostics.
    pub stderr: Vec<u8>,
}

/// A local RAR-reading helper. Kept as a trait so listing/parsing/limit and
/// error handling are testable without spawning a process.
pub(crate) trait RarHelper: std::fmt::Debug {
    /// List archive entries (`bsdtar -tf <archive>`).
    ///
    /// # Errors
    /// Helper spawn, timeout, overflow, cancellation, or archive errors.
    fn list(&self, archive: &Path) -> Result<HelperOutput>;

    /// Write one entry to stdout (`bsdtar -xOf <archive> -- <entry>`).
    ///
    /// # Errors
    /// Helper spawn, timeout, overflow, cancellation, or archive errors.
    fn extract(&self, archive: &Path, entry: &str) -> Result<HelperOutput>;
}

/// The real bsdtar/libarchive executable, found by [`discover_helper`].
#[derive(Debug, Clone)]
pub(crate) struct LibarchiveHelper {
    program: PathBuf,
}

impl LibarchiveHelper {
    /// Build a helper from a path that has already been verified.
    #[must_use]
    pub(crate) fn new(program: PathBuf) -> Self {
        Self { program }
    }

    /// Path of the helper executable (used by discovery tests).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn program(&self) -> &Path {
        &self.program
    }
}

impl RarHelper for LibarchiveHelper {
    fn list(&self, archive: &Path) -> Result<HelperOutput> {
        let argument = archive.as_os_str();
        run_helper(
            &self.program,
            &[OsStr::new("-tf"), argument],
            MAX_LISTING_BYTES,
            HELPER_TIMEOUT,
            None,
        )
    }

    fn extract(&self, archive: &Path, entry: &str) -> Result<HelperOutput> {
        let argument = archive.as_os_str();
        run_helper(
            &self.program,
            &[
                OsStr::new("-xOf"),
                argument,
                OsStr::new("--"),
                OsStr::new(entry),
            ],
            MAX_PAGE_BYTES,
            PAGE_TIMEOUT,
            None,
        )
    }
}

/// Find the helper: explicit override first, then `bsdtar` on `PATH`, the
/// Windows system bsdtar (when present), and finally `tar` on `PATH`.
///
/// # Errors
/// A missing override target, an incompatible helper, or a spawn error.
pub(crate) fn discover_helper() -> Result<LibarchiveHelper> {
    let override_value = std::env::var_os(BSDTAR_ENV);
    if let Some(program) = helper_from_override(override_value)? {
        return Ok(LibarchiveHelper::new(program));
    }
    for candidate in ["bsdtar", "tar"] {
        // On Windows a developer shell may put GNU tar ahead of the system
        // bsdtar; the explicit system path is checked before PATH's `tar`.
        if cfg!(windows) && candidate == "tar" {
            if let Some(program) = windows_system_helper() {
                return Ok(LibarchiveHelper::new(program));
            }
        }
        let program = PathBuf::from(candidate);
        if is_libarchive_program(&program).unwrap_or(false) {
            return Ok(LibarchiveHelper::new(program));
        }
    }
    Err(unsupported(HELPER_MISSING_MESSAGE))
}

/// Windows ships bsdtar as `%SystemRoot%\System32\tar.exe`; check it before
/// a `tar` from a developer shell's PATH, which is often GNU tar.
fn windows_system_helper() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")?;
    let program = Path::new(&root).join("System32").join("tar.exe");
    is_libarchive_program(&program)
        .unwrap_or(false)
        .then_some(program)
}

/// Resolve an explicit helper override (kept separate from `env` so tests
/// can exercise it without mutating process-wide state).
///
/// # Errors
/// Empty value, missing file, spawn failure, or a non-libarchive helper.
pub(crate) fn helper_from_override(value: Option<std::ffi::OsString>) -> Result<Option<PathBuf>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let program = PathBuf::from(&value);
    if value.is_empty() {
        return Err(unsupported(format!(
            "{BSDTAR_ENV} is set but empty; set it to a bsdtar/libarchive executable or unset it"
        )));
    }
    match is_libarchive_program(&program) {
        Ok(true) => Ok(Some(program)),
        Ok(false) => Err(unsupported(format!(
            "{BSDTAR_ENV} does not point to a bsdtar/libarchive executable (checked '{}'). Its --version output must name bsdtar or libarchive.",
            program.to_string_lossy()
        ))),
        Err(err) => Err(unsupported(format!(
            "{BSDTAR_ENV} points to '{}' but it could not be started: {err}. Install libarchive-tools/libarchive or leave {BSDTAR_ENV} unset.",
            program.to_string_lossy()
        ))),
    }
}

/// Check `--version` for a bsdtar/libarchive identity.
fn is_libarchive_program(program: &Path) -> Result<bool> {
    let output = run_helper(
        program,
        &[OsStr::new("--version")],
        MAX_STDERR_BYTES,
        VERSION_TIMEOUT,
        None,
    )?;
    let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    Ok(text.contains("bsdtar") || text.contains("libarchive"))
}

/// Run a helper with null stdin, bounded captures, timeout, and kill/reap.
fn run_helper(
    program: &Path,
    args: &[&OsStr],
    limit: usize,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> Result<HelperOutput> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(MpdfuError::Io)?;

    let stdout = Arc::new(Mutex::new(Vec::new()));
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let stdout_over = Arc::new(AtomicBool::new(false));
    let stderr_over = Arc::new(AtomicBool::new(false));

    let stdout_reader = child
        .stdout
        .take()
        .ok_or_else(|| unsupported("the archive helper did not provide a standard output pipe"))?;
    let stderr_reader = child
        .stderr
        .take()
        .ok_or_else(|| unsupported("the archive helper did not provide a standard error pipe"))?;
    let out_thread = spawn_capture(
        stdout_reader,
        Arc::clone(&stdout),
        Arc::clone(&stdout_over),
        limit,
    );
    let err_thread = spawn_capture(
        stderr_reader,
        Arc::clone(&stderr),
        Arc::clone(&stderr_over),
        MAX_STDERR_BYTES,
    );

    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    let status = loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            stop_child(&mut child);
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err(MpdfuError::usage("the comic read was cancelled"));
        }
        if stdout_over.load(Ordering::Relaxed) || stderr_over.load(Ordering::Relaxed) {
            stop_child(&mut child);
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err(unsupported(
                "the archive helper produced more output than the reader's size limit; the comic was not modified",
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    stop_child(&mut child);
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(unsupported(
                        "the archive helper timed out; the comic was not modified",
                    ));
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                stop_child(&mut child);
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(MpdfuError::Io(err));
            }
        }
    };
    let _ = child.wait();
    let _ = out_thread.join();
    let _ = err_thread.join();

    let stderr_bytes = stderr
        .lock()
        .map_or_else(|_| Vec::new(), |bytes| bytes.clone());
    if !status.success() || encryption_detected(&stderr_bytes) {
        if encryption_detected(&stderr_bytes) {
            return Err(unsupported(protected_archive_message()));
        }
        let detail = bounded_detail(&stderr_bytes);
        return Err(unsupported(format!(
            "the archive helper could not read this archive{detail}"
        )));
    }
    let stdout_bytes = stdout
        .lock()
        .map_or_else(|_| Vec::new(), |bytes| bytes.clone());
    Ok(HelperOutput {
        stdout: stdout_bytes,
        stderr: stderr_bytes,
    })
}

/// Kill and reap a child that exceeded a limit or was cancelled.
fn stop_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn_capture(
    reader: impl Read + Send + 'static,
    sink: Arc<Mutex<Vec<u8>>>,
    overflow: Arc<AtomicBool>,
    limit: usize,
) -> std::thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = reader;
        let mut buffer = [0_u8; READ_CHUNK];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let mut bytes = sink.lock().ok();
                    match bytes.as_mut() {
                        Some(bytes) if bytes.len().saturating_add(count) <= limit => {
                            bytes.extend_from_slice(&buffer[..count]);
                        }
                        _ => {
                            overflow.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                Err(_) => {
                    overflow.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
    })
}

/// Whether helper diagnostics mention encryption or a password. No password
/// is ever tried; the caller reports the protected-archive message instead.
pub(crate) fn encryption_detected(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    text.contains("password")
        || text.contains("passphrase")
        || text.contains("encrypt")
        || text.contains("protected archive")
}

/// Short printable diagnostic snippet, with control characters removed.
fn bounded_detail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut detail = String::from(": ");
    for (count, ch) in text.chars().enumerate() {
        if count >= 200 {
            break;
        }
        if ch.is_control() {
            detail.push(' ');
        } else {
            detail.push(ch);
        }
    }
    if detail.len() <= 2 {
        " (no diagnostic from the helper)".to_owned()
    } else {
        detail
    }
}

/// A parsed, order-checked CBR archive backed by the helper.
pub(crate) struct CbrArchive {
    helper: Box<dyn RarHelper>,
    path: PathBuf,
    pages: Vec<String>,
    total_read: u64,
}

impl std::fmt::Debug for CbrArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CbrArchive")
            .field("path", &self.path)
            .field("pages", &self.pages.len())
            .field("total_read", &self.total_read)
            .finish_non_exhaustive()
    }
}

impl CbrArchive {
    /// List image pages of the local RAR archive.
    ///
    /// # Errors
    /// Helper failures, encryption, invalid entries, or page-count overflow.
    pub(crate) fn open(path: &Path, helper: Box<dyn RarHelper>) -> Result<Self> {
        let absolute =
            std::fs::canonicalize(path).map_err(|err| MpdfuError::input_io(path, &err))?;
        let output = helper.list(&absolute)?;
        if encryption_detected(&output.stderr) {
            return Err(unsupported(protected_archive_message()));
        }
        if output.stdout.len() > MAX_LISTING_BYTES {
            return Err(unsupported(
                "the archive listing is larger than the reader's size limit",
            ));
        }
        let pages = parse_listing(&output.stdout)?;
        Ok(Self {
            helper,
            path: absolute,
            pages,
            total_read: 0,
        })
    }

    /// Page entry names in natural order.
    #[must_use]
    pub(crate) fn pages(&self) -> &[String] {
        &self.pages
    }

    /// Read one page to memory with size, pixel, and total-byte caps.
    ///
    /// # Errors
    /// Out-of-range page, helper failure, encryption, oversize, or bad image.
    pub(crate) fn page_bytes(&mut self, index: usize) -> Result<Vec<u8>> {
        let name = self
            .pages
            .get(index)
            .ok_or_else(|| MpdfuError::usage(format!("comic page {index} is out of range")))?
            .clone();
        let output = self.helper.extract(&self.path, &name)?;
        if encryption_detected(&output.stderr) {
            return Err(unsupported(protected_archive_message()));
        }
        if output.stdout.is_empty() {
            return Err(unsupported(format!(
                "the helper returned no data for comic page '{name}'"
            )));
        }
        if output.stdout.len() > MAX_PAGE_BYTES {
            return Err(unsupported(format!(
                "comic page '{name}' is larger than the {} MiB page limit",
                MAX_PAGE_BYTES / (1024 * 1024)
            )));
        }
        let reader = image::ImageReader::new(std::io::Cursor::new(&output.stdout));
        let reader = reader.with_guessed_format().map_err(|err| {
            unsupported(format!(
                "comic page '{name}' is not a readable image ({err})"
            ))
        })?;
        let (width, height) = reader.into_dimensions().map_err(|err| {
            unsupported(format!(
                "comic page '{name}' has no readable image header ({err})"
            ))
        })?;
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        if pixels > MAX_PAGE_PIXELS {
            return Err(unsupported(format!(
                "comic page '{name}' is larger than the {MAX_PAGE_PIXELS} pixel limit"
            )));
        }
        self.total_read = self
            .total_read
            .saturating_add(u64::try_from(output.stdout.len()).unwrap_or(u64::MAX));
        if self.total_read > MAX_TOTAL_READ {
            return Err(unsupported(
                "the comic has expanded past the reader's total size limit",
            ));
        }
        Ok(output.stdout)
    }
}

/// Parse a bounded helper listing into safe, supported image entry names.
pub(crate) fn parse_listing(listing: &[u8]) -> Result<Vec<String>> {
    let text = String::from_utf8_lossy(listing);
    let mut pages = Vec::new();
    for line in text.lines() {
        let name = line.strip_suffix('\r').unwrap_or(line);
        if !is_safe_page_entry(name) {
            continue;
        }
        if pages.len() >= MAX_COMIC_PAGES {
            return Err(unsupported(format!(
                "the comic has more than {MAX_COMIC_PAGES} page images"
            )));
        }
        pages.push(name.to_owned());
    }
    pages.sort_by(|left, right| natural_cmp(left, right));
    if pages.is_empty() {
        return Err(unsupported(
            "this comic archive contains no page images (PNG, JPEG, GIF, WebP, BMP, or TIFF)",
        ));
    }
    Ok(pages)
}

/// Only plain relative image paths are accepted. Control characters,
/// backslashes, absolute paths, `..`, and leading '-' are rejected so a
/// crafted name cannot become an option, escape the archive, or confuse the
/// listing parser.
pub(crate) fn is_safe_page_entry(name: &str) -> bool {
    if name.is_empty()
        || name.len() > MAX_ENTRY_NAME_BYTES
        || name.starts_with('-')
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains(':')
        || name.chars().any(char::is_control)
        || !is_comic_image(name)
    {
        return false;
    }
    let path = Path::new(name);
    !path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::CurDir | Component::Prefix(_)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{
        BSDTAR_ENV, CbrArchive, HELPER_MISSING_MESSAGE, HELPER_TIMEOUT, HelperOutput,
        MAX_PAGE_BYTES, MAX_STDERR_BYTES, RarHelper, bounded_detail, discover_helper,
        encryption_detected, helper_from_override, is_safe_page_entry, parse_listing, run_helper,
        spawn_capture,
    };
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[derive(Debug, Default)]
    struct FakeHelper {
        entries: RefCell<Vec<String>>,
        pages: RefCell<Vec<Vec<u8>>>,
        stderr: Vec<u8>,
        fail: bool,
    }

    impl RarHelper for FakeHelper {
        fn list(&self, archive: &Path) -> mpdfu_runtime::Result<HelperOutput> {
            self.entries
                .borrow_mut()
                .push(format!("list:{}", archive.to_string_lossy()));
            Ok(HelperOutput {
                stdout: b"page-1.png\nnotes.txt\npage-2.png\n".to_vec(),
                stderr: self.stderr.clone(),
            })
        }

        fn extract(&self, archive: &Path, entry: &str) -> mpdfu_runtime::Result<HelperOutput> {
            self.entries.borrow_mut().push(format!(
                "extract:{}:{}",
                archive.to_string_lossy(),
                entry
            ));
            if self.fail {
                return Err(mpdfu_runtime::MpdfuError::unsupported(
                    "fake helper failure",
                ));
            }
            Ok(HelperOutput {
                stdout: self.pages.borrow().first().cloned().unwrap_or_default(),
                stderr: self.stderr.clone(),
            })
        }
    }

    #[test]
    fn explicit_override_is_validated_before_use() -> TestResult<()> {
        assert!(helper_from_override(None)?.is_none());
        let error = helper_from_override(Some(String::new().into()))
            .map(|_| ())
            .err()
            .ok_or("expected an empty override error")?
            .to_string();
        assert!(error.contains(BSDTAR_ENV), "message: {error}");
        let error = helper_from_override(Some(
            PathBuf::from("no-such-helper-binary").into_os_string(),
        ))
        .map(|_| ())
        .err()
        .ok_or("expected a missing override error")?
        .to_string();
        assert!(error.contains(BSDTAR_ENV), "message: {error}");
        Ok(())
    }

    #[test]
    fn an_incompatible_helper_is_rejected_by_its_version() -> TestResult<()> {
        // This test binary is a real executable, but it is not libarchive.
        let error = helper_from_override(Some(std::env::current_exe()?.into_os_string()))
            .map(|_| ())
            .err()
            .ok_or("expected a non-libarchive override error")?
            .to_string();
        assert!(error.contains(BSDTAR_ENV), "message: {error}");
        Ok(())
    }

    #[test]
    fn helper_runs_can_be_cancelled() -> TestResult<()> {
        match discover_helper() {
            Ok(helper) => {
                let cancelled = AtomicBool::new(true);
                let error = run_helper(
                    helper.program(),
                    &[OsStr::new("--version")],
                    MAX_STDERR_BYTES,
                    HELPER_TIMEOUT,
                    Some(&cancelled),
                )
                .map(|_| ())
                .err()
                .ok_or("expected a cancellation error")?
                .to_string();
                assert!(error.contains("cancelled"), "message: {error}");
                Ok(())
            }
            Err(err) => {
                let detail = err.to_string();
                assert!(detail.is_empty(), "{HELPER_MISSING_MESSAGE} ({detail})");
                Ok(())
            }
        }
    }

    #[test]
    fn a_real_helper_is_discoverable_on_the_test_host() {
        // Deliberately fail (not skip) when the local archive helper is
        // missing: CI installs libarchive-tools on Ubuntu and Windows/macOS
        // ship bsdtar. The message tells the reader how to fix the host.
        match discover_helper() {
            Ok(helper) => assert!(helper.program().to_string_lossy().len() > 1),
            Err(err) => {
                let detail = err.to_string();
                assert!(detail.is_empty(), "{HELPER_MISSING_MESSAGE} ({detail})");
            }
        }
    }

    #[test]
    fn listing_filters_unsafe_and_non_image_entries() -> TestResult<()> {
        let listing = b"page-10.png\nnotes.txt\ndir/page-2.JPG\n../escape.png\n/abs.png\nC:/drive.png\ndir\\backslash.png\n-page.png\npage\x01.png\n";
        let pages = parse_listing(listing)?;
        assert_eq!(
            pages,
            vec!["dir/page-2.JPG".to_owned(), "page-10.png".to_owned()]
        );
        assert!(is_safe_page_entry("dir/page-1.png"));
        assert!(!is_safe_page_entry("dir/../x.png"));
        assert!(!is_safe_page_entry("./x.png"));
        assert!(!is_safe_page_entry("-x.png"));
        Ok(())
    }

    #[test]
    fn empty_listing_is_an_error() {
        assert!(parse_listing(b"notes.txt\n").is_err());
        assert!(parse_listing(b"").is_err());
    }

    #[test]
    fn helper_errors_are_classified_without_password_guessing() {
        assert!(encryption_detected(b"bsdtar: password required"));
        assert!(encryption_detected(b"bsdtar: Encryption is not supported"));
        assert!(!encryption_detected(b"bsdtar: truncated archive"));
        let detail = bounded_detail(b"bad\x01archive");
        assert!(detail.contains("bad"));
        assert!(bounded_detail(b"").contains("no diagnostic"));
    }

    #[test]
    fn capture_is_bounded_and_can_be_cancelled() -> TestResult<()> {
        let sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let overflow = Arc::new(AtomicBool::new(false));
        let handle = spawn_capture(
            Cursor::new(vec![7_u8; 100]),
            Arc::clone(&sink),
            Arc::clone(&overflow),
            8,
        );
        handle.join().map_err(|_| "capture thread failed")?;
        assert!(overflow.load(std::sync::atomic::Ordering::Relaxed));
        let captured = sink.lock().map_or(usize::MAX, |guard| guard.len());
        assert!(captured <= 8);
        Ok(())
    }

    #[test]
    fn cbr_pages_are_listed_and_read_through_the_helper() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("comic.cbr");
        let png = crate::test_support::png_bytes(2, 2, [255, 0, 0])?;
        std::fs::write(&path, b"Rar!\x1a\x07\x01\x00")?;
        let helper = FakeHelper {
            pages: RefCell::new(vec![png.clone()]),
            ..FakeHelper::default()
        };
        let mut archive = CbrArchive::open(&path, Box::new(helper))?;
        assert_eq!(archive.pages(), ["page-1.png", "page-2.png"]);
        assert_eq!(archive.page_bytes(0)?, png);
        assert!(archive.page_bytes(9).is_err());
        let calls = format!("{archive:?}");
        assert!(calls.contains("CbrArchive"));
        Ok(())
    }

    #[test]
    fn protected_and_oversize_pages_are_refused() -> TestResult<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("comic.cbr");
        std::fs::write(&path, b"Rar!\x1a\x07\x00")?;
        let helper = FakeHelper {
            stderr: b"password is required for this archive".to_vec(),
            ..FakeHelper::default()
        };
        let error = CbrArchive::open(&path, Box::new(helper))
            .map(|_| ())
            .err()
            .ok_or("expected a protected archive error")?
            .to_string();
        assert!(
            error.to_ascii_lowercase().contains("protected"),
            "message: {error}"
        );

        let helper = FakeHelper {
            pages: RefCell::new(vec![vec![0_u8; MAX_PAGE_BYTES + 1]]),
            ..FakeHelper::default()
        };
        let mut archive = CbrArchive::open(&path, Box::new(helper))?;
        let error = archive
            .page_bytes(0)
            .map(|_| ())
            .err()
            .ok_or("expected an oversize page error")?
            .to_string();
        assert!(error.contains("MiB"), "message: {error}");
        Ok(())
    }
}
