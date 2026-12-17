//! Scanner capture adapters.
//!
//! One [`ScannerBackend`] trait describes device discovery, capability
//! reporting and page acquisition. Concrete backends use only local helpers:
//! SANE through `scanimage` (Linux), Windows Image Acquisition through a
//! bundled PowerShell/C# script, and macOS Image Capture through a bundled
//! Swift script. Every external process uses an explicit argv, never a shell,
//! and is bounded by a timeout that kills a stuck helper. Cooperative cancel
//! is polled while the helper runs. All workspaces are RAII-guarded and
//! removed on success, error, timeout, cancel, and spawn failure.
//!
//! The backend protocol uses `DEVICE|id|name`, `CAP|...`, `SETTING|...` and
//! `PAGE|path` lines on stdout. Page paths may be any locally decoded image;
//! the controller hands them to the same image-to-PDF builder used by
//! `image2pdf`, so layout, verification and naming stay shared.

use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use image::ImageEncoder as _;
use mpdfu_runtime::config::{AppDirs, PresetStore};
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

use crate::image2pdf::PageSizeOption;

static WORK_COUNTER: AtomicU64 = AtomicU64::new(0);

const WIA_SCRIPT: &str = include_str!("../../../tools/create/backends/wia_capture.ps1");
const IMAGE_CAPTURE_SCRIPT: &str =
    include_str!("../../../tools/create/backends/imagecapture.swift");

/// Environment override for the SANE helper command, for hermetic tests.
/// Value is `program|arg|arg...` (default: `scanimage`). Production never sets
/// it; it is not a user-facing fake verb.
pub const SANE_COMMAND_ENV: &str = "MPDFU_SCANIMAGE";

/// Colour mode requested from a scanner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScanColorMode {
    /// 24-bit colour (the default).
    #[default]
    Color,
    /// Grayscale.
    Grayscale,
    /// Black and white.
    Monochrome,
}

impl ScanColorMode {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Color => "color",
            Self::Grayscale => "grayscale",
            Self::Monochrome => "monochrome",
        }
    }

    /// Parse a colour-mode word.
    ///
    /// # Errors
    /// Usage error for an unknown mode.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "color" | "colour" | "rgb" | "24bit" | "24-bit" => Ok(Self::Color),
            "gray" | "grey" | "grayscale" | "greyscale" => Ok(Self::Grayscale),
            "mono" | "monochrome" | "bw" | "blackwhite" => Ok(Self::Monochrome),
            other => Err(MpdfuError::usage(format!(
                "unsupported scan color mode '{other}': use color, grayscale, or monochrome"
            ))),
        }
    }

    /// SANE `--mode` token.
    #[must_use]
    pub const fn sane_mode(self) -> &'static str {
        match self {
            Self::Color => "Color",
            Self::Grayscale => "Gray",
            Self::Monochrome => "Binary",
        }
    }
}

/// Duplex scanning mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DuplexMode {
    /// Single-sided (the default).
    #[default]
    Single,
    /// Two-sided, long-edge binding.
    LongEdge,
    /// Two-sided, short-edge binding.
    ShortEdge,
}

impl DuplexMode {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::LongEdge => "long-edge",
            Self::ShortEdge => "short-edge",
        }
    }

    /// Whether two sides are requested.
    #[must_use]
    pub const fn is_duplex(self) -> bool {
        !matches!(self, Self::Single)
    }

    /// Parse a duplex word.
    ///
    /// # Errors
    /// Usage error for an unknown mode.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "single" | "one-sided" | "off" | "false" => Ok(Self::Single),
            "duplex" | "long" | "long-edge" | "longedge" | "on" | "true" => Ok(Self::LongEdge),
            "short" | "short-edge" | "shortedge" => Ok(Self::ShortEdge),
            other => Err(MpdfuError::usage(format!(
                "unsupported duplex mode '{other}': use single, long-edge, or short-edge"
            ))),
        }
    }
}

/// Capture settings shared by the CLI flags, GUI form and persisted overrides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureSettings {
    /// Backend identifier (`sane`, `wia`, `imagecapture`, or `mock` in tests).
    pub backend: String,
    /// Device identifier (`None` selects the first available device).
    pub device: Option<String>,
    /// Resolution in DPI (default 300).
    pub dpi: u32,
    /// Colour mode (default colour).
    pub color: ScanColorMode,
    /// Duplex mode (default single-sided).
    pub duplex: DuplexMode,
    /// Page size text, e.g. `a4`, `letter`, or an explicit size.
    pub page_size: String,
    /// Collect multiple pages into one document (default true).
    pub multi_page: bool,
    /// Hard timeout in seconds (default 30).
    pub timeout_secs: u64,
    /// Maximum pages collected in one run (default 20).
    pub max_pages: u32,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            backend: default_backend_id().to_owned(),
            device: None,
            dpi: 300,
            color: ScanColorMode::Color,
            duplex: DuplexMode::Single,
            page_size: "a4".to_owned(),
            multi_page: true,
            timeout_secs: 30,
            max_pages: 20,
        }
    }
}

