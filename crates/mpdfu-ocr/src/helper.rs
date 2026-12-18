//! Local OCR helper discovery, validation and invocation.
//!
//! The helper (Tesseract, Apache-2.0) is always a *separate local process*:
//! arguments are passed as an explicit argv vector, never through a shell,
//! and no network or telemetry flag is ever supplied. Language data is read
//! from an explicit local tessdata directory. Missing, unreadable or
//! checksum-mismatched helpers/data produce a typed diagnostic instead of a
//! crash or a silent fallback to fake recognition.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use image::{DynamicImage, GenericImage, GenericImageView, Rgba};
use mpdfu_runtime::{MpdfuError, Result};
use sha2::{Digest, Sha256};

use crate::langpack::LangpackStore;
use crate::options::OcrOptions;

/// File name of the English language data.
const ENGLISH_DATA: &str = "eng.traineddata";
/// File name of the orientation data used for rotated inputs.
const ORIENTATION_DATA: &str = "osd.traineddata";
/// Markers the helper prints when it could not honour the requested
/// languages or output configuration even though it exited with a success
/// status (without these, a missing pack would silently degrade to English
/// or to a non-TSV output).
const HELPER_STDERR_FAILURES: &[&str] = &[
    "failed loading language",
    "couldn't load any languages",
    "error opening data file",
    "cannot load",
    "read_params_file",
];
/// Hard timeout for one local recognition pass. The child is killed and
/// reaped when it exceeds this bound or a frontend cancels.
pub const OCR_HELPER_TIMEOUT: Duration = Duration::from_secs(300);

/// Output of one bounded helper process.
struct HelperRun {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Run `command` with piped output, live cancellation and a hard timeout.
fn run_helper_bounded(
    command: &mut Command,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<HelperRun> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|err| MpdfuError::usage(format!("the OCR helper could not be started: {err}")))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| MpdfuError::internal("OCR helper stdout was not captured"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| MpdfuError::internal("OCR helper stderr was not captured"))?;
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + OCR_HELPER_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.is_some_and(|is_cancelled| is_cancelled()) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(MpdfuError::cancelled("ocr"));
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(MpdfuError::Cancelled {
                        operation: "ocr".to_owned(),
                        action: "the local OCR helper timed out; check the helper and retry"
                            .to_owned(),
                    });
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(MpdfuError::internal(format!(
                    "could not poll the OCR helper: {err}"
                )));
            }
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| MpdfuError::internal("OCR helper stdout reader panicked"))?
        .map_err(|err| MpdfuError::internal(format!("could not read OCR helper stdout: {err}")))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| MpdfuError::internal("OCR helper stderr reader panicked"))?
        .map_err(|err| MpdfuError::internal(format!("could not read OCR helper stderr: {err}")))?;
    Ok(HelperRun {
        status,
        stdout,
        stderr,
    })
}

/// Minimum `Orientation confidence:` before a detected quarter turn is
/// applied. Sparse upright text can be guessed upside-down with a
/// confidence around 1 (observed 0.94 and 1.09 with a bogus script), while
/// genuine detections on real pages score about 1.9 and higher.
const MIN_ORIENTATION_CONFIDENCE: f64 = 1.5;

/// One recognised word and its box in source-image pixels (top-left origin).
#[derive(Debug, Clone, PartialEq)]
pub struct OcrWordBox {
    /// Recognised text.
    pub text: String,
    /// Left edge in pixels.
    pub left: u32,
    /// Top edge in pixels.
    pub top: u32,
    /// Box width in pixels.
    pub width: u32,
    /// Box height in pixels.
    pub height: u32,
    /// Recognition confidence (0..100).
    pub confidence: f32,
    /// Line identifier used for skew estimation.
    pub line: u32,
    /// Block identifier (line numbers restart per block).
    pub block: u32,
    /// Paragraph identifier within the block.
    pub paragraph: u32,
}

/// Result of recognising one raster page.
#[derive(Debug, Clone, PartialEq)]
pub struct OcrPageResult {
    /// Recognised words in reading order.
    pub words: Vec<OcrWordBox>,
    /// Source image width in pixels.
    pub width_px: u32,
    /// Source image height in pixels.
    pub height_px: u32,
    /// Skew measured before correction, in degrees.
    pub observed_skew: f64,
    /// Estimated residual skew in degrees after preprocessing.
    pub skew_degrees: f64,
    /// Orientation correction applied, in clockwise degrees.
    pub rotation_applied: i32,
}

/// A validated local helper plus its language-data directory.
///
/// When the requested language data spans more than one local directory
/// (the primary tessdata directory plus packs installed in the per-user
/// store), [`Helper::resolve`] stages a merged view in a temporary
/// directory that is deleted when this value is dropped.
#[derive(Debug)]
pub struct Helper {
    path: PathBuf,
    version: String,
    tessdata: PathBuf,
    staged: Option<PathBuf>,
}

impl Helper {
    /// Locate and validate the OCR helper and its English data.
    ///
    /// Search order for the executable: explicit option, `MPDFU_TESSERACT`,
    /// then `tesseract`/`tesseract.exe` on `PATH`. The tessdata directory
    /// comes from the explicit option, `TESSDATA_PREFIX`, the installed
    /// language-pack store (`<config-dir>/tessdata`), a `tessdata` directory
    /// next to the helper, or a standard system location. Requested
    /// languages that only exist in the pack store are merged into a
    /// temporary directory (an ordinary writable staging copy, deleted when
    /// this value is dropped) so a single helper invocation sees them all.
    ///
    /// # Errors
    /// A usage-category error with an actionable message when the helper is
    /// missing, cannot be started, fails its checksum, its English data is
    /// absent or malformed, or a requested language has no local data.
    pub fn resolve(options: &OcrOptions) -> Result<Self> {
        Self::resolve_with_cancel(options, None)
    }

