//! Local report export for comparison results.
//!
//! Both formats are pure in-memory serialisations: nothing here touches the
//! network, and the GUI writes the returned bytes through the runtime's
//! atomic local-write API. JSON is the full [`CompareReport`] (every field,
//! losslessly round-trippable). CSV is one flat table with a fixed header so
//! spreadsheets and scripts can read it:
//!
//! ```text
//! kind,page,side,rect_x,rect_y,rect_width,rect_height,differing_pixels,max_channel_delta,left,right,detail
//! ```
//!
//! `kind` is one of `page_count`, `region`, `page_size`, `one_sided`, or
//! `render_error`; unused columns are empty.

use crate::compare::model::{CompareReport, PageDimensions, PageSide, PageStatus};
use mpdfu_runtime::{MpdfuError, Result};

/// CSV header written before every row set.
pub const CSV_HEADER: &str = "kind,page,side,rect_x,rect_y,rect_width,rect_height,differing_pixels,max_channel_delta,left,right,detail";

impl CompareReport {
    /// Serialise the report as pretty JSON.
    ///
    /// # Errors
    /// Internal error if the report cannot be serialised (it always can in
    /// practice; this keeps the API panic-free).
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|error| {
            MpdfuError::internal(format!("could not serialise the report: {error}"))
        })
    }

    /// Serialise the report as one CSV table (header plus rows).
    ///
    /// The output is deterministic: the page-count row first, then per page:
    /// one-sided, size-mismatch, render-error, and region rows in detection
    /// order.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut out = String::with_capacity(CSV_HEADER.len() + self.pages.len() * 96);
        out.push_str(CSV_HEADER);
        out.push('\n');
        out.push_str(&row(&Row {
            kind: "page_count",
            page: 0,
            side: Some(PageSide::Both),
            left: self.page_count.left.to_string(),
            right: self.page_count.right.to_string(),
            detail: if self.page_count.equal {
                "page counts match".to_owned()
            } else {
                "page counts differ".to_owned()
            },
            ..Row::default()
        }));
        for page in &self.pages {
            match page.status {
                PageStatus::OnlyLeft | PageStatus::OnlyRight => {
                    let side = if page.status == PageStatus::OnlyLeft {
                        PageSide::Left
                    } else {
                        PageSide::Right
                    };
                    out.push_str(&row(&Row {
                        kind: "one_sided",
                        page: page.page,
                        side: Some(side),
                        left: page.left.map_or_else(String::new, PageDimensions::describe),
                        right: page
                            .right
                            .map_or_else(String::new, PageDimensions::describe),
                        detail: "page present in one document only".to_owned(),
                        ..Row::default()
                    }));
                }
                PageStatus::Compared => {}
            }
            if page.size_mismatch {
                out.push_str(&row(&Row {
                    kind: "page_size",
                    page: page.page,
                    side: Some(PageSide::Both),
                    left: page.left.map_or_else(String::new, PageDimensions::describe),
                    right: page
                        .right
                        .map_or_else(String::new, PageDimensions::describe),
                    detail: "page sizes differ exactly".to_owned(),
                    ..Row::default()
                }));
            }
            if let Some(error) = &page.render_error {
                out.push_str(&row(&Row {
                    kind: "render_error",
                    page: page.page,
                    side: Some(PageSide::Both),
                    detail: error.clone(),
                    ..Row::default()
                }));
            }
            for region in &page.regions {
                out.push_str(&row(&Row {
                    kind: "region",
                    page: region.page,
                    side: Some(region.side),
                    rect_x: region.rect.x.to_string(),
                    rect_y: region.rect.y.to_string(),
                    rect_width: region.rect.width.to_string(),
                    rect_height: region.rect.height.to_string(),
                    differing_pixels: region.differing_pixels.to_string(),
                    max_channel_delta: region.max_channel_delta.to_string(),
                    detail: region.describe(),
                    ..Row::default()
                }));
            }
        }
        out
    }
}

/// One CSV row before escaping; empty strings become empty columns.
#[derive(Default)]
struct Row<'a> {
    kind: &'a str,
    page: u32,
    side: Option<PageSide>,
    rect_x: String,
    rect_y: String,
    rect_width: String,
    rect_height: String,
    differing_pixels: String,
    max_channel_delta: String,
    left: String,
    right: String,
    detail: String,
}