impl CaptureSettings {
    /// Validate all option ranges and the requested page size before any
    /// helper or device is contacted.
    ///
    /// # Errors
    /// Usage error for an invalid DPI, timeout, page count, or page size.
    pub fn validate(&self) -> Result<()> {
        if !(50..=1200).contains(&self.dpi) {
            return Err(MpdfuError::usage("scan DPI must be between 50 and 1200"));
        }
        if !(1..=600).contains(&self.timeout_secs) {
            return Err(MpdfuError::usage(
                "scan timeout must be between 1 and 600 seconds",
            ));
        }
        if !(1..=100).contains(&self.max_pages) {
            return Err(MpdfuError::usage(
                "scan page limit must be between 1 and 100",
            ));
        }
        let _ = PageSizeOption::parse(&self.page_size)?;
        Ok(())
    }
}

/// A discoverable scanner device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannerDevice {
    /// Opaque backend-specific identifier.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Backend that reported the device.
    pub backend: String,
}

/// Reported capabilities of one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannerCapabilities {
    /// Minimum supported DPI.
    pub min_dpi: u32,
    /// Maximum supported DPI.
    pub max_dpi: u32,
    /// Colour mode names reported by the device.
    pub color_modes: Vec<String>,
    /// Whether duplex acquisition is reported.
    pub duplex: bool,
    /// Maximum pages per acquisition.
    pub max_pages: u32,
}

impl Default for ScannerCapabilities {
    fn default() -> Self {
        Self {
            min_dpi: 50,
            max_dpi: 1200,
            color_modes: vec![
                "color".to_owned(),
                "grayscale".to_owned(),
                "monochrome".to_owned(),
            ],
            duplex: false,
            max_pages: 20,
        }
    }
}

/// Progress sink passed to a backend during acquisition.
pub trait CaptureObserver {
    /// Report `done` of `total` units plus a short message.
    fn progress(&mut self, done: u32, total: u32, message: &str);
    /// Whether the caller asked to stop.
    fn is_cancelled(&self) -> bool;
}

/// Observer for synchronous callers.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopCaptureObserver;

impl CaptureObserver for NoopCaptureObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Common contract implemented by every scanner backend.
pub trait ScannerBackend: std::fmt::Debug + Send {
    /// Stable identifier used in CLI/GUI settings.
    fn id(&self) -> &'static str;

    /// Human-readable backend name.
    fn label(&self) -> String;

    /// Check whether the local helper is present, with an actionable error.
    ///
    /// # Errors
    /// Unsupported error with a clear diagnostic when the helper is absent.
    fn availability(&self) -> Result<()>;

    /// Enumerate devices.
    ///
    /// # Errors
    /// Typed error when discovery fails or the helper is unavailable.
    fn list_devices(&self) -> Result<Vec<ScannerDevice>>;

    /// Report capabilities of `device_id`.
    ///
    /// # Errors
    /// Typed error for an unknown device or helper failure.
    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities>;

    /// Acquire page images inside `out_dir`, returning their paths.
    ///
    /// # Errors
    /// Typed error on cancellation, timeout, acquisition failure, or a helper
    /// that is not installed.
    fn acquire(
        &self,
        device_id: &str,
        settings: &CaptureSettings,
        out_dir: &Path,
        observer: &mut dyn CaptureObserver,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>>;
}

/// Turn `SETTING|...` helper notices into user-visible warnings.
pub(crate) fn setting_notices(text: &str, warnings: &mut Vec<String>) {
    for line in text
        .lines()
        .filter_map(|line| line.strip_prefix("SETTING|"))
    {
        warnings.push(format!("scanner setting: {line}"));
    }
}

/// Result of a bounded helper invocation.
#[derive(Debug, Clone)]
struct HelperOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

/// RAII temporary workspace with an unpredictable name and user-only
/// permissions on Unix. Removed on every path.
pub(crate) struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    pub(crate) fn new(label: &str) -> Result<Self> {
        Self::new_in(label, mpdfu_runtime::config::temp_dir().as_path())
    }

