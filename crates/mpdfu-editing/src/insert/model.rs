//! Data model of the Insert tools: settings, jobs, outcomes, and observers.
//!
//! Every settings type is plain data with serde support, so a configuration
//! can be shown in the GUI, emitted as CLI JSON, and saved as a named preset
//! without a second representation. None of these values ever holds a
//! password: document passwords travel in the runtime
//! [`OperationContext`](mpdfu_runtime::OperationContext) for one run only.
//!
//! The operation enum is the single source of truth for what a job does; the
//! CLI parser and the GUI form both build one and hand it to
//! [`crate::insert::ops::execute_job`], so both frontends run identical code.

use std::path::PathBuf;

use mpdfu_engine::{LinkHighlight, StandardFont, TextPlacement, TextPreset};
use mpdfu_runtime::MpdfuError;
use serde::{Deserialize, Serialize};

/// One of the five Insert tool groups (insert pages/images/links share one
/// group in the GUI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InsertTool {
    /// Text or image watermark.
    Watermark,
    /// Header and footer text.
    HeaderFooter,
    /// Automatic page numbers.
    PageNumbers,
    /// Insert pages from another document.
    InsertPages,
    /// Insert an image on pages.
    InsertImage,
    /// Insert a web link.
    InsertLink,
    /// Flatten dynamic content.
    Flatten,
}

impl InsertTool {
    /// Every tool, in display order.
    pub const ALL: &'static [Self] = &[
        Self::Watermark,
        Self::HeaderFooter,
        Self::PageNumbers,
        Self::InsertPages,
        Self::InsertImage,
        Self::InsertLink,
        Self::Flatten,
    ];

    /// Stable machine-readable name (also the CLI subcommand where one exists).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Watermark => "watermark",
            Self::HeaderFooter => "header-footer",
            Self::PageNumbers => "page-numbers",
            Self::InsertPages => "insert-pages",
            Self::InsertImage => "insert-image",
            Self::InsertLink => "insert-link",
            Self::Flatten => "flatten",
        }
    }

    /// Parse a tool selector.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "watermark" => Some(Self::Watermark),
            "header-footer" | "header" | "footer" => Some(Self::HeaderFooter),
            "page-numbers" | "page-number" => Some(Self::PageNumbers),
            "insert-pages" | "pages" => Some(Self::InsertPages),
            "insert-image" | "image" => Some(Self::InsertImage),
            "insert-link" | "link" => Some(Self::InsertLink),
            "flatten" => Some(Self::Flatten),
            _ => None,
        }
    }
}

/// Text alignment inside a header or footer line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TextAlignment {
    /// Flush with the left margin.
    #[default]
    Left,
    /// Centred between the margins.
    Center,
    /// Flush with the right margin.
    Right,
}

impl TextAlignment {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }

    /// Parse a selector (`center`/`centre` accepted).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "center" | "centre" => Some(Self::Center),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// Where inserted pages go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InsertPosition {
    /// Before the first page.
    Start,
    /// After the last page.
    #[default]
    End,
    /// Immediately after this 1-based page.
    After {
        /// 1-based page number.
        page: u32,
    },
}

impl InsertPosition {
    /// Stable machine-readable name (`start`, `end`, or `after:N`).
    #[must_use]
    pub fn as_str(self) -> String {
        match self {
            Self::Start => "start".to_owned(),
            Self::End => "end".to_owned(),
            Self::After { page } => format!("after:{page}"),
        }
    }

    /// Parse `start`, `end`, or `after:<N>`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        match text.to_ascii_lowercase().as_str() {
            "start" | "beginning" | "first" => Some(Self::Start),
            "end" | "last" => Some(Self::End),
            other => {
                let page = other.strip_prefix("after:")?.parse().ok()?;
                if page == 0 {
                    return None;
                }
                Some(Self::After { page })
            }
        }
    }
}

/// Settings of a text or image watermark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatermarkSettings {
    /// Text to draw (exactly one of `text`/`image` must be set).
    pub text: Option<String>,
    /// Image file to place (PNG or JPEG).
    pub image: Option<PathBuf>,
    /// Page range (`None` = every page).
    pub pages: Option<String>,
    /// Placement preset or absolute anchor.
    pub placement: TextPlacement,
    /// Font for text watermarks.
    pub font: StandardFont,
    /// Font size in points.
    pub font_size: f64,
    /// Colour as RGB components in `0.0..=1.0`.
    pub color: [f64; 3],
    /// Opacity in `0.0..=1.0`.
    pub opacity: f64,
    /// Counter-clockwise rotation in degrees.
    pub rotation_degrees: f64,
    /// Image width as a fraction of the page width (`0.0..=1.0`).
    pub image_scale: f64,
}