    /// Resolve a helper while honoring the active operation's cancellation.
    ///
    /// # Errors
    /// A typed setup or cancellation error.
    pub fn resolve_with_cancel(
        options: &OcrOptions,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Self> {
        let path = locate_helper(options.helper.as_deref())?;
        if let Some(expected) = options.helper_sha256.as_deref() {
            let actual = sha256_file(&path)?;
            if !expected.eq_ignore_ascii_case(&actual) {
                return Err(MpdfuError::usage(format!(
                    "the OCR helper at '{}' failed its integrity check (expected SHA-256 {expected}, got {actual}); reinstall or reconfigure the local helper",
                    path.display()
                )));
            }
        }
        let mut version_command = Command::new(&path);
        version_command.arg("--version");
        let output = run_helper_bounded(&mut version_command, cancel)?;
        if !output.status.success() {
            return Err(MpdfuError::usage(format!(
                "the OCR helper at '{}' did not respond to --version; check that it is a usable local executable",
                path.display()
            )));
        }
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let version = combined
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("tesseract"))
            .unwrap_or("tesseract (version unknown)")
            .trim()
            .to_owned();
        let primary = locate_tessdata(options, &path)?;
        validate_english_data(&primary)?;
        let (tessdata, staged) = effective_tessdata(&primary, options)?;
        Ok(Self {
            path,
            version,
            tessdata,
            staged,
        })
    }

    /// Version line reported by the helper.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Local tessdata directory in use.
    #[must_use]
    pub fn tessdata(&self) -> &Path {
        &self.tessdata
    }

    /// Recognise one image and return word boxes.
    ///
    /// The helper is invoked with explicit argv and a fixed page-segmentation
    /// mode; user text is never interpolated into a command string.
    ///
    /// # Errors
    /// Usage error when the helper fails or emits unparseable output.
    pub fn recognize(
        &self,
        image: &Path,
        languages: &[String],
        psm: u32,
    ) -> Result<Vec<OcrWordBox>> {
        self.recognize_with_cancel(image, languages, psm, None)
    }

    /// Recognise one image with a live cancellation token.
    ///
    /// The helper process is polled while it runs; a cancellation request
    /// kills and reaps it and returns exit `8` with no output.
    ///
    /// # Errors
    /// Cancellation, timeout, usage, or unparseable helper output.
    pub fn recognize_with_cancel(
        &self,
        image: &Path,
        languages: &[String],
        psm: u32,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<Vec<OcrWordBox>> {
        let langs = languages.join("+");
        let mut command = Command::new(&self.path);
        command
            .arg(image)
            .arg("stdout")
            .arg("-l")
            .arg(&langs)
            .arg("--psm")
            .arg(psm.to_string())
            .arg("tsv")
            .env("TESSDATA_PREFIX", &self.tessdata)
            // One thread per helper process: bounded page-level parallelism
            // already uses the available cores, so extra OpenMP threads would
            // only oversubscribe and add scheduling overhead.
            .env("OMP_THREAD_LIMIT", "1");
        let output = run_helper_bounded(&mut command, cancel)?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            let detail = detail.trim();
            return Err(MpdfuError::usage(format!(
                "the OCR helper failed on '{}': {}",
                image.display(),
                if detail.is_empty() {
                    "no diagnostic was provided"
                } else {
                    detail
                }
            )));
        }
        // The helper exits 0 and only warns on stderr when a requested
        // language or output configuration could not be loaded; never fall
        // back to English (or to a different output format) silently.
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        if let Some(marker) = HELPER_STDERR_FAILURES
            .iter()
            .copied()
            .find(|marker| stderr.contains(*marker))
        {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(MpdfuError::usage(format!(
                "the OCR helper could not honour the requested languages/configuration ({marker}) for '{}': {}; install the missing pack with 'mpdfu langpack install --dir <DIR> --lang <CODE>' or pass --tessdata <DIR> pointing at complete language data",
                image.display(),
                detail.trim()
            )));
        }
        parse_tsv(&String::from_utf8_lossy(&output.stdout))
    }

    /// Ask the helper for the page orientation (clockwise degrees to make
    /// the page upright) when the optional orientation data is installed.
    /// Returns `0` when the data or the output is unavailable or unusable.
    #[must_use]
    pub fn orientation(&self, image: &Path) -> i32 {
        self.orientation_with_cancel(image, None).unwrap_or(0)
    }