    pub(crate) fn new_in(label: &str, root: &Path) -> Result<Self> {
        let seq = WORK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = RandomState::new().build_hasher().finish();
        let path = root.join(format!(
            "mpdfu-{label}-{}-{seq}-{nonce:016x}",
            std::process::id()
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    MpdfuError::Io(std::io::Error::new(
                        err.kind(),
                        format!("cannot create scanner work directory: {err}"),
                    ))
                })?;
            }
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|err| {
                    MpdfuError::Io(std::io::Error::new(
                        err.kind(),
                        format!("cannot create scanner work directory: {err}"),
                    ))
                })?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&path).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot create scanner work directory: {err}"),
            ))
        })?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Backward-compatible workspace accessor used by the scan controller.
pub(crate) fn unique_dir(label: &str) -> Result<TempWorkspace> {
    TempWorkspace::new(label)
}

fn run_bounded(
    command: &mut Command,
    timeout_secs: u64,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<HelperOutput> {
    run_bounded_with_output(command, timeout_secs, cancel, None)
}

/// Run a helper with captured logs, a hard timeout, and live cancellation.
fn run_bounded_with_output(
    command: &mut Command,
    timeout_secs: u64,
    cancel: Option<&dyn Fn() -> bool>,
    stdout_override: Option<std::fs::File>,
) -> Result<HelperOutput> {
    let work = TempWorkspace::new("scan-helper")?;
    let stdout_path = work.path().join("stdout.log");
    let stderr_path = work.path().join("stderr.log");
    let stdout = match stdout_override {
        Some(file) => file,
        None => std::fs::File::create(&stdout_path).map_err(|err| {
            MpdfuError::internal(format!("cannot create helper stdout log: {err}"))
        })?,
    };
    let stderr = std::fs::File::create(&stderr_path)
        .map_err(|err| MpdfuError::internal(format!("cannot create helper stderr log: {err}")))?;
    command.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    let mut child = command.spawn().map_err(|err| {
        MpdfuError::unsupported(format!(
            "the local scanner helper could not be started: {err}"
        ))
    })?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.is_some_and(|is_cancelled| is_cancelled()) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(MpdfuError::Cancelled {
                        operation: "scanner helper".to_owned(),
                        action: "the scanner was cancelled; no output was written".to_owned(),
                    });
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(MpdfuError::Cancelled {
                        operation: "scanner helper".to_owned(),
                        action:
                            "the scanner helper timed out; check the device and increase --timeout"
                                .to_owned(),
                    });
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(MpdfuError::internal(format!(
                    "could not poll the scanner helper: {err}"
                )));
            }
        }
    };
    let stdout_text = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr_text = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    Ok(HelperOutput {
        success: status.success(),
        stdout: stdout_text,
        stderr: stderr_text,
    })
}

fn helper_error(label: &str, output: &HelperOutput) -> MpdfuError {
    let detail = output
        .stderr
        .trim()
        .lines()
        .next_back()
        .filter(|line| !line.is_empty())
        .unwrap_or("unknown helper error");
    MpdfuError::unsupported(format!("{label} failed: {detail}"))
}

fn parse_sane_devices(text: &str) -> Vec<ScannerDevice> {
    text.lines()
        .filter_map(|line| {
            let (_, rest) = line.trim().split_once('`')?;
            let (id, _) = rest.split_once('\'')?;
            if id.is_empty() {
                return None;
            }
            Some(ScannerDevice {
                id: id.to_owned(),
                name: id.to_owned(),
                backend: "sane".to_owned(),
            })
        })
        .collect()
}

fn parse_device_lines(text: &str, backend: &str) -> Vec<ScannerDevice> {
    text.lines()
        .filter_map(|line| line.strip_prefix("DEVICE|"))
        .filter_map(|rest| {
            let mut parts = rest.splitn(2, '|');
            let id = parts.next()?.trim();
            let name = parts.next().unwrap_or(id).trim();
            if id.is_empty() {
                return None;
            }
            Some(ScannerDevice {
                id: id.to_owned(),
                name: name.to_owned(),
                backend: backend.to_owned(),
            })
        })
        .collect()
}

/// Parse `PAGE|path` lines, retaining only files inside `out_dir`.
fn parse_page_lines(text: &str, out_dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = text
        .lines()
        .filter_map(|line| line.strip_prefix("PAGE|"))
        .map(PathBuf::from)
        .filter(|path| path.is_file() && path.starts_with(out_dir))
        .collect();
    paths.sort();
    paths
}

fn validated_pages(text: &str, out_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = parse_page_lines(text, out_dir);
    if paths.is_empty() {
        paths = collect_pngs(out_dir)?;
    }
    if paths.is_empty() {
        return Err(MpdfuError::unsupported(
            "the scanner helper produced no page images",
        ));
    }
    Ok(paths)
}

/// Which backend to use on this platform.
#[must_use]
pub fn default_backend_id() -> &'static str {
    if cfg!(target_os = "windows") {
        "wia"
    } else if cfg!(target_os = "macos") {
        "imagecapture"
    } else {
        "sane"
    }
}