impl Default for WatermarkSettings {
    fn default() -> Self {
        Self {
            text: None,
            image: None,
            pages: None,
            placement: TextPlacement::Preset(TextPreset::Center),
            font: StandardFont::Helvetica,
            font_size: 48.0,
            color: [0.5, 0.5, 0.5],
            opacity: 0.3,
            rotation_degrees: 45.0,
            image_scale: 0.5,
        }
    }
}

impl WatermarkSettings {
    /// A text watermark with default styling.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            ..Self::default()
        }
    }

    /// An image watermark.
    #[must_use]
    pub fn image(path: impl Into<PathBuf>) -> Self {
        Self {
            image: Some(path.into()),
            ..Self::default()
        }
    }
}

/// Settings of the header/footer tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeaderFooterSettings {
    /// Header template (`{page}`, `{pages}`, `{date}`, `{filename}`, `{title}`).
    pub header: Option<String>,
    /// Footer template.
    pub footer: Option<String>,
    /// Page range (`None` = every page).
    pub pages: Option<String>,
    /// Line alignment.
    pub alignment: TextAlignment,
    /// Font.
    pub font: StandardFont,
    /// Font size in points.
    pub font_size: f64,
    /// Colour as RGB components.
    pub color: [f64; 3],
    /// Distance from the top edge to the header baseline, in points.
    pub margin_top: f64,
    /// Distance from the bottom edge to the footer baseline, in points.
    pub margin_bottom: f64,
    /// Left margin in points.
    pub margin_left: f64,
    /// Right margin in points.
    pub margin_right: f64,
}

impl Default for HeaderFooterSettings {
    fn default() -> Self {
        Self {
            header: None,
            footer: None,
            pages: None,
            alignment: TextAlignment::Center,
            font: StandardFont::Helvetica,
            font_size: 10.0,
            color: [0.2, 0.2, 0.2],
            margin_top: 36.0,
            margin_bottom: 36.0,
            margin_left: 36.0,
            margin_right: 36.0,
        }
    }
}

impl HeaderFooterSettings {
    /// A footer-only configuration.
    #[must_use]
    pub fn footer(template: impl Into<String>) -> Self {
        Self {
            footer: Some(template.into()),
            ..Self::default()
        }
    }

    /// A header-only configuration.
    #[must_use]
    pub fn header(template: impl Into<String>) -> Self {
        Self {
            header: Some(template.into()),
            ..Self::default()
        }
    }
}

/// Settings of the automatic page-number tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageNumberSettings {
    /// Template; `{page}` is the displayed number, `{pages}` the last one.
    pub format: String,
    /// Number shown for the first page of the document.
    pub start: u32,
    /// Placement preset.
    pub position: TextPreset,
    /// Page range (`None` = every page).
    pub pages: Option<String>,
    /// Font.
    pub font: StandardFont,
    /// Font size in points.
    pub font_size: f64,
    /// Colour as RGB components.
    pub color: [f64; 3],
}

impl Default for PageNumberSettings {
    fn default() -> Self {
        Self {
            format: "Page {page} of {pages}".to_owned(),
            start: 1,
            position: TextPreset::BottomCenter,
            pages: None,
            font: StandardFont::Helvetica,
            font_size: 10.0,
            color: [0.2, 0.2, 0.2],
        }
    }
}

/// Settings of the insert-pages tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsertPagesSettings {
    /// Source document to import from.
    pub source: PathBuf,
    /// Source page range (`None` = every source page).
    pub source_pages: Option<String>,
    /// Where the imported pages go.
    pub position: InsertPosition,
}

impl InsertPagesSettings {
    /// Import every page of `source` at the end.
    #[must_use]
    pub fn new(source: impl Into<PathBuf>) -> Self {
        Self {
            source: source.into(),
            source_pages: None,
            position: InsertPosition::End,
        }
    }
}

/// Settings of the insert-image tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InsertImageSettings {
    /// Image file (PNG or JPEG).
    pub image: PathBuf,
    /// Page range (`None` = every page).
    pub pages: Option<String>,
    /// Explicit target rectangle (takes precedence over placement/size).
    pub rect: Option<mpdfu_engine::PageBox>,
    /// Placement preset used when no rectangle is given.
    pub placement: TextPreset,
    /// Width in points (`None` = 50% of the page width).
    pub width: Option<f64>,
    /// Height in points (`None` = derived from the width and aspect ratio).
    pub height: Option<f64>,
    /// Opacity in `0.0..=1.0`.
    pub opacity: f64,
}