    /// Detect orientation while honoring a live cancellation request.
    ///
    /// # Errors
    /// Cancellation or helper-process errors.
    pub fn orientation_with_cancel(
        &self,
        image: &Path,
        cancel: Option<&dyn Fn() -> bool>,
    ) -> Result<i32> {
        if !self.tessdata.join(ORIENTATION_DATA).is_file() {
            return Ok(0);
        }
        let mut command = Command::new(&self.path);
        command
            .arg(image)
            .arg("stdout")
            .arg("-l")
            .arg("osd")
            .arg("--psm")
            .arg("0")
            .env("TESSDATA_PREFIX", &self.tessdata)
            .env("OMP_THREAD_LIMIT", "1");
        let output = run_helper_bounded(&mut command, cancel)?;
        if !output.status.success() {
            return Ok(0);
        }
        Ok(parse_osd_rotation(&String::from_utf8_lossy(&output.stdout)))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(dir) = self.staged.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Parse the helper's orientation-detection output into the clockwise
/// rotation that makes the page upright.
///
/// The helper reports `Rotate: <DEG>` directly and, on some builds,
/// `Orientation in degrees: <DEG>` (the text's own orientation, which is
/// corrected by `(360 - degrees) % 360`). A detection is only trusted when
/// its `Orientation confidence:` clears [`MIN_ORIENTATION_CONFIDENCE`]:
/// sparse upright text can be guessed "upside down" with a confidence
/// around 1, while genuine detections score about 1.9 and higher.
/// Unusable, missing, or low-confidence output yields `0`, i.e. "leave the
/// page as it is".
#[must_use]
pub fn parse_osd_rotation(text: &str) -> i32 {
    parse_osd(text).map_or(0, |(degrees, _confidence)| degrees)
}

/// Parse `(rotation, confidence)` from the helper's orientation output;
/// `None` when the output cannot be trusted.
fn parse_osd(text: &str) -> Option<(i32, f64)> {
    let mut orientation = None;
    let mut rotate = None;
    let mut confidence = 0.0_f64;
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("Rotate:") {
            if let Ok(degrees) = value.trim().parse::<i32>() {
                rotate = Some(degrees.rem_euclid(360));
            }
        } else if let Some(value) = line.strip_prefix("Orientation in degrees:") {
            if let Ok(degrees) = value.trim().parse::<i32>() {
                orientation = Some(degrees.rem_euclid(360));
            }
        } else if let Some(value) = line.strip_prefix("Orientation confidence:") {
            if let Ok(value) = value.trim().parse::<f64>() {
                confidence = value;
            }
        }
    }
    let degrees = match rotate {
        Some(rotate) => rotate,
        None => orientation.map(|degrees| (360 - degrees).rem_euclid(360))?,
    };
    if confidence < MIN_ORIENTATION_CONFIDENCE {
        return None;
    }
    Some((degrees, confidence))
}

fn locate_helper(explicit: Option<&Path>) -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = explicit {
        if !path.is_file() {
            return Err(MpdfuError::usage(format!(
                "the OCR helper '{}' does not exist or is not a file; check --helper",
                path.display()
            )));
        }
        candidates.push(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os("MPDFU_TESSERACT") {
        if !path.is_empty() {
            candidates.push(PathBuf::from(path));
        }
    }
    let names = ["tesseract.exe", "tesseract"];
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    candidates.push(candidate);
                }
            }
        }
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(MpdfuError::usage(
        "no local OCR helper was found; install one, add it to PATH, or pass --helper <PATH>",
    ))
}

fn locate_tessdata(options: &OcrOptions, helper: &Path) -> Result<PathBuf> {
    if let Some(dir) = options.tessdata.as_deref() {
        return Ok(dir.to_path_buf());
    }
    if let Some(dir) = std::env::var_os("TESSDATA_PREFIX") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    // The per-user language-pack store wins once it carries English data,
    // so packs installed with `langpack install` are visible directly.
    let store = pack_store(options);
    if store.join(ENGLISH_DATA).is_file() {
        return Ok(store);
    }
    if let Some(parent) = helper.parent() {
        let adjacent = parent.join("tessdata");
        if adjacent.join(ENGLISH_DATA).is_file() {
            return Ok(adjacent);
        }
    }
    // Standard system locations used by the per-platform helper packages.
    let candidates = [
        "/usr/share/tesseract-ocr/5/tessdata",
        "/usr/share/tesseract-ocr/4.00/tessdata",
        "/usr/share/tessdata",
        "/usr/local/share/tessdata",
        "/opt/homebrew/share/tessdata",
    ];
    for candidate in candidates {
        let path = PathBuf::from(candidate);
        if path.join(ENGLISH_DATA).is_file() {
            return Ok(path);
        }
    }
    Err(MpdfuError::usage(
        "no OCR language-data directory was found; pass --tessdata <DIR>",
    ))
}

/// The installed language-pack store for the effective config directory.
fn pack_store(options: &OcrOptions) -> PathBuf {
    LangpackStore::new(options.config_dir.as_deref())
        .dir()
        .to_path_buf()
}

/// Resolve the tessdata directory the helper should run against.
///
/// When every requested language (plus the orientation data, when
/// orientation handling is enabled) already lives in `primary`, `primary`
/// is used unchanged. Otherwise a merged temporary directory is staged that
/// combines the primary data with the packs installed in the per-user
/// store; requesting a language that exists in neither place is a clear
/// usage error instead of a silent English fallback.
///
/// # Errors
/// Usage error when a requested language has no local data anywhere.
fn effective_tessdata(primary: &Path, options: &OcrOptions) -> Result<(PathBuf, Option<PathBuf>)> {
    let store = pack_store(options);
    let mut missing: Vec<&String> = Vec::new();
    for code in &options.languages {
        if !primary.join(format!("{code}.traineddata")).is_file() && !missing.contains(&code) {
            missing.push(code);
        }
    }
    let orientation_missing =
        options.orientation.enabled() && !primary.join(ORIENTATION_DATA).is_file();
    if missing.is_empty() && !orientation_missing {
        return Ok((primary.to_path_buf(), None));
    }
    let mut extras: Vec<(PathBuf, String)> = Vec::new();
    for code in missing {
        let source = store.join(format!("{code}.traineddata"));
        if !source.is_file() {
            return Err(MpdfuError::usage(format!(
                "OCR language data for '{code}' was not found in '{}' and is not installed in the local pack store '{}'; install it first with 'mpdfu langpack install --dir <DIR> --lang {code}'",
                primary.display(),
                store.display()
            )));
        }
        extras.push((source, format!("{code}.traineddata")));
    }
    if orientation_missing {
        let source = store.join(ORIENTATION_DATA);
        if source.is_file() {
            extras.push((source, ORIENTATION_DATA.to_owned()));
        }
    }
    if extras.is_empty() {
        return Ok((primary.to_path_buf(), None));
    }
    let staged = stage_tessdata(primary, &options.languages, &extras)?;
    Ok((staged.clone(), Some(staged)))
}