/// Resolve the SANE helper command from the test override or the default.
fn sane_command_spec() -> Vec<String> {
    let Ok(value) = std::env::var(SANE_COMMAND_ENV) else {
        return vec!["scanimage".to_owned()];
    };
    if value.trim().is_empty() {
        return vec!["scanimage".to_owned()];
    }
    value
        .split('|')
        .map(str::to_owned)
        .filter(|part| !part.is_empty())
        .collect()
}

fn command_from_spec(spec: &[String]) -> Command {
    let mut command = Command::new(&spec[0]);
    if spec.len() > 1 {
        command.args(&spec[1..]);
    }
    command
}

/// SANE adapter that drives a locally installed `scanimage` CLI.
#[derive(Debug, Default, Clone)]
pub struct SaneBackend {
    /// Test command override; empty means use `MPDFU_SCANIMAGE` or `scanimage`.
    command_spec: Vec<String>,
}

impl SaneBackend {
    /// Construct an adapter with an explicit helper command for hermetic tests.
    #[must_use]
    pub fn with_command(spec: Vec<String>) -> Self {
        Self { command_spec: spec }
    }

    fn spec(&self) -> Vec<String> {
        if self.command_spec.is_empty() {
            sane_command_spec()
        } else {
            self.command_spec.clone()
        }
    }
}

impl ScannerBackend for SaneBackend {
    fn id(&self) -> &'static str {
        "sane"
    }

    fn label(&self) -> String {
        "SANE (scanimage)".to_owned()
    }

    fn availability(&self) -> Result<()> {
        let spec = self.spec();
        let mut command = command_from_spec(&spec);
        command.arg("--version");
        // Process startup can be slow on hosts that launch local helper
        // scripts through a compatibility shim; keep detection bounded but
        // leave enough headroom before reporting a missing installation.
        match run_bounded(&mut command, 15, None) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(helper_error("scanimage", &output)),
            Err(err) => Err(MpdfuError::unsupported(format!(
                "the SANE backend needs a local 'scanimage' executable on PATH: {err}"
            ))),
        }
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        self.availability()?;
        let spec = self.spec();
        let mut command = command_from_spec(&spec);
        command.arg("-L");
        let output = run_bounded(&mut command, 15, None)?;
        if !output.success {
            return Err(helper_error("scanimage --list-devices", &output));
        }
        Ok(parse_sane_devices(&output.stdout))
    }

    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities> {
        self.availability()?;
        let spec = self.spec();
        let mut command = command_from_spec(&spec);
        command.arg("-A").arg("-d").arg(device_id);
        let output = run_bounded(&mut command, 15, None)?;
        if !output.success {
            return Err(helper_error("scanimage capabilities", &output));
        }
        let text = format!("{}\n{}", output.stdout, output.stderr).to_ascii_lowercase();
        Ok(ScannerCapabilities {
            duplex: text.contains("--duplex"),
            ..ScannerCapabilities::default()
        })
    }

    fn acquire(
        &self,
        device_id: &str,
        settings: &CaptureSettings,
        out_dir: &Path,
        observer: &mut dyn CaptureObserver,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>> {
        self.availability()?;
        std::fs::create_dir_all(out_dir).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot create scan output directory: {err}"),
            ))
        })?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        observer.progress(0, 1, "acquiring page");

        let spec = self.spec();
        let mut command = command_from_spec(&spec);
        command
            .arg("-d")
            .arg(device_id)
            .arg("--resolution")
            .arg(settings.dpi.to_string())
            .arg("--mode")
            .arg(settings.color.sane_mode())
            .arg("--format")
            .arg("png");
        if settings.duplex.is_duplex() {
            command.arg("--duplex");
        }
        // SANE has no portable page-size option; the requested size is
        // applied to the PDF page geometry, not to hardware here.
        let mut page_note = String::new();
        let _ = writeln!(
            page_note,
            "SETTING|page_size={}|note=applied_to_pdf_layout",
            settings.page_size
        );

        let output = if settings.multi_page {
            let pattern = out_dir.join("page-%03d.png");
            command
                .arg(format!("--batch={}", pattern.display()))
                .arg("--batch-count")
                .arg(settings.max_pages.to_string());
            run_bounded(
                &mut command,
                settings.timeout_secs,
                Some(&|| observer.is_cancelled()),
            )?
        } else {
            let single = out_dir.join("page-001.png");
            match std::fs::File::create(&single) {
                Ok(file) => run_bounded_with_output(
                    &mut command,
                    settings.timeout_secs,
                    Some(&|| observer.is_cancelled()),
                    Some(file),
                )?,
                Err(err) => {
                    return Err(MpdfuError::Io(std::io::Error::new(
                        err.kind(),
                        format!("cannot create page image: {err}"),
                    )));
                }
            }
        };
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        if !output.success {
            return Err(helper_error("scanimage acquisition", &output));
        }
        let mut combined = output.stdout.clone();
        combined.push_str(&output.stderr);
        combined.push_str(&page_note);
        observer.progress(1, 1, "page acquired");
        setting_notices(&combined, warnings);
        validated_pages(&combined, out_dir)
    }
}