impl Default for InsertImageSettings {
    fn default() -> Self {
        Self {
            image: PathBuf::new(),
            pages: None,
            rect: None,
            placement: TextPreset::Center,
            width: None,
            height: None,
            opacity: 1.0,
        }
    }
}

impl InsertImageSettings {
    /// Insert `image` on every page at the default size.
    #[must_use]
    pub fn new(image: impl Into<PathBuf>) -> Self {
        Self {
            image: image.into(),
            ..Self::default()
        }
    }
}

/// Settings of the insert-link tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InsertLinkSettings {
    /// Target URI (`http`/`https` only).
    pub url: String,
    /// Page range (`None` = every page).
    pub pages: Option<String>,
    /// Explicit clickable region.
    pub region: Option<mpdfu_engine::PageBox>,
    /// Existing text to attach the link to (searched on each selected page).
    pub text: Option<String>,
    /// Border line width in points (`0` hides the border).
    pub border_width: f64,
    /// Border colour as RGB components.
    pub border_color: [f64; 3],
    /// Click highlight mode.
    pub highlight: LinkHighlight,
    /// Keep the link clickable (default) or flatten it afterwards.
    pub flatten: bool,
}

impl Default for InsertLinkSettings {
    fn default() -> Self {
        Self {
            url: String::new(),
            pages: None,
            region: None,
            text: None,
            border_width: 1.0,
            border_color: [0.0, 0.35, 0.8],
            highlight: LinkHighlight::Invert,
            flatten: false,
        }
    }
}

/// Settings of the standalone flatten tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag selects one independent dynamic-content class"
)]
pub struct FlattenSettings {
    /// Flatten interactive form fields.
    pub forms: bool,
    /// Flatten non-widget annotations that have an appearance.
    pub annotations: bool,
    /// Flatten link annotations (baking their border, removing the click).
    pub links: bool,
}

impl Default for FlattenSettings {
    fn default() -> Self {
        Self {
            forms: true,
            annotations: true,
            links: true,
        }
    }
}

impl FlattenSettings {
    /// Flatten everything dynamic.
    #[must_use]
    pub fn all() -> Self {
        Self::default()
    }
}

/// What one Insert job does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "kebab-case")]
pub enum InsertOperation {
    /// Text or image watermark.
    Watermark(WatermarkSettings),
    /// Header and footer.
    HeaderFooter(HeaderFooterSettings),
    /// Automatic page numbers.
    PageNumbers(PageNumberSettings),
    /// Insert pages from another document.
    InsertPages(InsertPagesSettings),
    /// Insert an image.
    InsertImage(InsertImageSettings),
    /// Insert a web link.
    InsertLink(InsertLinkSettings),
    /// Flatten dynamic content.
    Flatten(FlattenSettings),
}

impl InsertOperation {
    /// Tool this operation belongs to.
    #[must_use]
    pub const fn tool(&self) -> InsertTool {
        match self {
            Self::Watermark(_) => InsertTool::Watermark,
            Self::HeaderFooter(_) => InsertTool::HeaderFooter,
            Self::PageNumbers(_) => InsertTool::PageNumbers,
            Self::InsertPages(_) => InsertTool::InsertPages,
            Self::InsertImage(_) => InsertTool::InsertImage,
            Self::InsertLink(_) => InsertTool::InsertLink,
            Self::Flatten(_) => InsertTool::Flatten,
        }
    }

    /// Validate the settings before any file is opened.
    ///
    /// # Errors
    /// Usage errors naming the invalid option.
    pub fn validate(&self) -> Result<(), MpdfuError> {
        match self {
            Self::Watermark(settings) => settings.validate(),
            Self::HeaderFooter(settings) => settings.validate(),
            Self::PageNumbers(settings) => settings.validate(),
            Self::InsertPages(settings) => settings.validate(),
            Self::InsertImage(settings) => settings.validate(),
            Self::InsertLink(settings) => settings.validate(),
            Self::Flatten(_) => Ok(()),
        }
    }
}

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn check_opacity(opacity: f64) -> Result<(), MpdfuError> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(usage("opacity must be between 0 and 1"));
    }
    Ok(())
}

fn check_color(color: [f64; 3]) -> Result<(), MpdfuError> {
    if color
        .iter()
        .any(|component| !component.is_finite() || !(0.0..=1.0).contains(component))
    {
        return Err(usage("colour components must be between 0 and 1"));
    }
    Ok(())
}

fn check_font_size(size: f64) -> Result<(), MpdfuError> {
    if !size.is_finite() || !(1.0..=1000.0).contains(&size) {
        return Err(usage("font size must be between 1 and 1000 points"));
    }
    Ok(())
}