/// Copy the primary English/orientation/requested data plus `extras` into a
/// fresh temporary directory and return its path.
///
/// # Errors
/// Usage error when the directory cannot be created or a file cannot be
/// copied; the partially staged directory is removed before returning.
fn stage_tessdata(
    primary: &Path,
    languages: &[String],
    extras: &[(PathBuf, String)],
) -> Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = mpdfu_runtime::config::temp_dir().join(format!(
        "mpdfu-ocr-langdata-{}-{sequence}",
        std::process::id()
    ));
    if let Err(err) = std::fs::create_dir_all(&dir) {
        return Err(MpdfuError::Io(err));
    }
    let mut sources: Vec<PathBuf> =
        vec![primary.join(ENGLISH_DATA), primary.join(ORIENTATION_DATA)];
    for code in languages {
        sources.push(primary.join(format!("{code}.traineddata")));
    }
    let result = (|| -> Result<()> {
        for source in &sources {
            if source.is_file() {
                copy_data_file(source, &dir)?;
            }
        }
        for (source, _) in extras {
            copy_data_file(source, &dir)?;
        }
        // The helper's output configuration (`configs/tsv` and friends)
        // must travel with the data, or recognisers silently fall back to
        // plain text instead of the TSV the parser expects.
        for config_dir in ["configs", "tessconfigs"] {
            let source = primary.join(config_dir);
            if source.is_dir() {
                copy_data_tree(&source, &dir.join(config_dir))?;
            }
        }
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(err);
    }
    Ok(dir)
}

fn copy_data_file(source: &Path, dir: &Path) -> Result<()> {
    let name = source.file_name().ok_or_else(|| {
        MpdfuError::usage(format!(
            "language data '{}' has no file name",
            source.display()
        ))
    })?;
    std::fs::copy(source, dir.join(name)).map_err(MpdfuError::Io)?;
    Ok(())
}

/// Copy a small configuration tree (files only) into `target`.
fn copy_data_tree(source: &Path, target: &Path) -> Result<()> {
    std::fs::create_dir_all(target).map_err(MpdfuError::Io)?;
    for entry in std::fs::read_dir(source).map_err(MpdfuError::Io)? {
        let entry = entry.map_err(MpdfuError::Io)?;
        let path = entry.path();
        if path.is_file() {
            std::fs::copy(&path, target.join(entry.file_name())).map_err(MpdfuError::Io)?;
        }
    }
    Ok(())
}

/// Validate the presence and basic format of the bundled English data.
///
/// # Errors
/// Usage error when the file is missing, too small, or has the wrong header.
pub fn validate_english_data(tessdata: &Path) -> Result<()> {
    let path = tessdata.join(ENGLISH_DATA);
    let bytes = std::fs::read(&path).map_err(|_| {
        MpdfuError::usage(format!(
            "OCR English language data is missing at '{}'; install the local English data or pass --tessdata <DIR>",
            path.display()
        ))
    })?;
    if bytes.len() < 1024 || bytes.get(..4) != Some([0x18, 0x00, 0x00, 0x00].as_slice()) {
        return Err(MpdfuError::usage(format!(
            "OCR English language data at '{}' is not a valid traineddata file",
            path.display()
        )));
    }
    Ok(())
}

fn parse_tsv(text: &str) -> Result<Vec<OcrWordBox>> {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or_default();
    let columns: Vec<&str> = header.split('\t').collect();
    let column = |name: &str| columns.iter().position(|item| *item == name);
    let (Some(left), Some(top), Some(width), Some(height), Some(conf), Some(text_col)) = (
        column("left"),
        column("top"),
        column("width"),
        column("height"),
        column("conf"),
        column("text"),
    ) else {
        return Err(MpdfuError::usage(
            "the OCR helper returned an unexpected TSV format",
        ));
    };
    let level = column("level");
    let line_col = column("line");
    let block_col = column("block_num");
    let par_col = column("par_num");
    let field = |parts: &[&str], index: Option<usize>| -> u32 {
        index
            .and_then(|index| parts.get(index))
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0)
    };
    let mut words = Vec::new();
    for line in lines {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() <= text_col {
            continue;
        }
        if level.is_some_and(|level| field(&parts, Some(level)) != 5) {
            continue;
        }
        let word = parts[text_col].trim();
        if word.is_empty() {
            continue;
        }
        words.push(OcrWordBox {
            text: word.to_owned(),
            left: field(&parts, Some(left)),
            top: field(&parts, Some(top)),
            width: field(&parts, Some(width)),
            height: field(&parts, Some(height)),
            confidence: parts
                .get(conf)
                .and_then(|value| value.parse::<f32>().ok())
                .unwrap_or(0.0),
            line: field(&parts, line_col),
            block: field(&parts, block_col),
            paragraph: field(&parts, par_col),
        });
    }
    Ok(words)
}

/// SHA-256 of a local file, as lowercase hex.
///
/// # Errors
/// I/O error when the file cannot be read.
pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).map_err(MpdfuError::Io)?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(*byte >> 4)]));
        out.push(char::from(HEX[usize::from(*byte & 0x0f)]));
    }
    out
}