/// Windows Image Acquisition adapter using a bundled PowerShell/C# script.
#[derive(Debug, Default, Clone, Copy)]
pub struct WiaBackend;

fn powershell_program() -> &'static str {
    if cfg!(target_os = "windows") {
        "powershell"
    } else {
        "pwsh"
    }
}

fn stage_script(script: &str, name: &str, dir: &Path) -> Result<PathBuf> {
    let path = dir.join(name);
    std::fs::write(&path, script).map_err(|err| {
        MpdfuError::Io(std::io::Error::new(
            err.kind(),
            format!("cannot stage the local scanner helper script: {err}"),
        ))
    })?;
    Ok(path)
}

fn powershell_command(script: &Path) -> Command {
    let mut command = Command::new(powershell_program());
    command
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(script);
    command
}

impl ScannerBackend for WiaBackend {
    fn id(&self) -> &'static str {
        "wia"
    }

    fn label(&self) -> String {
        "Windows Image Acquisition (WIA)".to_owned()
    }

    fn availability(&self) -> Result<()> {
        let mut command = Command::new(powershell_program());
        command
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg("$PSVersionTable.PSVersion.ToString()");
        match run_bounded(&mut command, 10, None) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(helper_error("PowerShell", &output)),
            Err(err) => Err(MpdfuError::unsupported(format!(
                "the WIA backend needs a local PowerShell installation: {err}"
            ))),
        }
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        self.availability()?;
        let work = TempWorkspace::new("wia-list")?;
        let script = stage_script(WIA_SCRIPT, "wia_capture.ps1", work.path())?;
        let mut command = powershell_command(&script);
        command.arg("-Mode").arg("list");
        let output = run_bounded(&mut command, 30, None)?;
        if !output.success {
            return Err(helper_error("WIA device list", &output));
        }
        Ok(parse_device_lines(&output.stdout, self.id()))
    }

    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities> {
        self.availability()?;
        let work = TempWorkspace::new("wia-caps")?;
        let script = stage_script(WIA_SCRIPT, "wia_capture.ps1", work.path())?;
        let mut command = powershell_command(&script);
        command
            .arg("-Mode")
            .arg("capabilities")
            .arg("-DeviceId")
            .arg(device_id);
        let output = run_bounded(&mut command, 30, None)?;
        if !output.success {
            return Err(helper_error("WIA capabilities", &output));
        }
        let text = output.stdout.to_ascii_lowercase();
        Ok(ScannerCapabilities {
            duplex: text.contains("duplex=true"),
            ..ScannerCapabilities::default()
        })
    }

    fn acquire(
        &self,
        device_id: &str,
        settings: &CaptureSettings,
        out_dir: &Path,
        observer: &mut dyn CaptureObserver,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>> {
        self.availability()?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        std::fs::create_dir_all(out_dir).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot create scan output directory: {err}"),
            ))
        })?;
        let work = TempWorkspace::new("wia-acquire")?;
        let script = stage_script(WIA_SCRIPT, "wia_capture.ps1", work.path())?;
        let mut command = powershell_command(&script);
        command
            .arg("-Mode")
            .arg("acquire")
            .arg("-DeviceId")
            .arg(device_id)
            .arg("-OutputDir")
            .arg(out_dir)
            .arg("-Dpi")
            .arg(settings.dpi.to_string())
            .arg("-Color")
            .arg(settings.color.as_str())
            .arg("-Duplex")
            .arg(settings.duplex.as_str())
            .arg("-PageSize")
            .arg(&settings.page_size)
            .arg("-MultiPage")
            .arg(settings.multi_page.to_string())
            .arg("-MaxPages")
            .arg(settings.max_pages.to_string());
        observer.progress(0, 1, "acquiring page");
        let output = run_bounded(
            &mut command,
            settings.timeout_secs,
            Some(&|| observer.is_cancelled()),
        )?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        if !output.success {
            return Err(helper_error("WIA acquisition", &output));
        }
        observer.progress(1, 1, "page acquired");
        setting_notices(&output.stdout, warnings);
        validated_pages(&output.stdout, out_dir)
    }
}

/// macOS Image Capture adapter using a bundled Swift script.
///
/// The helper requires local Swift/ImageCaptureCore; where it is absent the
/// adapter reports a clear unavailable diagnostic instead of faking a scan.
#[derive(Debug, Default, Clone, Copy)]
pub struct ImageCaptureBackend;

