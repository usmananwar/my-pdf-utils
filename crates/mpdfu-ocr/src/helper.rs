//! Local OCR helper discovery, validation and invocation.
//!
//! The helper (Tesseract, Apache-2.0) is always a *separate local process*:
//! arguments are passed as an explicit argv vector, never through a shell,
//! and no network or telemetry flag is ever supplied. Language data is read
//! from an explicit local tessdata directory. Missing, unreadable or
//! checksum-mismatched helpers/data produce a typed diagnostic instead of a
//! crash or a silent fallback to fake recognition.

use std::path::{Path, PathBuf};
use std::process::Command;

use image::{DynamicImage, GenericImage, GenericImageView, Rgba};
use mpdfu_runtime::{MpdfuError, Result};
use sha2::{Digest, Sha256};

use crate::options::OcrOptions;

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
#[derive(Debug, Clone)]
pub struct Helper {
    path: PathBuf,
    version: String,
    tessdata: PathBuf,
}

impl Helper {
    /// Locate and validate the OCR helper and its English data.
    ///
    /// Search order for the executable: explicit option, `MPDFU_TESSERACT`,
    /// then `tesseract`/`tesseract.exe` on `PATH`. The tessdata directory
    /// comes from the explicit option, `TESSDATA_PREFIX`, or a `tessdata`
    /// directory next to the helper.
    ///
    /// # Errors
    /// A usage-category error with an actionable message when the helper is
    /// missing, cannot be started, fails its checksum, or its English data is
    /// absent or malformed.
    pub fn resolve(options: &OcrOptions) -> Result<Self> {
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
        let output = Command::new(&path)
            .arg("--version")
            .output()
            .map_err(|err| {
                MpdfuError::usage(format!(
                    "the OCR helper at '{}' could not be started: {err}; install a local OCR helper or set --helper to its path",
                    path.display()
                ))
            })?;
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
        let tessdata = locate_tessdata(options.tessdata.as_deref(), &path)?;
        validate_english_data(&tessdata)?;
        Ok(Self {
            path,
            version,
            tessdata,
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
        let langs = languages.join("+");
        let output = Command::new(&self.path)
            .arg(image)
            .arg("stdout")
            .arg("-l")
            .arg(&langs)
            .arg("--psm")
            .arg(psm.to_string())
            .arg("tsv")
            .env("TESSDATA_PREFIX", &self.tessdata)
            .output()
            .map_err(|err| {
                MpdfuError::usage(format!(
                    "the OCR helper could not be started for '{}': {err}",
                    image.display()
                ))
            })?;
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
        parse_tsv(&String::from_utf8_lossy(&output.stdout))
    }

    /// Ask the helper for the page orientation (clockwise degrees) when the
    /// optional orientation data is installed. Returns `0` when unavailable.
    #[must_use]
    pub fn orientation(&self, image: &Path) -> i32 {
        if !self.tessdata.join("osd.traineddata").is_file() {
            return 0;
        }
        let Ok(output) = Command::new(&self.path)
            .arg(image)
            .arg("stdout")
            .arg("-l")
            .arg("osd")
            .arg("--psm")
            .arg("0")
            .env("TESSDATA_PREFIX", &self.tessdata)
            .output()
        else {
            return 0;
        };
        if !output.status.success() {
            return 0;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("Orientation:") {
                if let Ok(degrees) = value.trim().parse::<i32>() {
                    return degrees.rem_euclid(360);
                }
            }
        }
        0
    }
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

fn locate_tessdata(explicit: Option<&Path>, helper: &Path) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Some(dir) = std::env::var_os("TESSDATA_PREFIX") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    if let Some(parent) = helper.parent() {
        let adjacent = parent.join("tessdata");
        if adjacent.join("eng.traineddata").is_file() {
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
        if path.join("eng.traineddata").is_file() {
            return Ok(path);
        }
    }
    Err(MpdfuError::usage(
        "no OCR language-data directory was found; pass --tessdata <DIR>",
    ))
}

/// Validate the presence and basic format of the bundled English data.
///
/// # Errors
/// Usage error when the file is missing, too small, or has the wrong header.
pub fn validate_english_data(tessdata: &Path) -> Result<()> {
    let path = tessdata.join("eng.traineddata");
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
    let (cos, sin) = radians.sin_cos();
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
    use super::{OcrWordBox, estimate_skew, hex_lower, parse_tsv};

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
}