/// Estimate the baseline slope of the recognised lines, in degrees.
///
/// Lines with fewer than three words are ignored; the median of the remaining
/// slopes is used so one bad line cannot dominate the result.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "line word counts are small and exactly representable as f64"
)]
pub fn estimate_skew(words: &[OcrWordBox]) -> f64 {
    // Group words into visual lines by their baseline (the bottom of a word
    // box). Tesseract's `line_num` is not reliable for dense text (it often
    // reports one line for a whole block), so clustering is more robust.
    let median_height = {
        let mut heights: Vec<u32> = words.iter().map(|word| word.height).collect();
        heights.sort_unstable();
        heights.get(heights.len() / 2).copied().unwrap_or(0)
    };
    let tolerance = (f64::from(median_height) * 0.6).max(2.0);
    let mut clusters: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut sorted: Vec<(f64, f64)> = words
        .iter()
        .map(|word| {
            (
                f64::from(word.left) + f64::from(word.width) / 2.0,
                f64::from(word.top + word.height),
            )
        })
        .collect();
    sorted.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (x, y) in &sorted {
        if let Some(cluster) = clusters.iter_mut().find(|cluster| {
            let mean = cluster.iter().map(|point| point.1).sum::<f64>() / cluster.len() as f64;
            (mean - *y).abs() <= tolerance
        }) {
            cluster.push((*x, *y));
        } else {
            clusters.push(vec![(*x, *y)]);
        }
    }
    let mut slopes: Vec<f64> = Vec::new();
    for points in clusters {
        if points.len() < 3 {
            continue;
        }
        let mean_x = points.iter().map(|point| point.0).sum::<f64>() / points.len() as f64;
        let mean_y = points.iter().map(|point| point.1).sum::<f64>() / points.len() as f64;
        let mut numerator = 0.0;
        let mut denominator = 0.0;
        for (x, y) in &points {
            numerator += (*x - mean_x) * (*y - mean_y);
            denominator += (*x - mean_x) * (*x - mean_x);
        }
        if denominator > 1.0 && numerator.is_finite() {
            slopes.push((numerator / denominator).atan().to_degrees());
        }
    }
    slopes.sort_by(f64::total_cmp);
    if slopes.is_empty() {
        return 0.0;
    }
    let middle = slopes.len() / 2;
    if slopes.len() % 2 == 1 {
        slopes[middle]
    } else {
        f64::midpoint(slopes[middle - 1], slopes[middle])
    }
}

/// Estimate the correction angle from the image's row-ink profile.
///
/// For each candidate angle the image is rotated and the sum of squared dark
/// pixel counts per row is measured. Horizontal text maximises this score,
/// so the best candidate is the angle to apply. This avoids relying on the
/// helper's word boxes, whose per-line grouping is unreliable for dense
/// text. The returned angle uses the same sign convention as
/// [`deskew_image`]: apply it directly to correct the page.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "angle steps and sample dimensions are small, bounded positive values"
)]
pub fn estimate_image_skew(image: &DynamicImage) -> f64 {
    let scale = (400.0 / f64::from(image.width())).min(1.0);
    let width = ((f64::from(image.width()) * scale).max(1.0)) as u32;
    let height = ((f64::from(image.height()) * scale).max(1.0)) as u32;
    let sample = image.resize_exact(width, height, image::imageops::FilterType::Nearest);
    let gray = DynamicImage::ImageRgba8(sample.grayscale().to_rgba8());
    let mut best_score = f64::NEG_INFINITY;
    let mut best_angle = 0.0;
    let mut angle = -6.0_f64;
    while angle <= 6.0 + f64::EPSILON {
        let rotated = deskew_image(&gray, angle);
        let mut score = 0.0;
        for row in 0..rotated.height() {
            let mut count = 0_u32;
            for column in 0..rotated.width() {
                if rotated.get_pixel(column, row).0[0] < 160 {
                    count = count.saturating_add(1);
                }
            }
            score += f64::from(count) * f64::from(count);
        }
        if score > best_score {
            best_score = score;
            best_angle = angle;
        }
        angle += 0.25;
    }
    best_angle
}

/// Rotate an image to correct a measured skew, keeping the original canvas.
///
/// Uses an inverse affine map with nearest-neighbour sampling so no extra
/// dependency or unsafe code is needed. Pixels outside the rotated source
/// stay white.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "source coordinates are checked to be in range before the cast"
)]
pub fn deskew_image(image: &DynamicImage, degrees: f64) -> DynamicImage {
    if degrees.abs() < 0.01 || !degrees.is_finite() {
        return image.clone();
    }
    let (width, height) = image.dimensions();
    let mut canvas = white_canvas(width, height);
    let center_x = f64::from(width) / 2.0;
    let center_y = f64::from(height) / 2.0;
    let radians = degrees.to_radians();
    // `f64::sin_cos` returns `(sin, cos)` — not `(cos, sin)`.
    let (sin, cos) = radians.sin_cos();
    for y in 0..height {
        for x in 0..width {
            let dx = f64::from(x) - center_x;
            let dy = f64::from(y) - center_y;
            let source_x = center_x + dx * cos + dy * sin;
            let source_y = center_y - dx * sin + dy * cos;
            if source_x < 0.0 || source_y < 0.0 {
                continue;
            }
            let source_x = source_x as u32;
            let source_y = source_y as u32;
            if source_x >= width || source_y >= height {
                continue;
            }
            canvas.put_pixel(x, y, image.get_pixel(source_x, source_y));
        }
    }
    canvas
}

