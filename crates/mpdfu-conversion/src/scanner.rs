//! Scanner capture adapters.
//!
//! One [`ScannerBackend`] trait describes device discovery, capability
//! reporting and page acquisition. Concrete backends use only local helpers:
//! SANE through `scanimage` (Linux), Windows Image Acquisition through a
//! bundled PowerShell/C# script, and macOS Image Capture through a bundled
//! Swift script. Every external process uses an explicit argv, never a shell,
//! and is bounded by a timeout that kills a stuck helper. A deterministic
//! [`MockBackend`] exercises the same trait on all platforms without hardware.
//!
//! Backends capture page images (PNG files in a private temp directory); the
//! controller hands those paths to the image-to-PDF builder so a scan run and
//! an image run use exactly the same layout, verification and naming code.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use image::ImageEncoder as _;
use mpdfu_runtime::config::{AppDirs, PresetStore};
use mpdfu_runtime::{MpdfuError, Result};
use serde::{Deserialize, Serialize};

static WORK_COUNTER: AtomicU64 = AtomicU64::new(0);

const WIA_SCRIPT: &str = include_str!("../../../tools/create/backends/wia_capture.ps1");
const IMAGE_CAPTURE_SCRIPT: &str =
    include_str!("../../../tools/create/backends/imagecapture.swift");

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
    /// Validate ranges.
    ///
    /// # Errors
    /// Usage error for an invalid DPI, timeout, or page count.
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

    /// Acquire pages as PNG files inside `out_dir`.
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
    ) -> Result<Vec<PathBuf>>;
}

/// Result of a bounded helper invocation.
#[derive(Debug, Clone)]
struct HelperOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

pub(crate) fn unique_dir(label: &str) -> Result<PathBuf> {
    let seq = WORK_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path =
        mpdfu_runtime::config::temp_dir().join(format!("{label}-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&path).map_err(|err| {
        MpdfuError::Io(std::io::Error::new(
            err.kind(),
            format!("cannot create scanner work directory: {err}"),
        ))
    })?;
    Ok(path)
}

/// Run `command` with captured output and a hard timeout.
fn run_bounded(command: &mut Command, timeout_secs: u64) -> Result<HelperOutput> {
    let work = unique_dir("scan-helper")?;
    let stdout_path = work.join("stdout.log");
    let stderr_path = work.join("stderr.log");
    let stdout = std::fs::File::create(&stdout_path)
        .map_err(|err| MpdfuError::internal(format!("cannot create helper stdout log: {err}")))?;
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
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_dir_all(&work);
                    return Err(MpdfuError::Cancelled {
                        operation: "scanner helper".to_owned(),
                        action:
                            "the scanner helper timed out; check the device and increase --timeout"
                                .to_owned(),
                    });
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = std::fs::remove_dir_all(&work);
                return Err(MpdfuError::internal(format!(
                    "could not poll the scanner helper: {err}"
                )));
            }
        }
    };
    let stdout_text = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr_text = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&work);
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

/// SANE adapter that drives a locally installed `scanimage` CLI.
#[derive(Debug, Default, Clone, Copy)]
pub struct SaneBackend;

impl ScannerBackend for SaneBackend {
    fn id(&self) -> &'static str {
        "sane"
    }

    fn label(&self) -> String {
        "SANE (scanimage)".to_owned()
    }

    fn availability(&self) -> Result<()> {
        let mut command = Command::new("scanimage");
        command.arg("--version");
        match run_bounded(&mut command, 5) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(helper_error("scanimage", &output)),
            Err(err) => Err(MpdfuError::unsupported(format!(
                "the SANE backend needs a local 'scanimage' executable on PATH: {err}"
            ))),
        }
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        self.availability()?;
        let mut command = Command::new("scanimage");
        command.arg("-L");
        let output = run_bounded(&mut command, 15)?;
        if !output.success {
            return Err(helper_error("scanimage --list-devices", &output));
        }
        let mut devices = Vec::new();
        for line in output.stdout.lines() {
            let trimmed = line.trim();
            let Some((_, rest)) = trimmed.split_once('`') else {
                continue;
            };
            let Some((id, _)) = rest.split_once('\'') else {
                continue;
            };
            devices.push(ScannerDevice {
                id: id.to_owned(),
                name: id.to_owned(),
                backend: self.id().to_owned(),
            });
        }
        Ok(devices)
    }

    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities> {
        self.availability()?;
        let mut command = Command::new("scanimage");
        command.arg("-A").arg("-d").arg(device_id);
        let output = run_bounded(&mut command, 15)?;
        if !output.success {
            return Err(helper_error("scanimage capabilities", &output));
        }
        let text = format!("{}\n{}", output.stdout, output.stderr).to_ascii_lowercase();
        let duplex = text.contains("--duplex");
        Ok(ScannerCapabilities {
            duplex,
            ..ScannerCapabilities::default()
        })
    }

    fn acquire(
        &self,
        device_id: &str,
        settings: &CaptureSettings,
        out_dir: &Path,
        observer: &mut dyn CaptureObserver,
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
        let mut command = Command::new("scanimage");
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
        let single = out_dir.join("page-001.png");
        if settings.multi_page {
            let pattern = out_dir.join("page-%03d.png");
            command
                .arg(format!("--batch={}", pattern.display()))
                .arg("--batch-count")
                .arg(settings.max_pages.to_string());
        } else {
            let file = std::fs::File::create(&single).map_err(|err| {
                MpdfuError::Io(std::io::Error::new(
                    err.kind(),
                    format!("cannot create page image: {err}"),
                ))
            })?;
            command.stdout(file);
        }
        let output = run_bounded(&mut command, settings.timeout_secs)?;
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        if !output.success {
            return Err(helper_error("scanimage acquisition", &output));
        }
        observer.progress(1, 1, "page acquired");
        collect_pngs(out_dir)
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

impl WiaBackend {
    fn stage_script(dir: &Path) -> Result<PathBuf> {
        let path = dir.join("wia_capture.ps1");
        std::fs::write(&path, WIA_SCRIPT).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot stage the local WIA helper script: {err}"),
            ))
        })?;
        Ok(path)
    }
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
        match run_bounded(&mut command, 10) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(helper_error("PowerShell", &output)),
            Err(err) => Err(MpdfuError::unsupported(format!(
                "the WIA backend needs a local PowerShell installation: {err}"
            ))),
        }
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        self.availability()?;
        let work = unique_dir("wia-list")?;
        let script = Self::stage_script(&work)?;
        let mut command = Command::new(powershell_program());
        command
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-File")
            .arg(&script)
            .arg("-Mode")
            .arg("list");
        let output = run_bounded(&mut command, 30)?;
        let _ = std::fs::remove_dir_all(&work);
        if !output.success {
            return Err(helper_error("WIA device list", &output));
        }
        Ok(parse_device_lines(&output.stdout, self.id()))
    }

    fn capabilities(&self, device_id: &str) -> Result<ScannerCapabilities> {
        self.availability()?;
        let work = unique_dir("wia-caps")?;
        let script = Self::stage_script(&work)?;
        let mut command = Command::new(powershell_program());
        command
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-File")
            .arg(&script)
            .arg("-Mode")
            .arg("capabilities")
            .arg("-DeviceId")
            .arg(device_id);
        let output = run_bounded(&mut command, 30)?;
        let _ = std::fs::remove_dir_all(&work);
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
        let work = unique_dir("wia-acquire")?;
        let script = Self::stage_script(&work)?;
        let mut command = Command::new(powershell_program());
        command
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-File")
            .arg(&script)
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
            .arg("-MultiPage")
            .arg(settings.multi_page.to_string())
            .arg("-MaxPages")
            .arg(settings.max_pages.to_string());
        observer.progress(0, 1, "acquiring page");
        let output = run_bounded(&mut command, settings.timeout_secs)?;
        let _ = std::fs::remove_dir_all(&work);
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        if !output.success {
            return Err(helper_error("WIA acquisition", &output));
        }
        observer.progress(1, 1, "page acquired");
        collect_pngs(out_dir)
    }
}