impl ScannerBackend for ImageCaptureBackend {
    fn id(&self) -> &'static str {
        "imagecapture"
    }

    fn label(&self) -> String {
        "Image Capture (macOS)".to_owned()
    }

    fn availability(&self) -> Result<()> {
        if !cfg!(target_os = "macos") {
            return Err(MpdfuError::unsupported(
                "the Image Capture backend is available only on macOS; use SANE or WIA on this platform",
            ));
        }
        let mut command = Command::new("swift");
        command.arg("--version");
        match run_bounded(&mut command, 10, None) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(helper_error("Swift", &output)),
            Err(err) => Err(MpdfuError::unsupported(format!(
                "the Image Capture backend needs local Swift command-line tools: {err}"
            ))),
        }
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        self.availability()?;
        let work = TempWorkspace::new("imagecapture-list")?;
        let script = stage_script(IMAGE_CAPTURE_SCRIPT, "imagecapture.swift", work.path())?;
        let mut command = Command::new("swift");
        command.arg(&script).arg("list");
        let output = run_bounded(&mut command, 30, None)?;
        if !output.success {
            return Err(helper_error("Image Capture device list", &output));
        }
        Ok(parse_device_lines(&output.stdout, self.id()))
    }

    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities> {
        self.availability()?;
        let devices = self.list_devices()?;
        if devices.iter().any(|device| device.id == device_id) {
            Ok(ScannerCapabilities::default())
        } else {
            Err(MpdfuError::unsupported(format!(
                "unknown Image Capture device '{device_id}'"
            )))
        }
    }

    fn acquire(
        &self,
        device_id: &str,
        settings: &CaptureSettings,
        out_dir: &Path,
        observer: &mut dyn CaptureObserver,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>> {
        self.availability()?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        std::fs::create_dir_all(out_dir).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot create scan output directory: {err}"),
            ))
        })?;
        let work = TempWorkspace::new("imagecapture-acquire")?;
        let script = stage_script(IMAGE_CAPTURE_SCRIPT, "imagecapture.swift", work.path())?;
        let mut command = Command::new("swift");
        command
            .arg(&script)
            .arg("acquire")
            .arg(device_id)
            .arg(out_dir)
            .arg(settings.dpi.to_string())
            .arg(settings.color.as_str())
            .arg(settings.duplex.as_str())
            .arg(&settings.page_size)
            .arg(settings.multi_page.to_string())
            .arg(settings.max_pages.to_string());
        observer.progress(0, 1, "acquiring page");
        let output = run_bounded(
            &mut command,
            settings.timeout_secs,
            Some(&|| observer.is_cancelled()),
        )?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        if !output.success {
            return Err(helper_error("Image Capture acquisition", &output));
        }
        observer.progress(1, 1, "page acquired");
        setting_notices(&output.stdout, warnings);
        validated_pages(&output.stdout, out_dir)
    }
}

/// Deterministic in-memory backend used by contract tests on every platform.
#[derive(Debug, Clone)]
pub struct MockBackend {
    /// Devices reported by discovery.
    pub devices: Vec<ScannerDevice>,
    /// Capabilities returned for every device.
    pub capabilities: ScannerCapabilities,
    /// Number of pages generated per acquisition.
    pub pages: u32,
    /// Simulated failure message, when set.
    pub failure: Option<String>,
    /// Simulated timeout in seconds, when set.
    pub timeout: Option<u64>,
    /// Pixel width of generated pages.
    pub width: u32,
    /// Pixel height of generated pages.
    pub height: u32,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self {
            devices: vec![ScannerDevice {
                id: "mock-1".to_owned(),
                name: "Mock Scanner".to_owned(),
                backend: "mock".to_owned(),
            }],
            capabilities: ScannerCapabilities {
                duplex: true,
                max_pages: 10,
                ..ScannerCapabilities::default()
            },
            pages: 2,
            failure: None,
            timeout: None,
            width: 24,
            height: 16,
        }
    }
}

