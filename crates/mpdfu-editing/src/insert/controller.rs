//! Frontend-neutral form model for the GUI Insert workspace.
//!
//! [`InsertForm`] holds the raw text and option values the user entered for
//! every Insert tool. It validates them into an [`InsertJob`] and the GUI
//! runs that job through [`crate::insert::ops`] - the same code path the CLI
//! uses - so equivalent settings produce equivalent documents in both
//! frontends. Passwords are kept in the form only for the running session
//! and are redacted from `Debug` output; they are never serialised into a
//! preset or history entry.

use std::path::PathBuf;

use mpdfu_engine::{LinkHighlight, PageBox, StandardFont, TextPreset};
use mpdfu_runtime::key_store::Secret;
use mpdfu_runtime::{MpdfuError, OperationContext, Result};

use crate::insert::model::{
    FlattenSettings, HeaderFooterSettings, InsertImageSettings, InsertJob, InsertLinkSettings,
    InsertOperation, InsertPagesSettings, InsertPosition, InsertTool, PageNumberSettings,
    TextAlignment, WatermarkSettings,
};

fn usage(message: impl Into<String>) -> MpdfuError {
    MpdfuError::usage(message)
}

fn trimmed(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty() { None } else { Some(value) }
}

fn optional_text(value: &str) -> Option<String> {
    trimmed(value).map(str::to_owned)
}

fn parse_optional_number(value: &str, name: &str) -> Result<Option<f64>> {
    match trimmed(value) {
        None => Ok(None),
        Some(text) => text
            .parse::<f64>()
            .map(Some)
            .map_err(|_| usage(format!("{name} must be a number, got '{text}'"))),
    }
}

/// Parse `X,Y,WIDTH,HEIGHT` into a page-space rectangle.
///
/// # Errors
/// Usage error for a malformed, non-finite, or non-positive rectangle.
pub fn parse_region(text: &str, name: &str) -> Result<PageBox> {
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(usage(format!(
            "{name} expects X,Y,WIDTH,HEIGHT in points (for example 100,600,200,40)"
        )));
    }
    let mut values = [0.0_f64; 4];
    for (slot, part) in values.iter_mut().zip(parts.iter()) {
        *slot = part
            .parse()
            .map_err(|_| usage(format!("invalid rectangle number '{part}'")))?;
    }
    let [x, y, width, height] = values;
    if values.iter().any(|value| !value.is_finite()) || width <= 0.0 || height <= 0.0 {
        return Err(usage(format!(
            "{name} needs finite coordinates and a positive width and height"
        )));
    }
    Ok(PageBox {
        x1: x,
        y1: y,
        x2: x + width,
        y2: y + height,
    })
}

/// Parse `R,G,B` colour components in `0.0..=1.0`.
///
/// # Errors
/// Usage error for a malformed or out-of-range colour.
pub fn parse_color(text: &str, name: &str) -> Result<[f64; 3]> {
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(usage(format!(
            "{name} expects R,G,B components between 0 and 1"
        )));
    }
    let mut color = [0.0_f64; 3];
    for (slot, part) in color.iter_mut().zip(parts.iter()) {
        let value: f64 = part
            .parse()
            .map_err(|_| usage(format!("invalid colour component '{part}'")))?;
        if !(0.0..=1.0).contains(&value) {
            return Err(usage(format!("{name} components must be between 0 and 1")));
        }
        *slot = value;
    }
    Ok(color)
}

/// Format a colour as `R,G,B` for the text fields.
#[must_use]
pub fn color_text(color: [f64; 3]) -> String {
    format!("{},{},{}", color[0], color[1], color[2])
}

/// Format a region as `X,Y,W,H`.
#[must_use]
pub fn region_text(rect: PageBox) -> String {
    format!("{},{},{},{}", rect.x1, rect.y1, rect.width(), rect.height())
}