impl WatermarkSettings {
    fn validate(&self) -> Result<(), MpdfuError> {
        match (&self.text, &self.image) {
            (Some(text), None) => {
                if text.is_empty() {
                    return Err(usage("watermark text must not be empty"));
                }
                check_font_size(self.font_size)?;
            }
            (None, Some(_)) => {
                if !(0.05..=1.0).contains(&self.image_scale) || !self.image_scale.is_finite() {
                    return Err(usage("image scale must be between 0.05 and 1"));
                }
            }
            (Some(_), Some(_)) => {
                return Err(usage(
                    "choose one watermark source: text or image, not both",
                ));
            }
            (None, None) => {
                return Err(usage("a watermark needs --text or --image"));
            }
        }
        check_opacity(self.opacity)?;
        check_color(self.color)?;
        if !self.rotation_degrees.is_finite() {
            return Err(usage("rotation must be a finite number of degrees"));
        }
        Ok(())
    }
}

impl HeaderFooterSettings {
    fn validate(&self) -> Result<(), MpdfuError> {
        if self.header.as_deref().unwrap_or("").is_empty()
            && self.footer.as_deref().unwrap_or("").is_empty()
        {
            return Err(usage(
                "header-footer needs --header or --footer text (or both)",
            ));
        }
        check_font_size(self.font_size)?;
        check_color(self.color)?;
        for margin in [
            self.margin_top,
            self.margin_bottom,
            self.margin_left,
            self.margin_right,
        ] {
            if !margin.is_finite() || !(0.0..=1000.0).contains(&margin) {
                return Err(usage("margins must be between 0 and 1000 points"));
            }
        }
        Ok(())
    }
}

impl PageNumberSettings {
    fn validate(&self) -> Result<(), MpdfuError> {
        if self.format.is_empty() {
            return Err(usage("page-number format must not be empty"));
        }
        if self.start == 0 {
            return Err(usage("page numbers start at 1"));
        }
        check_font_size(self.font_size)?;
        check_color(self.color)?;
        Ok(())
    }
}

impl InsertPagesSettings {
    fn validate(&self) -> Result<(), MpdfuError> {
        if self.source.as_os_str().is_empty() {
            return Err(usage("insert pages needs a source document"));
        }
        Ok(())
    }
}

impl InsertImageSettings {
    fn validate(&self) -> Result<(), MpdfuError> {
        if self.image.as_os_str().is_empty() {
            return Err(usage("insert image needs an image file"));
        }
        check_opacity(self.opacity)?;
        for size in [self.width, self.height].into_iter().flatten() {
            if !size.is_finite() || size <= 0.0 || size > 14_400.0 {
                return Err(usage(
                    "image size must be positive and at most 14400 points",
                ));
            }
        }
        if let Some(rect) = self.rect {
            if rect.width() <= 0.0 || rect.height() <= 0.0 {
                return Err(usage("image rectangle must have a positive size"));
            }
        }
        Ok(())
    }
}

impl InsertLinkSettings {
    fn validate(&self) -> Result<(), MpdfuError> {
        if self.url.trim().is_empty() {
            return Err(usage("insert link needs --url"));
        }
        match (self.region, self.text.as_deref()) {
            (Some(region), None) => {
                if region.width() <= 0.0 || region.height() <= 0.0 {
                    return Err(usage("link region must have a positive size"));
                }
            }
            (None, Some(text)) => {
                if text.is_empty() {
                    return Err(usage("link text must not be empty"));
                }
            }
            (Some(_), Some(_)) => {
                return Err(usage(
                    "choose one link target area: --region or --text, not both",
                ));
            }
            (None, None) => {
                return Err(usage("insert link needs --region or --text"));
            }
        }
        if !self.border_width.is_finite() || !(0.0..=100.0).contains(&self.border_width) {
            return Err(usage("border width must be between 0 and 100 points"));
        }
        check_color(self.border_color)
    }
}

/// One Insert job: inputs sharing identical settings.
#[derive(Debug, Clone, PartialEq)]
pub struct InsertJob {
    /// Input documents (one or many for a batch).
    pub inputs: Vec<PathBuf>,
    /// The operation applied identically to every input.
    pub operation: InsertOperation,
    /// Explicit output path (only allowed with exactly one input).
    pub output: Option<PathBuf>,
    /// Flatten the touched dynamic content after the operation.
    pub flatten: bool,
}

impl InsertJob {
    /// A job for one input.
    #[must_use]
    pub fn new(input: impl Into<PathBuf>, operation: InsertOperation) -> Self {
        Self {
            inputs: vec![input.into()],
            operation,
            output: None,
            flatten: false,
        }
    }