impl ScannerBackend for MockBackend {
    fn id(&self) -> &'static str {
        "mock"
    }

    fn label(&self) -> String {
        "Mock scanner (tests only)".to_owned()
    }

    fn availability(&self) -> Result<()> {
        Ok(())
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        Ok(self.devices.clone())
    }

    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities> {
        if self.devices.iter().any(|device| device.id == device_id) {
            Ok(self.capabilities.clone())
        } else {
            Err(MpdfuError::unsupported(format!(
                "unknown mock device '{device_id}'"
            )))
        }
    }

    fn acquire(
        &self,
        device_id: &str,
        settings: &CaptureSettings,
        out_dir: &Path,
        observer: &mut dyn CaptureObserver,
        _warnings: &mut Vec<String>,
    ) -> Result<Vec<PathBuf>> {
        if !self.devices.iter().any(|device| device.id == device_id) {
            return Err(MpdfuError::unsupported(format!(
                "unknown mock device '{device_id}'"
            )));
        }
        if let Some(message) = &self.failure {
            return Err(MpdfuError::unsupported(message.clone()));
        }
        std::fs::create_dir_all(out_dir).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot create mock scan directory: {err}"),
            ))
        })?;
        let pages = if settings.multi_page { self.pages } else { 1 };
        let total = pages.min(settings.max_pages);
        if let Some(timeout) = self.timeout {
            let deadline = Instant::now() + Duration::from_millis(timeout.saturating_mul(1000));
            while Instant::now() < deadline && !observer.is_cancelled() {
                observer.progress(0, total, "mock acquisition in progress");
                thread::sleep(Duration::from_millis(10));
            }
            if observer.is_cancelled() {
                return Err(MpdfuError::cancelled("scan"));
            }
            return Err(MpdfuError::Cancelled {
                operation: "scanner helper".to_owned(),
                action: "the mock helper timed out; increase --timeout".to_owned(),
            });
        }
        let mut paths = Vec::with_capacity(usize::try_from(total).unwrap_or(usize::MAX));
        for page in 1..=total {
            if observer.is_cancelled() {
                return Err(MpdfuError::cancelled("scan"));
            }
            observer.progress(page, total, "page acquired");
            let path = out_dir.join(format!("page-{page:03}.png"));
            write_mock_png(&path, self.width, self.height, page)?;
            paths.push(path);
        }
        Ok(paths)
    }
}

fn write_mock_png(path: &Path, width: u32, height: u32, page: u32) -> Result<()> {
    if width == 0
        || height == 0
        || u64::from(width) * u64::from(height) > mpdfu_engine::MAX_IMAGE_PIXELS
    {
        return Err(MpdfuError::unsupported("mock page dimensions are invalid"));
    }
    let width_usize = usize::try_from(width).unwrap_or(0);
    let height_usize = usize::try_from(height).unwrap_or(0);
    let mut raw = Vec::with_capacity(width_usize.saturating_mul(height_usize).saturating_mul(3));
    for y in 0..height_usize {
        for x in 0..width_usize {
            let shade =
                u8::try_from((x * 7 + y * 3 + usize::try_from(page).unwrap_or(0) * 11) % 200)
                    .unwrap_or(0);
            raw.extend_from_slice(&[shade, shade, shade]);
        }
    }
    let file = std::fs::File::create(path).map_err(|err| {
        MpdfuError::Io(std::io::Error::new(
            err.kind(),
            format!("cannot write mock page image: {err}"),
        ))
    })?;
    let encoder = image::codecs::png::PngEncoder::new(file);
    encoder
        .write_image(
            &raw,
            u32::try_from(width_usize).unwrap_or(0),
            u32::try_from(height_usize).unwrap_or(0),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|err| MpdfuError::internal(format!("mock PNG encoding failed: {err}")))
}

fn collect_pngs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(MpdfuError::Io)?
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        })
        .collect();
    paths.sort();
    Ok(paths)
}

/// Persisted capture preferences, stored as plain JSON in the config dir.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturePreferences {
    /// Settings used on the next scan.
    pub settings: CaptureSettings,
    /// Backend identifier mirrored from `settings.backend`.
    pub backend: String,
}

impl Default for CapturePreferences {
    fn default() -> Self {
        Self {
            settings: CaptureSettings::default(),
            backend: default_backend_id().to_owned(),
        }
    }
}

const PREFERENCES_KEY: &str = "scan-capture";

/// Load persisted capture preferences from `config_dir`, or defaults.
///
/// # Errors
/// Internal error when a corrupt preferences value cannot be decoded.
pub fn load_preferences(config_dir: &Path) -> Result<CapturePreferences> {
    let store = PresetStore::new(config_dir);
    let Some(values) = store.load(PREFERENCES_KEY)? else {
        return Ok(CapturePreferences::default());
    };
    serde_json::from_value(serde_json::Value::Object(values.into_iter().collect()))
        .map_err(|err| MpdfuError::internal(format!("stored scan preferences are invalid: {err}")))
}