/// Raw form state of the GUI Insert workspace.
#[derive(Clone, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each boolean is one independent checkbox of the workspace"
)]
pub struct InsertForm {
    /// Selected tool group.
    pub tool: InsertTool,
    /// Input document paths, one per line (a batch is several lines).
    pub inputs: String,
    /// Password for protected inputs (empty = none).
    pub password: String,
    /// Explicit output path (empty = deterministic default).
    pub output: String,
    /// Output directory (empty = beside the input).
    pub out_dir: String,
    /// Allow replacing an existing output.
    pub overwrite: bool,
    /// Plan only, write nothing.
    pub dry_run: bool,
    /// Flatten the result after the operation.
    pub flatten: bool,
    /// Explicit confirmation for the destructive standalone flatten.
    pub flatten_confirmed: bool,
    /// Name of the preset to save or load.
    pub preset_name: String,

    /// Watermark text.
    pub watermark_text: String,
    /// Watermark image path.
    pub watermark_image: String,
    /// Watermark page range.
    pub watermark_pages: String,
    /// Watermark placement.
    pub watermark_position: TextPreset,
    /// Watermark font.
    pub watermark_font: StandardFont,
    /// Watermark font size.
    pub watermark_size: f64,
    /// Watermark colour.
    pub watermark_color: [f64; 3],
    /// Watermark opacity.
    pub watermark_opacity: f64,
    /// Watermark rotation in degrees.
    pub watermark_rotation: f64,
    /// Image watermark width as a page fraction.
    pub watermark_scale: f64,

    /// Header template.
    pub header: String,
    /// Footer template.
    pub footer: String,
    /// Header/footer page range.
    pub header_footer_pages: String,
    /// Header/footer alignment.
    pub header_footer_alignment: TextAlignment,
    /// Header/footer font.
    pub header_footer_font: StandardFont,
    /// Header/footer font size.
    pub header_footer_size: f64,
    /// Header/footer colour.
    pub header_footer_color: [f64; 3],
    /// Top margin in points.
    pub header_footer_margin_top: f64,
    /// Bottom margin in points.
    pub header_footer_margin_bottom: f64,
    /// Left margin in points.
    pub header_footer_margin_left: f64,
    /// Right margin in points.
    pub header_footer_margin_right: f64,

    /// Page-number template.
    pub number_format: String,
    /// First displayed number.
    pub number_start: u32,
    /// Page-number placement.
    pub number_position: TextPreset,
    /// Page-number range.
    pub number_pages: String,
    /// Page-number font.
    pub number_font: StandardFont,
    /// Page-number font size.
    pub number_size: f64,
    /// Page-number colour.
    pub number_color: [f64; 3],

    /// Source document for inserted pages.
    pub insert_source: String,
    /// Source page range.
    pub insert_source_pages: String,
    /// Insertion position (`start`, `end`, `after:N`).
    pub insert_position: String,

    /// Image file to insert.
    pub insert_image: String,
    /// Image page range.
    pub insert_image_pages: String,
    /// Image placement.
    pub insert_image_placement: TextPreset,
    /// Image width in points (empty = 50% of page width).
    pub insert_image_width: String,
    /// Image height in points (empty = keep aspect ratio).
    pub insert_image_height: String,
    /// Image opacity.
    pub insert_image_opacity: f64,

    /// Link target URL.
    pub link_url: String,
    /// Link page range.
    pub link_pages: String,
    /// Link region `X,Y,W,H` (empty = use text).
    pub link_region: String,
    /// Existing text to attach the link to.
    pub link_text: String,
    /// Link border width.
    pub link_border_width: f64,
    /// Link border colour.
    pub link_border_color: [f64; 3],
    /// Link click highlight.
    pub link_highlight: LinkHighlight,
    /// Flatten the inserted links.
    pub link_flatten: bool,

    /// Flatten form fields.
    pub flatten_forms: bool,
    /// Flatten annotations.
    pub flatten_annotations: bool,
    /// Flatten links.
    pub flatten_links: bool,
}

impl std::fmt::Debug for InsertForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InsertForm")
            .field("tool", &self.tool)
            .field("inputs", &self.inputs)
            .field("password", &"[redacted]")
            .field("output", &self.output)
            .field("out_dir", &self.out_dir)
            .field("overwrite", &self.overwrite)
            .field("dry_run", &self.dry_run)
            .field("flatten", &self.flatten)
            .finish_non_exhaustive()
    }
}