/// Map word boxes recognised on a deskewed raster back onto the raster the
/// deskew was applied to, i.e. the inverse transform of [`deskew_image`].
///
/// The deskewed raster is what the helper sees; the page image keeps the
/// original (skewed) ink, so the invisible text layer must be placed where
/// that ink actually is. Boxes are mapped corner-wise and re-bounded, which
/// keeps them axis-aligned within about a pixel of the exact transform.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "box coordinates are small pixel values clamped to the canvas before the cast"
)]
pub fn undo_deskew_words(
    words: Vec<OcrWordBox>,
    degrees: f64,
    width: u32,
    height: u32,
) -> Vec<OcrWordBox> {
    if !degrees.is_finite() || degrees.abs() < 0.01 {
        return words;
    }
    let center_x = f64::from(width) / 2.0;
    let center_y = f64::from(height) / 2.0;
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    words
        .into_iter()
        .map(|mut word| {
            let corners = [
                (f64::from(word.left), f64::from(word.top)),
                (f64::from(word.left + word.width), f64::from(word.top)),
                (f64::from(word.left), f64::from(word.top + word.height)),
                (
                    f64::from(word.left + word.width),
                    f64::from(word.top + word.height),
                ),
            ];
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (x, y) in corners {
                let dx = x - center_x;
                let dy = y - center_y;
                // Inverse of the destination-to-source map deskew_image
                // applies per pixel: source -> destination is the transpose.
                let source_x = center_x + dx * cos + dy * sin;
                let source_y = center_y - dx * sin + dy * cos;
                min_x = min_x.min(source_x);
                min_y = min_y.min(source_y);
                max_x = max_x.max(source_x);
                max_y = max_y.max(source_y);
            }
            let clamp_x = |value: f64| value.clamp(0.0, f64::from(width)) as u32;
            let clamp_y = |value: f64| value.clamp(0.0, f64::from(height)) as u32;
            let left = clamp_x(min_x);
            let top = clamp_y(min_y);
            word.left = left;
            word.top = top;
            word.width = clamp_x(max_x).saturating_sub(left);
            word.height = clamp_y(max_y).saturating_sub(top);
            word
        })
        .collect()
}

/// Map word boxes recognised on a rotated raster back onto the original
/// page image, i.e. the inverse transform of [`rotate_orientation`].
///
/// `rotated_width`/`rotated_height` are the dimensions of the raster the
/// words were recognised on; for 90°/270° the source image is the transpose.
#[must_use]
pub fn unrotate_words(
    words: Vec<OcrWordBox>,
    clockwise_degrees: i32,
    rotated_width: u32,
    rotated_height: u32,
) -> Vec<OcrWordBox> {
    match clockwise_degrees.rem_euclid(360) {
        90 => words
            .into_iter()
            .map(|mut word| {
                let left = word.left;
                let width = word.width;
                word.left = word.top;
                word.top = rotated_width.saturating_sub(left.saturating_add(width));
                word.width = word.height;
                word.height = width;
                word
            })
            .collect(),
        180 => words
            .into_iter()
            .map(|mut word| {
                word.left = rotated_width.saturating_sub(word.left.saturating_add(word.width));
                word.top = rotated_height.saturating_sub(word.top.saturating_add(word.height));
                word
            })
            .collect(),
        270 => words
            .into_iter()
            .map(|mut word| {
                let old_left = word.left;
                let old_top = word.top;
                let old_width = word.width;
                let old_height = word.height;
                word.left = rotated_height.saturating_sub(old_top.saturating_add(old_height));
                word.top = old_left;
                word.width = old_height;
                word.height = old_width;
                word
            })
            .collect(),
        _ => words,
    }
}

/// Apply a multiple-of-90 orientation correction.
#[must_use]
pub fn rotate_orientation(image: &DynamicImage, clockwise_degrees: i32) -> DynamicImage {
    match clockwise_degrees.rem_euclid(360) {
        90 => image.rotate90(),
        180 => image.rotate180(),
        270 => image.rotate270(),
        _ => image.clone(),
    }
}