/// Save capture preferences atomically into `config_dir`.
///
/// # Errors
/// Internal error when the value cannot be encoded or the file cannot be written.
pub fn save_preferences(config_dir: &Path, preferences: &CapturePreferences) -> Result<()> {
    let value = serde_json::to_value(preferences)
        .map_err(|err| MpdfuError::internal(format!("cannot encode scan preferences: {err}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| MpdfuError::internal("scan preferences did not encode to a JSON object"))?;
    let mut values = mpdfu_runtime::config::PresetValues::new();
    for (key, entry) in object {
        let _ = values.insert(key.clone(), entry.clone());
    }
    PresetStore::new(config_dir).save(PREFERENCES_KEY, &values)
}

/// Load preferences from the environment config directory.
///
/// # Errors
/// Propagates a corrupt/preferences write error.
pub fn load_preferences_from_env() -> Result<CapturePreferences> {
    load_preferences(AppDirs::from_env().config_dir())
}

/// Save preferences into the environment config directory.
///
/// # Errors
/// Propagates a write error.
pub fn save_preferences_to_env(preferences: &CapturePreferences) -> Result<()> {
    save_preferences(AppDirs::from_env().config_dir(), preferences)
}

/// Build a list of all non-test backends in stable order.
#[must_use]
pub fn platform_backends() -> Vec<Box<dyn ScannerBackend>> {
    vec![
        Box::new(SaneBackend::default()),
        Box::new(WiaBackend),
        Box::new(ImageCaptureBackend),
    ]
}

/// Resolve a backend by id from `platform_backends`.
///
/// # Errors
/// Usage error for an unknown backend id.
pub fn backend_by_id(id: &str) -> Result<Box<dyn ScannerBackend>> {
    match id {
        "sane" => Ok(Box::new(SaneBackend::default())),
        "wia" => Ok(Box::new(WiaBackend)),
        "imagecapture" => Ok(Box::new(ImageCaptureBackend)),
        other => Err(MpdfuError::usage(format!(
            "unknown scan backend '{other}': use sane, wia, or imagecapture"
        ))),
    }
}

/// Actionable diagnostic for a host with no usable scanner backend.
#[must_use]
pub fn absent_backend_message() -> String {
    let mut text = String::from(
        "no local scanner backend is available. Install a local SANE 'scanimage' helper (Linux), \
         enable Windows Image Acquisition with PowerShell (Windows), or provide Swift with \
         Image Capture (macOS); then retry. No scan was performed and no file was written.",
    );
    let _ = write!(text, " Backends checked: sane, wia, imagecapture.");
    text
}

#[cfg(test)]
mod tests {
    use super::{SaneBackend, TempWorkspace, WIA_SCRIPT, command_from_spec, sane_command_spec};

    #[test]
    fn temp_workspace_is_removed_on_drop() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let Ok(work) = TempWorkspace::new_in("test", dir.path()) else {
            return;
        };
        let path = work.path().to_path_buf();
        assert!(path.is_dir());
        drop(work);
        assert!(!path.exists(), "RAII workspace must always be removed");
    }

    #[test]
    fn wia_helper_selects_the_feeder_item_by_category() {
        assert!(WIA_SCRIPT.contains("4125"), "item category property id");
        assert!(
            WIA_SCRIPT.contains("FE131934-F84C-42AD-8DA4-6129CDDD7288"),
            "feeder category guid"
        );
        assert!(
            WIA_SCRIPT.contains("Get-WiaItemByCategory"),
            "category selection helper"
        );
        assert!(WIA_SCRIPT.contains("$WIA_IPS_XRES = 6147"));
        assert!(WIA_SCRIPT.contains("$WIA_IPS_YRES = 6148"));
        assert!(WIA_SCRIPT.contains("$WIA_IPS_PAGE_SIZE = 3097"));
        assert!(WIA_SCRIPT.contains("$WIA_IPS_PAGES = 3096"));
        assert!(WIA_SCRIPT.contains("$transferred.SaveFile($path)"));
        assert!(
            !WIA_SCRIPT.contains("WIA_DPS_DOCUMENT_HANDLING_SELECT"),
            "WIA 2.0 must not set the obsolete root feeder-selection property"
        );
        assert!(
            !WIA_SCRIPT.contains("$wiaDevice.Items.Item(1)"),
            "capture must not guess which scanner item is the feeder"
        );
        assert!(
            WIA_SCRIPT.contains("ToString('X8') -eq '80210003'"),
            "bounded feeder exhaustion HRESULT"
        );
        assert!(
            WIA_SCRIPT.contains("SETTING|"),
            "unsupported setting notices"
        );
    }

    #[test]
    fn sane_command_spec_is_explicit_argv() {
        let spec = sane_command_spec();
        let command = command_from_spec(&spec);
        assert_eq!(
            command.get_program(),
            spec.first().map_or("", String::as_str)
        );
        // A test override never becomes a shell string.
        let backend = SaneBackend::with_command(vec!["helper".to_owned(), "--flag".to_owned()]);
        let command = command_from_spec(&backend.spec());
        assert_eq!(command.get_program(), "helper");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, vec!["--flag"]);
    }
}