    /// A batch job over several inputs.
    #[must_use]
    pub fn batch(inputs: Vec<PathBuf>, operation: InsertOperation) -> Self {
        Self {
            inputs,
            operation,
            output: None,
            flatten: false,
        }
    }

    /// Write to an explicit output path.
    #[must_use]
    pub fn output(mut self, path: impl Into<PathBuf>) -> Self {
        self.output = Some(path.into());
        self
    }

    /// Flatten dynamic content after the operation.
    #[must_use]
    pub fn flatten(mut self, flatten: bool) -> Self {
        self.flatten = flatten;
        self
    }

    /// Validate the whole job (inputs, output rules, settings).
    ///
    /// # Errors
    /// Usage errors for an empty input list, an explicit output with a
    /// batch, or invalid settings.
    pub fn validate(&self) -> Result<(), MpdfuError> {
        if self.inputs.is_empty() {
            return Err(usage("at least one input document is required"));
        }
        if self.output.is_some() && self.inputs.len() != 1 {
            return Err(usage(
                "--out names one file and can only be used with one input; use --out-dir for batches",
            ));
        }
        self.operation.validate()
    }
}

/// Progress and cancellation hook for an Insert run.
pub trait InsertObserver {
    /// Report progress: `done` of `total` documents, with a short status.
    fn progress(&mut self, done: u32, total: u32, message: &str);

    /// Whether the caller asked to stop.
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// Observer that ignores everything (headless and CLI default).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopInsertObserver;

impl InsertObserver for NoopInsertObserver {
    fn progress(&mut self, _done: u32, _total: u32, _message: &str) {}
}

/// Result of one document in a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InsertEntryOutcome {
    /// Input path.
    pub input: PathBuf,
    /// Output path written, or planned in dry-run mode.
    pub output: PathBuf,
    /// Page count before.
    pub pages_before: u32,
    /// Page count after.
    pub pages_after: u32,
    /// Warnings from the operation.
    pub warnings: Vec<String>,
}

/// Result of a whole Insert job.
#[derive(Debug, Clone, PartialEq)]
pub struct InsertOutcome {
    /// Per-document results, in input order.
    pub entries: Vec<InsertEntryOutcome>,
    /// Output paths written (or planned when `planned`).
    pub outputs: Vec<PathBuf>,
    /// Whether nothing was written (dry run).
    pub planned: bool,
    /// Tool that ran.
    pub tool: InsertTool,
    /// Combined warnings.
    pub warnings: Vec<String>,
    /// One-line summary.
    pub summary: String,
}

impl InsertOutcome {
    /// The human-readable detail report (a summary line, then one block per
    /// document).
    #[must_use]
    pub fn detail(&self) -> String {
        use std::fmt::Write as _;

        let mut out = format!("{}\n", self.summary);
        for entry in &self.entries {
            let _ = writeln!(
                out,
                "{} -> {} ({} page(s))",
                entry.input.display(),
                entry.output.display(),
                entry.pages_after
            );
            for warning in &entry.warnings {
                let _ = writeln!(out, "  warning: {warning}");
            }
        }
        out
    }

    /// Structured JSON result embedded in the CLI envelope.
    ///
    /// # Errors
    /// Internal error if the plain-data outcome cannot be serialised
    /// (practically impossible with these types).
    pub fn data(&self) -> Result<serde_json::Value, MpdfuError> {
        serde_json::to_value(self).map_err(|err| {
            MpdfuError::internal(format!("could not serialize the insert result: {err}"))
        })
    }
}

/// Serde support for outcomes: only the plain fields are exported.
impl Serialize for InsertOutcome {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("InsertOutcome", 6)?;
        state.serialize_field("tool", &self.tool)?;
        state.serialize_field("planned", &self.planned)?;
        state.serialize_field("outputs", &self.outputs)?;
        state.serialize_field("warnings", &self.warnings)?;
        state.serialize_field("summary", &self.summary)?;
        state.serialize_field("documents", &self.entries)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for InsertOutcome {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        /// Mirror of the serialised shape.
        #[derive(Deserialize)]
        struct Mirror {
            tool: InsertTool,
            planned: bool,
            outputs: Vec<PathBuf>,
            warnings: Vec<String>,
            summary: String,
            documents: Vec<InsertEntryOutcome>,
        }
        let mirror = Mirror::deserialize(deserializer)?;
        Ok(Self {
            entries: mirror.documents,
            outputs: mirror.outputs,
            planned: mirror.planned,
            tool: mirror.tool,
            warnings: mirror.warnings,
            summary: mirror.summary,
        })
    }
}