/// White background helper used by fixtures and previews.
#[must_use]
pub fn white_canvas(width: u32, height: u32) -> DynamicImage {
    DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        width,
        height,
        Rgba([255, 255, 255, 255]),
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        OcrWordBox, deskew_image, estimate_image_skew, estimate_skew, hex_lower,
        parse_osd_rotation, parse_tsv, undo_deskew_words, unrotate_words, white_canvas,
    };
    use image::{DynamicImage, GenericImage, GenericImageView};
    use std::path::PathBuf;

    fn word(line: u32, left: u32, top: u32) -> OcrWordBox {
        OcrWordBox {
            text: "word".to_owned(),
            left,
            top,
            width: 40,
            height: 20,
            confidence: 95.0,
            line,
            block: 1,
            paragraph: 1,
        }
    }

    fn boxed(left: u32, top: u32, width: u32, height: u32) -> OcrWordBox {
        OcrWordBox {
            text: "word".to_owned(),
            left,
            top,
            width,
            height,
            confidence: 95.0,
            line: 0,
            block: 1,
            paragraph: 1,
        }
    }

    /// A white square with a dark 2x2 marker near the top-left corner.
    fn marker_image() -> DynamicImage {
        let mut canvas = white_canvas(40, 40);
        for (x, y) in [(2, 3), (3, 3), (2, 4), (3, 4)] {
            canvas.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
        }
        canvas
    }

    fn dark_centroid(image: &DynamicImage) -> (f64, f64) {
        let (mut sum_x, mut sum_y, mut count) = (0.0, 0.0, 0.0);
        for y in 0..image.height() {
            for x in 0..image.width() {
                if image.get_pixel(x, y).0[0] < 128 {
                    sum_x += f64::from(x);
                    sum_y += f64::from(y);
                    count += 1.0;
                }
            }
        }
        assert!(count > 0.0, "the marker must survive the transform");
        (sum_x / count, sum_y / count)
    }

    /// Independent forward rotation (every source pixel is written to its
    /// destination) used to build fixtures that cannot share a bug with
    /// `deskew_image`'s inverse mapping.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "destination coordinates are bounds-checked before the cast"
    )]
    fn rotate_forward(image: &DynamicImage, degrees: f64) -> DynamicImage {
        let (width, height) = image.dimensions();
        let mut canvas = white_canvas(width, height);
        let center_x = f64::from(width) / 2.0;
        let center_y = f64::from(height) / 2.0;
        let (sin, cos) = degrees.to_radians().sin_cos();
        for y in 0..height {
            for x in 0..width {
                let dx = f64::from(x) - center_x;
                let dy = f64::from(y) - center_y;
                let dest_x = center_x + dx * cos - dy * sin;
                let dest_y = center_y + dx * sin + dy * cos;
                if dest_x < 0.0 || dest_y < 0.0 {
                    continue;
                }
                let dest_x = dest_x as u32;
                let dest_y = dest_y as u32;
                if dest_x >= width || dest_y >= height {
                    continue;
                }
                canvas.put_pixel(dest_x, dest_y, image.get_pixel(x, y));
            }
        }
        canvas
    }

    #[test]
    fn tsv_parser_reads_word_rows_only() {
        let tsv = "level\tpage_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   1\t1\t0\t0\t100\t100\t-1\t\n\
                   5\t1\t10\t20\t30\t12\t96.5\tHello\n\
                   5\t1\t50\t20\t30\t12\t96.5\tworld\n";
        let words = parse_tsv(tsv).unwrap_or_default();
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].text, "Hello");
        assert_eq!(words[1].left, 50);
    }

    #[test]
    fn skew_is_measured_from_multiple_words() {
        assert!(estimate_skew(&[]).abs() < f64::EPSILON);
        let flat = vec![word(0, 10, 50), word(0, 100, 50), word(0, 200, 50)];
        assert!(estimate_skew(&flat).abs() < 0.01);
        let sloped = vec![word(0, 10, 50), word(0, 100, 45), word(0, 200, 40)];
        assert!(estimate_skew(&sloped).abs() > 1.0);
    }

    #[test]
    fn hex_encoding_is_lowercase() {
        assert_eq!(hex_lower(&[0x00, 0x1a, 0xff]), "001aff");
    }

    /// Regression for the swapped `sin_cos` destructuring: `deskew_image`
    /// must rotate by exactly the requested angle (checked against the
    /// image crate's independent right-angle rotations).
    #[test]
    fn deskew_image_rotates_content_by_the_requested_angle() {
        let image = marker_image();
        let original = dark_centroid(&image);
        for (degrees, reference) in [
            (90.0, image.rotate90()),
            (180.0, image.rotate180()),
            (-90.0, image.rotate270()),
        ] {
            let corrected = deskew_image(&image, degrees);
            let got = dark_centroid(&corrected);
            let want = dark_centroid(&reference);
            assert!(
                (got.0 - want.0).abs() <= 1.5 && (got.1 - want.1).abs() <= 1.5,
                "deskew_image({degrees}) put the marker at {got:?}, expected {want:?}"
            );
            let moved = ((got.0 - original.0).powi(2) + (got.1 - original.1).powi(2)).sqrt();
            assert!(
                moved > 20.0,
                "deskew_image({degrees}) barely moved the marker ({moved:.1}px)"
            );
        }
    }

    /// The row-profile estimator must report the correction for known
    /// skews produced by the independent forward rotation above, in both
    /// directions.
    #[test]
    fn estimate_image_skew_reports_a_known_three_degree_skew() {
        let mut bars = white_canvas(240, 160);
        for band in 0..5 {
            let top = 12 + band * 28;
            for y in top..top + 8 {
                for x in 10..230 {
                    bars.put_pixel(x, y, image::Rgba([20, 20, 20, 255]));
                }
            }
        }
        for fixture_degrees in [3.0, -3.0] {
            // The fixture is rotated by a known angle, so the correction
            // the estimator must report is the opposite angle.
            let expected = -fixture_degrees;
            let skewed = rotate_forward(&bars, fixture_degrees);
            let correction = estimate_image_skew(&skewed);
            assert!(
                (correction + fixture_degrees).abs() <= 0.5,
                "for a {fixture_degrees} degree fixture expected a correction near \
                 {expected} degrees, got {correction}"
            );
            let residual = estimate_image_skew(&deskew_image(&skewed, correction));
            assert!(
                residual.abs() <= 0.5,
                "applying the correction must leave at most 0.5 degrees, got {residual}"
            );
        }
    }

    #[test]
    fn osd_rotation_parses_the_helper_output() {
        // Captured shape of the pinned helper's orientation output.
        assert_eq!(
            parse_osd_rotation(
                "Page number: 0\nOrientation in degrees: 270\nRotate: 90\n\
                 Orientation confidence: 2.05\nScript: Latin\nScript confidence: 2.22\n"
            ),
            90
        );
        assert_eq!(
            parse_osd_rotation(
                "Orientation in degrees: 90\nRotate: 270\nOrientation confidence: 5.32\n"
            ),
            270
        );
        assert_eq!(
            parse_osd_rotation(
                "Orientation in degrees: 180\nRotate: 180\nOrientation confidence: 6.39\n"
            ),
            180
        );
        assert_eq!(
            parse_osd_rotation(
                "Orientation in degrees: 0\nRotate: 0\nOrientation confidence: 5.98\n"
            ),
            0
        );
        // Fallback when only the text orientation is reported.
        assert_eq!(
            parse_osd_rotation("Orientation in degrees: 270\nOrientation confidence: 4.82\n"),
            90
        );
        // Sparse upright text can be guessed upside-down: the captured
        // low-confidence false positive must leave the page untouched.
        assert_eq!(
            parse_osd_rotation(
                "Orientation in degrees: 180\nRotate: 180\n\
                 Orientation confidence: 0.94\nScript: Katakana\nScript confidence: 0.00\n"
            ),
            0
        );
        // Unusable or incomplete output leaves the page untouched instead
        // of guessing.
        assert_eq!(parse_osd_rotation(""), 0);
        assert_eq!(parse_osd_rotation("Page number: 0\nRotate: later\n"), 0);
        assert_eq!(parse_osd_rotation("nothing useful here\n"), 0);
        assert_eq!(
            parse_osd_rotation("Orientation in degrees: 90\nRotate: 270\n"),
            0,
            "a detection without a confidence line cannot be trusted"
        );
    }

    /// Boxes recognised on a rotated raster must land back on the original
    /// image; the forward rotation here is independent of the product code.
    #[test]
    fn word_boxes_map_back_through_right_angle_rotations() {
        let (source_w, source_h) = (100_u32, 200_u32);
        let (left, top, width, height) = (10_u32, 50_u32, 20_u32, 20_u32);
        let (right, bottom) = (left + width, top + height);
        for degrees in [90_i32, 180, 270] {
            let (rotated_w, rotated_h, x0, y0, w0, h0) = if degrees == 90 {
                (source_h, source_w, source_h - bottom, left, height, width)
            } else if degrees == 180 {
                (
                    source_w,
                    source_h,
                    source_w - right,
                    source_h - bottom,
                    width,
                    height,
                )
            } else {
                (source_h, source_w, top, source_w - right, height, width)
            };
            let rotated = boxed(x0, y0, w0, h0);
            let back = unrotate_words(vec![rotated], degrees, rotated_w, rotated_h);
            assert_eq!(back.len(), 1);
            let got = &back[0];
            let close = |a: u32, b: u32| a.abs_diff(b) <= 1;
            assert!(
                close(got.left, left)
                    && close(got.top, top)
                    && close(got.width, width)
                    && close(got.height, height),
                "rotation {degrees}: box came back as {got:?}, expected left={left} top={top} \
                 width={width} height={height}"
            );
        }
        // Non-right-angle values are a no-op.
        let untouched = boxed(1, 2, 3, 4);
        assert_eq!(
            unrotate_words(vec![untouched.clone()], 45, 10, 10)[0],
            untouched
        );
    }

    /// The merged language-data staging directory is removed together with
    /// the helper value that owns it.
    #[test]
    fn staged_language_data_is_removed_with_the_helper()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("mpdfu-ocr-stage-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let helper = super::Helper {
            path: PathBuf::from("helper"),
            version: "tesseract (test)".to_owned(),
            tessdata: dir.clone(),
            staged: Some(dir.clone()),
        };
        assert!(dir.is_dir());
        drop(helper);
        assert!(!dir.exists(), "staged language data must be cleaned up");
        Ok(())
    }

    /// The deskew inverse must put boxes back where the ink is; the forward
    /// map below is derived from the rotation matrix, not from the code
    /// under test.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the forward-mapped corners are clamped to the canvas before the cast"
    )]
    #[test]
    fn word_boxes_map_back_through_a_deskew() {
        let (width, height) = (400_u32, 300_u32);
        let degrees = -2.5_f64;
        let (left, top, box_w, box_h) = (40_u32, 60_u32, 80_u32, 24_u32);
        let center_x = f64::from(width) / 2.0;
        let center_y = f64::from(height) / 2.0;
        let (sin, cos) = degrees.to_radians().sin_cos();
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (x, y) in [
            (f64::from(left), f64::from(top)),
            (f64::from(left + box_w), f64::from(top)),
            (f64::from(left), f64::from(top + box_h)),
            (f64::from(left + box_w), f64::from(top + box_h)),
        ] {
            let dx = x - center_x;
            let dy = y - center_y;
            let dest_x = center_x + dx * cos - dy * sin;
            let dest_y = center_y + dx * sin + dy * cos;
            min_x = min_x.min(dest_x);
            min_y = min_y.min(dest_y);
            max_x = max_x.max(dest_x);
            max_y = max_y.max(dest_y);
        }
        let on_deskewed = boxed(
            min_x.round() as u32,
            min_y.round() as u32,
            (max_x.round() - min_x.round()) as u32,
            (max_y.round() - min_y.round()) as u32,
        );
        let back = undo_deskew_words(vec![on_deskewed], degrees, width, height);
        let got = &back[0];
        // The axis-aligned bound of a rotated box may grow by a few pixels,
        // but it must still cover the original ink box and stay tight.
        let (right, bottom) = (left + box_w, top + box_h);
        assert!(
            got.left <= left.saturating_add(2) && got.top <= top.saturating_add(2),
            "deskew round trip lost the box top-left: got left={} top={} (expected {left},{top})",
            got.left,
            got.top
        );
        assert!(
            got.left.saturating_add(got.width) >= right.saturating_sub(2)
                && got.top.saturating_add(got.height) >= bottom.saturating_sub(2),
            "deskew round trip lost the box bottom-right: got {}x{} at ({},{}) (expected {box_w}x{box_h} at ({left},{top}))",
            got.width,
            got.height,
            got.left,
            got.top
        );
        assert!(
            got.width <= box_w + 8 && got.height <= box_h + 8,
            "deskew round trip must keep the box tight: {got:?}"
        );
        // Identity angles must not touch the boxes at all.
        let untouched = boxed(1, 2, 3, 4);
        assert_eq!(
            undo_deskew_words(vec![untouched.clone()], 0.0, width, height)[0],
            untouched
        );
    }
}