impl Default for InsertForm {
    fn default() -> Self {
        let watermark = WatermarkSettings::default();
        let header_footer = HeaderFooterSettings::default();
        let numbers = PageNumberSettings::default();
        let image = InsertImageSettings::default();
        let link = InsertLinkSettings::default();
        Self {
            tool: InsertTool::Watermark,
            inputs: String::new(),
            password: String::new(),
            output: String::new(),
            out_dir: String::new(),
            overwrite: false,
            dry_run: false,
            flatten: false,
            flatten_confirmed: false,
            preset_name: String::new(),
            watermark_text: "CONFIDENTIAL".to_owned(),
            watermark_image: String::new(),
            watermark_pages: String::new(),
            watermark_position: TextPreset::Center,
            watermark_font: watermark.font,
            watermark_size: watermark.font_size,
            watermark_color: watermark.color,
            watermark_opacity: watermark.opacity,
            watermark_rotation: watermark.rotation_degrees,
            watermark_scale: watermark.image_scale,
            header: String::new(),
            footer: "Page {page} of {pages}".to_owned(),
            header_footer_pages: String::new(),
            header_footer_alignment: header_footer.alignment,
            header_footer_font: header_footer.font,
            header_footer_size: header_footer.font_size,
            header_footer_color: header_footer.color,
            header_footer_margin_top: header_footer.margin_top,
            header_footer_margin_bottom: header_footer.margin_bottom,
            header_footer_margin_left: header_footer.margin_left,
            header_footer_margin_right: header_footer.margin_right,
            number_format: numbers.format,
            number_start: numbers.start,
            number_position: numbers.position,
            number_pages: String::new(),
            number_font: numbers.font,
            number_size: numbers.font_size,
            number_color: numbers.color,
            insert_source: String::new(),
            insert_source_pages: String::new(),
            insert_position: "end".to_owned(),
            insert_image: String::new(),
            insert_image_pages: String::new(),
            insert_image_placement: image.placement,
            insert_image_width: String::new(),
            insert_image_height: String::new(),
            insert_image_opacity: image.opacity,
            link_url: "https://example.com".to_owned(),
            link_pages: String::new(),
            link_region: String::new(),
            link_text: String::new(),
            link_border_width: link.border_width,
            link_border_color: link.border_color,
            link_highlight: link.highlight,
            link_flatten: false,
            flatten_forms: true,
            flatten_annotations: true,
            flatten_links: true,
        }
    }
}

