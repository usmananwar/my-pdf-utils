//! OCR integration for image-to-PDF without a domain-to-domain dependency.
//!
//! The conversion crate may not depend on the OCR crate or either frontend.
//! [`CliOcrAssistant`] therefore implements [`crate::image2pdf::OcrAssistant`]
//! by invoking the *current* `mpdfu` executable as a subprocess with an
//! explicit argument vector. The `ocr` verb owns helper discovery, language
//! data, and the invisible text layer; this crate only supplies the temporary
//! image-only PDF and reads back the verified searchable PDF. No shell is
//! involved, no user text is interpolated into a command string, and every
//! temporary file is removed on success or failure.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use mpdfu_runtime::config::temp_dir;
use mpdfu_runtime::{MpdfuError, Result};

use crate::image2pdf::{OcrAssistant, OcrRequest, OcrRun};

static WORK_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Maximum time the local OCR subprocess may run before it is killed.
pub const OCR_TIMEOUT: Duration = Duration::from_secs(180);

/// OCR step that calls the local `mpdfu ocr` verb through the current binary.
#[derive(Debug, Default, Clone, Copy)]
pub struct CliOcrAssistant;

impl OcrAssistant for CliOcrAssistant {
    fn add_searchable_layer(
        &self,
        pdf_bytes: &[u8],
        request: &OcrRequest,
        deterministic: bool,
    ) -> Result<OcrRun> {
        request.validate()?;
        let work = TempWork::new("image2pdf-ocr")?;
        let source = work.path().join("image-only.pdf");
        let target = work.path().join("searchable.pdf");
        std::fs::write(&source, pdf_bytes).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot stage the temporary image PDF: {err}"),
            ))
        })?;

        let binary = std::env::current_exe().map_err(|err| {
            MpdfuError::internal(format!(
                "cannot locate the current executable for OCR: {err}"
            ))
        })?;
        let mut command = Command::new(&binary);
        command
            .arg("ocr")
            .arg(&source)
            .arg("--lang")
            .arg(&request.languages)
            .arg("--dpi")
            .arg(request.dpi.to_string())
            .arg("--out")
            .arg(&target);
        if let Some(helper) = &request.helper {
            command.arg("--helper").arg(helper);
        }
        if let Some(tessdata) = &request.tessdata {
            command.arg("--tessdata").arg(tessdata);
        }
        if deterministic {
            command.arg("--deterministic");
        }
        // Capturing into local files keeps `try_wait` usable for a bounded
        // wait without a second `wait` call. Explicit argv only: no shell,
        // no interpolation of document text.
        let stdout_log = work.path().join("stdout.log");
        let stderr_log = work.path().join("stderr.log");
        let stdout_file = std::fs::File::create(&stdout_log)
            .map_err(|err| MpdfuError::internal(format!("cannot create OCR stdout log: {err}")))?;
        let stderr_file = std::fs::File::create(&stderr_log)
            .map_err(|err| MpdfuError::internal(format!("cannot create OCR stderr log: {err}")))?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));
        let mut child = command.spawn().map_err(|err| {
            MpdfuError::usage(format!(
                "the local OCR step could not be started from '{}': {err}",
                binary.display()
            ))
        })?;
        let deadline = Instant::now() + OCR_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(MpdfuError::Cancelled {
                            operation: "image2pdf OCR".to_owned(),
                            action: "the local OCR helper timed out; check the helper and retry"
                                .to_owned(),
                        });
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(err) => {
                    let _ = child.kill();
                    return Err(MpdfuError::internal(format!(
                        "could not poll the local OCR process: {err}"
                    )));
                }
            }
        };
        if !status.success() {
            let stderr = std::fs::read_to_string(&stderr_log).unwrap_or_default();
            let detail = stderr.trim().lines().next_back().unwrap_or("OCR failed");
            return Err(MpdfuError::usage(format!(
                "the local OCR step failed: {detail}"
            )));
        }
        let pdf_bytes = std::fs::read(&target).map_err(|err| {
            MpdfuError::internal(format!(
                "the OCR step did not produce a searchable PDF: {err}"
            ))
        })?;
        Ok(OcrRun {
            pdf_bytes,
            words: 0,
            helper_version: String::new(),
        })
    }
}

/// Unique temporary workspace removed on drop.
struct TempWork {
    path: PathBuf,
}

impl TempWork {
    fn new(label: &str) -> Result<Self> {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        let sequence = WORK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = RandomState::new().build_hasher().finish();
        let path = temp_dir().join(format!(
            "mpdfu-{label}-{}-{sequence}-{nonce:016x}",
            std::process::id()
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    MpdfuError::Io(std::io::Error::new(
                        err.kind(),
                        format!("cannot create temporary OCR workspace: {err}"),
                    ))
                })?;
            }
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .map_err(|err| {
                    MpdfuError::Io(std::io::Error::new(
                        err.kind(),
                        format!("cannot create temporary OCR workspace: {err}"),
                    ))
                })?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&path).map_err(|err| {
            MpdfuError::Io(std::io::Error::new(
                err.kind(),
                format!("cannot create temporary OCR workspace: {err}"),
            ))
        })?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWork {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