/// macOS Image Capture adapter using a bundled Swift script.
///
/// The helper requires local Swift/ImageCaptureCore; where it is absent the
/// adapter reports a clear unavailable diagnostic instead of faking a scan.
#[derive(Debug, Default, Clone, Copy)]
pub struct ImageCaptureBackend;

impl ImageCaptureBackend {
    fn stage_script(dir: &Path) -> Result<PathBuf> {
        let path = dir.join("imagecapture.swift");
        std::fs::write(&path, IMAGE_CAPTURE_SCRIPT).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot stage the local Image Capture helper script: {err}"),
            ))
        })?;
        Ok(path)
    }
}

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
        match run_bounded(&mut command, 10) {
            Ok(output) if output.success => Ok(()),
            Ok(output) => Err(helper_error("Swift", &output)),
            Err(err) => Err(MpdfuError::unsupported(format!(
                "the Image Capture backend needs local Swift command-line tools: {err}"
            ))),
        }
    }

    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        self.availability()?;
        let work = unique_dir("imagecapture-list")?;
        let script = Self::stage_script(&work)?;
        let mut command = Command::new("swift");
        command.arg(&script).arg("list");
        let output = run_bounded(&mut command, 30)?;
        let _ = std::fs::remove_dir_all(&work);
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
        let work = unique_dir("imagecapture-acquire")?;
        let script = Self::stage_script(&work)?;
        let mut command = Command::new("swift");
        command
            .arg(&script)
            .arg("acquire")
            .arg(device_id)
            .arg(out_dir)
            .arg(settings.dpi.to_string())
            .arg(settings.multi_page.to_string())
            .arg(settings.max_pages.to_string());
        observer.progress(0, 1, "acquiring page");
        let output = run_bounded(&mut command, settings.timeout_secs)?;
        let _ = std::fs::remove_dir_all(&work);
        if observer.is_cancelled() {
            return Err(MpdfuError::cancelled("scan"));
        }
        if !output.success {
            return Err(helper_error("Image Capture acquisition", &output));
        }
        observer.progress(1, 1, "page acquired");
        collect_pngs(out_dir)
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
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().map(|h| (w, h)))
        .ok_or_else(|| MpdfuError::internal("mock dimensions do not fit"))?;
    let mut raw = Vec::with_capacity(pixels.0.saturating_mul(pixels.1).saturating_mul(3));
    for y in 0..pixels.1 {
        for x in 0..pixels.0 {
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
            u32::try_from(pixels.0).unwrap_or(0),
            u32::try_from(pixels.1).unwrap_or(0),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|err| MpdfuError::internal(format!("mock PNG encoding failed: {err}")))
}

#[allow(
    clippy::redundant_closure_for_method_calls,
    reason = "DirEntry::path borrows the entry, so a closure reads more clearly"
)]
fn collect_pngs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(MpdfuError::Io)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        })
        .collect();
    paths.sort();
    if paths.is_empty() {
        return Err(MpdfuError::unsupported(
            "the scanner helper produced no page images",
        ));
    }
    Ok(paths)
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

/// Build a bounded list of all non-test backends in stable order.
#[must_use]
pub fn platform_backends() -> Vec<Box<dyn ScannerBackend>> {
    vec![
        Box::new(SaneBackend),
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
        "sane" => Ok(Box::new(SaneBackend)),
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
