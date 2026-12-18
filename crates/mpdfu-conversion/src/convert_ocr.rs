use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use mpdfu_runtime::config::temp_dir;
use mpdfu_runtime::{MpdfuError, Result};

use crate::convert_ops::ConvertOcrAssistant;

/// OCR assistant for convert that invokes the local `mpdfu ocr` verb via the current executable.
/// Explicit argv only; no shell interpolation.
#[derive(Debug, Default, Clone, Copy)]
pub struct CliConvertOcrAssistant;

impl ConvertOcrAssistant for CliConvertOcrAssistant {
    fn add_searchable_layer(
        &self,
        pdf_bytes: &[u8],
        languages: &str,
        helper: Option<&Path>,
        tessdata: Option<&Path>,
        dpi: u32,
        deterministic: bool,
    ) -> Result<Vec<u8>> {
        let dir = temp_dir().join(format!(
            "mpdfu-convert-ocr-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).map_err(|e| {
            MpdfuError::internal(format!("cannot create temporary OCR workspace: {e}"))
        })?;
        let source = dir.join("input.pdf");
        let target = dir.join("searchable.pdf");
        std::fs::write(&source, pdf_bytes).map_err(|e| {
            MpdfuError::internal(format!("cannot stage temporary PDF for OCR: {e}"))
        })?;
        let binary = std::env::current_exe().map_err(|e| {
            MpdfuError::internal(format!("cannot locate current executable for OCR: {e}"))
        })?;
        let mut command = Command::new(&binary);
        command
            .arg("ocr")
            .arg(&source)
            .arg("--lang")
            .arg(languages)
            .arg("--dpi")
            .arg(dpi.to_string())
            .arg("--out")
            .arg(&target);
        if let Some(helper) = helper {
            command.arg("--helper").arg(helper);
        }
        if let Some(tessdata) = tessdata {
            command.arg("--tessdata").arg(tessdata);
        }
        if deterministic {
            command.arg("--deterministic");
        }
        let stdout_log = dir.join("stdout.log");
        let stderr_log = dir.join("stderr.log");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(std::fs::File::create(&stdout_log).map_err(
                |e| MpdfuError::internal(format!("cannot create OCR stdout log: {e}")),
            )?))
            .stderr(Stdio::from(std::fs::File::create(&stderr_log).map_err(
                |e| MpdfuError::internal(format!("cannot create OCR stderr log: {e}")),
            )?));
        let mut child = command.spawn().map_err(|e| {
            MpdfuError::usage(format!(
                "the local OCR step could not be started from '{}': {e}",
                binary.display()
            ))
        })?;
        let deadline = Instant::now() + Duration::from_secs(300);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(MpdfuError::Cancelled {
                        operation: "convert OCR".to_owned(),
                        action: "the local OCR helper timed out; check the helper and retry"
                            .to_owned(),
                    });
                }
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(MpdfuError::internal(format!(
                        "could not poll local OCR process: {e}"
                    )));
                }
            }
        };
        if !status.success() {
            let detail = std::fs::read_to_string(&stderr_log).unwrap_or_default();
            let detail = detail.trim().lines().next_back().unwrap_or("OCR failed");
            let _ = std::fs::remove_dir_all(&dir);
            return Err(MpdfuError::usage(format!(
                "the local OCR step failed: {detail}"
            )));
        }
        let bytes = std::fs::read(&target).map_err(|e| {
            MpdfuError::internal(format!("OCR step did not produce a searchable PDF: {e}"))
        })?;
        let _ = std::fs::remove_dir_all(&dir);
        Ok(bytes)
    }
}