impl InsertForm {
    /// Input paths from the multi-line list (empty lines ignored).
    #[must_use]
    pub fn input_paths(&self) -> Vec<PathBuf> {
        self.inputs
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    /// The operation selected by the tool and its fields.
    ///
    /// # Errors
    /// Usage errors for malformed numbers, regions, colours, or positions.
    pub fn operation(&self) -> Result<InsertOperation> {
        let operation = match self.tool {
            InsertTool::Watermark => InsertOperation::Watermark(WatermarkSettings {
                text: if self.watermark_image.trim().is_empty() {
                    optional_text(&self.watermark_text)
                } else {
                    None
                },
                image: optional_text(&self.watermark_image).map(PathBuf::from),
                pages: optional_text(&self.watermark_pages),
                placement: mpdfu_engine::TextPlacement::Preset(self.watermark_position),
                font: self.watermark_font,
                font_size: self.watermark_size,
                color: self.watermark_color,
                opacity: self.watermark_opacity,
                rotation_degrees: self.watermark_rotation,
                image_scale: self.watermark_scale,
            }),
            InsertTool::HeaderFooter => InsertOperation::HeaderFooter(HeaderFooterSettings {
                header: optional_text(&self.header),
                footer: optional_text(&self.footer),
                pages: optional_text(&self.header_footer_pages),
                alignment: self.header_footer_alignment,
                font: self.header_footer_font,
                font_size: self.header_footer_size,
                color: self.header_footer_color,
                margin_top: self.header_footer_margin_top,
                margin_bottom: self.header_footer_margin_bottom,
                margin_left: self.header_footer_margin_left,
                margin_right: self.header_footer_margin_right,
            }),
            InsertTool::PageNumbers => InsertOperation::PageNumbers(PageNumberSettings {
                format: self.number_format.clone(),
                start: self.number_start,
                position: self.number_position,
                pages: optional_text(&self.number_pages),
                font: self.number_font,
                font_size: self.number_size,
                color: self.number_color,
            }),
            InsertTool::InsertPages => InsertOperation::InsertPages(InsertPagesSettings {
                source: PathBuf::from(
                    trimmed(&self.insert_source)
                        .ok_or_else(|| usage("insert pages needs a source document"))?,
                ),
                source_pages: optional_text(&self.insert_source_pages),
                position: InsertPosition::parse(&self.insert_position)
                    .ok_or_else(|| usage("position must be start, end, or after:<N>"))?,
            }),
            InsertTool::InsertImage => InsertOperation::InsertImage(InsertImageSettings {
                image: PathBuf::from(
                    trimmed(&self.insert_image)
                        .ok_or_else(|| usage("insert image needs an image file"))?,
                ),
                pages: optional_text(&self.insert_image_pages),
                rect: None,
                placement: self.insert_image_placement,
                width: parse_optional_number(&self.insert_image_width, "image width")?,
                height: parse_optional_number(&self.insert_image_height, "image height")?,
                opacity: self.insert_image_opacity,
            }),
            InsertTool::InsertLink => {
                let region = match trimmed(&self.link_region) {
                    Some(text) => Some(parse_region(text, "link region")?),
                    None => None,
                };
                InsertOperation::InsertLink(InsertLinkSettings {
                    url: self.link_url.clone(),
                    pages: optional_text(&self.link_pages),
                    region,
                    text: optional_text(&self.link_text),
                    border_width: self.link_border_width,
                    border_color: self.link_border_color,
                    highlight: self.link_highlight,
                    flatten: self.link_flatten,
                })
            }
            InsertTool::Flatten => {
                if !self.flatten_confirmed {
                    return Err(usage(
                        "flattening is destructive: confirm it in the form first",
                    ));
                }
                InsertOperation::Flatten(FlattenSettings {
                    forms: self.flatten_forms,
                    annotations: self.flatten_annotations,
                    links: self.flatten_links,
                })
            }
        };
        operation.validate()?;
        Ok(operation)
    }

    /// The validated job for the current form values.
    ///
    /// # Errors
    /// Usage errors for missing inputs, invalid settings, or an explicit
    /// output used with several inputs.
    pub fn job(&self) -> Result<InsertJob> {
        let inputs = self.input_paths();
        if inputs.is_empty() {
            return Err(usage("at least one input document is required"));
        }
        let operation = self.operation()?;
        let output = optional_text(&self.output).map(PathBuf::from);
        let mut job = InsertJob::batch(inputs, operation)
            .flatten(self.flatten || matches!(self.tool, InsertTool::Flatten));
        job.output = output;
        job.validate()?;
        Ok(job)
    }

    /// Global options for running the job (password redacted in `Debug`).
    #[must_use]
    pub fn context(&self) -> OperationContext {
        let mut context = OperationContext {
            out_dir: optional_text(&self.out_dir).map(PathBuf::from),
            overwrite: self.overwrite,
            dry_run: self.dry_run,
            ..OperationContext::new()
        };
        if !self.password.is_empty() {
            context.password = Some(Secret::from_text(self.password.as_str()));
        }
        context
    }

    /// Load serialised settings back into the matching tool fields.
    pub fn apply_operation(&mut self, operation: &InsertOperation) {
        self.tool = operation.tool();
        match operation {
            InsertOperation::Watermark(settings) => {
                self.watermark_text = settings.text.clone().unwrap_or_default();
                self.watermark_image = settings
                    .image
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default();
                self.watermark_pages = settings.pages.clone().unwrap_or_default();
                self.watermark_position = match settings.placement {
                    mpdfu_engine::TextPlacement::Preset(preset) => preset,
                    mpdfu_engine::TextPlacement::Absolute { .. } => TextPreset::Center,
                };
                self.watermark_font = settings.font;
                self.watermark_size = settings.font_size;
                self.watermark_color = settings.color;
                self.watermark_opacity = settings.opacity;
                self.watermark_rotation = settings.rotation_degrees;
                self.watermark_scale = settings.image_scale;
            }
            InsertOperation::HeaderFooter(settings) => {
                self.header = settings.header.clone().unwrap_or_default();
                self.footer = settings.footer.clone().unwrap_or_default();
                self.header_footer_pages = settings.pages.clone().unwrap_or_default();
                self.header_footer_alignment = settings.alignment;
                self.header_footer_font = settings.font;
                self.header_footer_size = settings.font_size;
                self.header_footer_color = settings.color;
                self.header_footer_margin_top = settings.margin_top;
                self.header_footer_margin_bottom = settings.margin_bottom;
                self.header_footer_margin_left = settings.margin_left;
                self.header_footer_margin_right = settings.margin_right;
            }
            InsertOperation::PageNumbers(settings) => {
                self.number_format.clone_from(&settings.format);
                self.number_start = settings.start;
                self.number_position = settings.position;
                self.number_pages = settings.pages.clone().unwrap_or_default();
                self.number_font = settings.font;
                self.number_size = settings.font_size;
                self.number_color = settings.color;
            }
            InsertOperation::InsertPages(settings) => {
                self.insert_source = settings.source.display().to_string();
                self.insert_source_pages = settings.source_pages.clone().unwrap_or_default();
                self.insert_position = settings.position.as_str();
            }
            InsertOperation::InsertImage(settings) => {
                self.insert_image = settings.image.display().to_string();
                self.insert_image_pages = settings.pages.clone().unwrap_or_default();
                self.insert_image_placement = settings.placement;
                self.insert_image_width = settings
                    .width
                    .map(|value| value.to_string())
                    .unwrap_or_default();
                self.insert_image_height = settings
                    .height
                    .map(|value| value.to_string())
                    .unwrap_or_default();
                self.insert_image_opacity = settings.opacity;
            }
            InsertOperation::InsertLink(settings) => {
                self.link_url.clone_from(&settings.url);
                self.link_pages = settings.pages.clone().unwrap_or_default();
                self.link_region = settings.region.map(region_text).unwrap_or_default();
                self.link_text = settings.text.clone().unwrap_or_default();
                self.link_border_width = settings.border_width;
                self.link_border_color = settings.border_color;
                self.link_highlight = settings.highlight;
                self.link_flatten = settings.flatten;
            }
            InsertOperation::Flatten(settings) => {
                self.flatten_forms = settings.forms;
                self.flatten_annotations = settings.annotations;
                self.flatten_links = settings.links;
            }
        }
    }

    /// Preview line for the current tool (parameters, expanded templates).
    #[must_use]
    pub fn preview(&self, clock: &dyn crate::insert::text::Clock, pages: u32) -> String {
        match self.tool {
            InsertTool::Watermark => format!(
                "{} @ {} | size {} | opacity {} | rotation {}",
                self.watermark_text,
                self.watermark_position.as_str(),
                self.watermark_size,
                self.watermark_opacity,
                self.watermark_rotation
            ),
            InsertTool::HeaderFooter => crate::insert::ops::header_preview(
                &HeaderFooterSettings {
                    header: optional_text(&self.header),
                    footer: optional_text(&self.footer),
                    ..HeaderFooterSettings::default()
                },
                clock,
                pages,
            ),
            InsertTool::PageNumbers => crate::insert::ops::page_number_preview(
                &PageNumberSettings {
                    format: self.number_format.clone(),
                    start: self.number_start,
                    ..PageNumberSettings::default()
                },
                pages,
            ),
            InsertTool::InsertPages => format!(
                "{} {}",
                self.insert_source,
                InsertPosition::parse(&self.insert_position)
                    .map_or_else(|| self.insert_position.clone(), InsertPosition::as_str)
            ),
            InsertTool::InsertImage => format!(
                "{} @ {} | {} x {} | opacity {}",
                self.insert_image,
                self.insert_image_placement.as_str(),
                if self.insert_image_width.trim().is_empty() {
                    "auto".to_owned()
                } else {
                    self.insert_image_width.clone()
                },
                if self.insert_image_height.trim().is_empty() {
                    "auto".to_owned()
                } else {
                    self.insert_image_height.clone()
                },
                self.insert_image_opacity
            ),
            InsertTool::InsertLink => format!(
                "{} -> {}",
                self.link_url,
                if self.link_region.trim().is_empty() {
                    format!("text '{}'", self.link_text)
                } else {
                    format!("region {}", self.link_region)
                }
            ),
            InsertTool::Flatten => format!(
                "forms {} | annotations {} | links {}",
                self.flatten_forms, self.flatten_annotations, self.flatten_links
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{InsertForm, parse_color, parse_region};
    use crate::insert::model::{InsertOperation, InsertTool};
    use mpdfu_engine::{LinkHighlight, TextPreset};

    #[test]
    fn input_lines_are_trimmed_and_filtered() {
        let form = InsertForm {
            inputs: " a.pdf \n\n b.pdf\n".to_owned(),
            ..InsertForm::default()
        };
        let paths = form.input_paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], std::path::PathBuf::from("a.pdf"));
    }

    #[test]
    fn every_tool_builds_its_operation() -> Result<(), Box<dyn std::error::Error>> {
        let cases = [
            InsertTool::Watermark,
            InsertTool::HeaderFooter,
            InsertTool::PageNumbers,
            InsertTool::InsertPages,
            InsertTool::InsertImage,
            InsertTool::InsertLink,
            InsertTool::Flatten,
        ];
        for tool in cases {
            let mut form = InsertForm {
                tool,
                inputs: "in.pdf".to_owned(),
                flatten_confirmed: true,
                insert_source: "source.pdf".to_owned(),
                insert_image: "image.png".to_owned(),
                link_region: "10,10,50,20".to_owned(),
                ..InsertForm::default()
            };
            if tool == InsertTool::InsertPages {
                form.insert_source = "source.pdf".to_owned();
            }
            let operation = form.operation()?;
            assert_eq!(operation.tool(), tool);
            assert!(form.job().is_ok(), "job for {tool:?}");
        }
        Ok(())
    }

    #[test]
    fn missing_inputs_and_bad_values_are_usage_errors() {
        let form = InsertForm::default();
        assert!(form.job().is_err());
        assert!(parse_region("1,2,3", "region").is_err());
        assert!(parse_region("1,2,0,4", "region").is_err());
        assert!(parse_color("1,2", "colour").is_err());
        assert!(parse_color("1,0.5,2", "colour").is_err());
        assert!(parse_color("0.1,0.2,0.3", "colour").is_ok());
    }

    #[test]
    fn flatten_needs_confirmation() {
        let form = InsertForm {
            tool: InsertTool::Flatten,
            inputs: "in.pdf".to_owned(),
            flatten_confirmed: false,
            ..InsertForm::default()
        };
        let err = form
            .operation()
            .err()
            .ok_or("must fail")
            .map(|e| e.to_string());
        assert!(err.unwrap_or_default().contains("destructive"));
    }

    #[test]
    fn apply_operation_roundtrips_and_previews() {
        let mut form = InsertForm::default();
        let operation = InsertOperation::Watermark(crate::insert::model::WatermarkSettings {
            text: Some("DRAFT".to_owned()),
            placement: mpdfu_engine::TextPlacement::Preset(TextPreset::TopRight),
            ..crate::insert::model::WatermarkSettings::default()
        });
        form.apply_operation(&operation);
        assert_eq!(form.tool, InsertTool::Watermark);
        assert_eq!(form.watermark_text, "DRAFT");
        assert_eq!(form.watermark_position, TextPreset::TopRight);
        assert!(
            form.preview(&crate::insert::text::FixedClock::deterministic(), 3)
                .contains("DRAFT")
        );
        form.link_highlight = LinkHighlight::Push;
    }
}