fn row(row: &Row<'_>) -> String {
    let page = if row.page == 0 {
        String::new()
    } else {
        row.page.to_string()
    };
    let columns = [
        row.kind.to_owned(),
        page,
        row.side.unwrap_or(PageSide::Both).as_str().to_owned(),
        row.rect_x.clone(),
        row.rect_y.clone(),
        row.rect_width.clone(),
        row.rect_height.clone(),
        row.differing_pixels.clone(),
        row.max_channel_delta.clone(),
        row.left.clone(),
        row.right.clone(),
        row.detail.clone(),
    ];
    let mut out = columns
        .iter()
        .map(|column| escape_csv(column))
        .collect::<Vec<_>>()
        .join(",");
    out.push('\n');
    out
}

/// Quote a CSV field when it contains a comma, quote, or line break.
fn escape_csv(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{CSV_HEADER, escape_csv};
    use crate::compare::model::{
        CompareParameters, CompareReport, CompareSummary, DiffRegion, PageComparison,
        PageCountComparison, PageDimensions, PageSide, PageSizeEntry, PageStatus, PixelRect,
    };

    fn sample_report() -> CompareReport {
        CompareReport {
            parameters: CompareParameters::standard(),
            page_count: PageCountComparison::new(3, 2),
            pages: vec![
                PageComparison {
                    page: 1,
                    status: PageStatus::Compared,
                    left: Some(PageDimensions::new(612.0, 792.0)),
                    right: Some(PageDimensions::new(612.0, 792.0)),
                    size_mismatch: false,
                    regions: vec![DiffRegion {
                        page: 1,
                        side: PageSide::Both,
                        rect: PixelRect::new(10, 20, 30, 40),
                        differing_pixels: 500,
                        max_channel_delta: 200,
                    }],
                    render_error: None,
                },
                PageComparison {
                    page: 2,
                    status: PageStatus::Compared,
                    left: Some(PageDimensions::new(612.0, 792.0)),
                    right: Some(PageDimensions::new(595.0, 842.0)),
                    size_mismatch: true,
                    regions: Vec::new(),
                    render_error: None,
                },
                PageComparison {
                    page: 3,
                    status: PageStatus::OnlyLeft,
                    left: Some(PageDimensions::new(612.0, 792.0)),
                    right: None,
                    size_mismatch: false,
                    regions: Vec::new(),
                    render_error: None,
                },
            ],
            page_size_entries: vec![
                PageSizeEntry::new(
                    2,
                    Some(PageDimensions::new(612.0, 792.0)),
                    Some(PageDimensions::new(595.0, 842.0)),
                ),
                PageSizeEntry::new(3, Some(PageDimensions::new(612.0, 792.0)), None),
            ],
            summary: CompareSummary {
                aligned_pages: 2,
                one_sided_pages: 1,
                size_mismatch_pages: 1,
                pages_with_regions: 1,
                region_count: 1,
                render_error_pages: 0,
                identical: false,
            },
            limitations: CompareReport::standard_limitations(),
        }
    }

    #[test]
    fn json_round_trips_the_report() -> Result<(), Box<dyn std::error::Error>> {
        let report = sample_report();
        let json = report.to_json()?;
        let parsed: CompareReport = serde_json::from_str(&json)?;
        assert_eq!(parsed, report);
        Ok(())
    }

    #[test]
    fn csv_has_a_fixed_header_and_one_row_per_entry() {
        let report = sample_report();
        let csv = report.to_csv();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], CSV_HEADER);
        // header + page_count + region + page_size + one_sided
        assert_eq!(lines.len(), 5);
        assert!(lines[1].starts_with("page_count,"));
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("region,1,both,10,20,30,40,500,200"))
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("page_size,2,both"))
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("one_sided,3,left"))
        );
        for line in &lines {
            assert_eq!(
                csv_fields(line).len(),
                CSV_HEADER.split(',').count(),
                "row has a fixed column count: {line}"
            );
        }
    }

    /// Minimal CSV field splitter that honours double-quoted fields.
    fn csv_fields(line: &str) -> Vec<String> {
        let mut fields = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '"' if quoted => {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        current.push('"');
                    } else {
                        quoted = false;
                    }
                }
                '"' => quoted = true,
                ',' if !quoted => fields.push(std::mem::take(&mut current)),
                other => current.push(other),
            }
        }
        fields.push(current);
        fields
    }

    #[test]
    fn csv_fields_are_escaped() {
        assert_eq!(escape_csv("plain"), "plain");
        assert_eq!(escape_csv("a,b"), "\"a,b\"");
        assert_eq!(escape_csv("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(escape_csv("line\nbreak"), "\"line\nbreak\"");
    }
}
