//! Serializable data model for visual document comparison.
//!
//! The model is the contract between the compare engine (this crate), the
//! GUI view, and the optional local report export. Every type derives
//! `serde` so a [`CompareReport`] round-trips through JSON unchanged, and
//! every detection parameter is part of the report so a saved result can be
//! interpreted later without guessing the settings.

use serde::{Deserialize, Serialize};

/// Resolution pages are rendered at for comparison, in dots per inch.
///
/// 150 dpi gives roughly 2x the PDF user-space coordinates (150/72), which
/// keeps small text differences visible while keeping a letter page around
/// 2 megapixels.
pub const COMPARE_DPI: f64 = 150.0;

/// A pixel counts as different when any RGB channel differs by more than
/// this value (16/255, about 6%).
pub const CHANNEL_DIFFERENCE_THRESHOLD: u8 = 16;

/// Chebyshev distance, in pixels, within which differing pixels are joined
/// into one cluster (8 px).
pub const CLUSTER_TOLERANCE_PX: u32 = 8;

/// Minimum width of a qualifying difference region, in pixels.
pub const MIN_REGION_WIDTH_PX: u32 = 20;

/// Minimum height of a qualifying difference region, in pixels.
pub const MIN_REGION_HEIGHT_PX: u32 = 20;

/// Which document a page or region belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PageSide {
    /// The left document only.
    Left,
    /// The right document only.
    Right,
    /// Both documents (a page pair, or a region that is meaningful on both
    /// rendered pages).
    Both,
}

impl PageSide {
    /// Short stable machine-readable name used in exports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Both => "both",
        }
    }

    /// The opposite single side (`Both` maps to itself).
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Both => Self::Both,
        }
    }
}

/// Axis-aligned rectangle in rendered pixels, anchored at the top-left of
/// the page image (y grows downward, matching the renderer's row order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PixelRect {
    /// Left edge, in pixels.
    pub x: u32,
    /// Top edge, in pixels.
    pub y: u32,
    /// Width, in pixels.
    pub width: u32,
    /// Height, in pixels.
    pub height: u32,
}

impl PixelRect {
    /// A rectangle from its position and size.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// A rectangle from inclusive pixel bounds `(x0, y0)`-`(x1, y1)`.
    #[must_use]
    pub const fn from_bounds(x0: u32, y0: u32, x1: u32, y1: u32) -> Self {
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0).saturating_add(1),
            height: y1.saturating_sub(y0).saturating_add(1),
        }
    }

    /// Right edge, exclusive.
    #[must_use]
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Bottom edge, exclusive.
    #[must_use]
    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Area in pixels, saturating on overflow.
    #[must_use]
    pub const fn area(self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64)
    }

    /// Whether this rectangle fully contains `other`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// Intersection area with `other`, in pixels.
    #[must_use]
    pub fn intersection_area(self, other: Self) -> u64 {
        let width = self
            .right()
            .min(other.right())
            .saturating_sub(self.x.max(other.x));
        let height = self
            .bottom()
            .min(other.bottom())
            .saturating_sub(self.y.max(other.y));
        u64::from(width).saturating_mul(u64::from(height))
    }

    /// Intersection-over-union with `other` in `0.0..=1.0`.
    ///
    /// Identical rectangles give `1.0`; disjoint (or merely edge-touching)
    /// rectangles give `0.0`. Degenerate zero-area rectangles never
    /// intersect anything, so the result is `0.0` whenever the union is
    /// empty as well.
    #[must_use]
    #[allow(
        clippy::cast_precision_loss,
        reason = "region areas are far below the exactly representable integer range"
    )]
    pub fn iou(self, other: Self) -> f64 {
        let intersection = self.intersection_area(other) as f64;
        let union = self.area() as f64 + other.area() as f64 - intersection;
        if union <= 0.0 {
            0.0
        } else {
            intersection / union
        }
    }
}

/// Effective page size, in PDF points (1/72 inch).
///
/// These are the *displayed* dimensions reported by the engine: the crop box
/// if present, else the media box, with width and height swapped for 90/270
/// degree rotation. They are compared exactly (no tolerance).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageDimensions {
    /// Effective width in points.
    pub width_points: f64,
    /// Effective height in points.
    pub height_points: f64,
}

impl PageDimensions {
    /// Dimensions from width and height in points.
    #[must_use]
    pub const fn new(width_points: f64, height_points: f64) -> Self {
        Self {
            width_points,
            height_points,
        }
    }

    /// Whether two sizes are exactly equal in points.
    #[must_use]
    #[allow(
        clippy::float_cmp,
        reason = "exact comparison is the documented requirement: page sizes are reported without tolerance"
    )]
    pub fn same_as(self, other: Self) -> bool {
        self.width_points == other.width_points && self.height_points == other.height_points
    }

    /// Compact `width x height` text for exports (`595 x 842 pt`).
    #[must_use]
    pub fn describe(self) -> String {
        format!("{} x {} pt", self.width_points, self.height_points)
    }
}

/// Alignment state of one page index (1-based over the longer document).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PageStatus {
    /// The page exists in both documents and was compared.
    Compared,
    /// The page exists only in the left document.
    OnlyLeft,
    /// The page exists only in the right document.
    OnlyRight,
}

impl PageStatus {
    /// Short stable machine-readable name used in exports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compared => "compared",
            Self::OnlyLeft => "only-left",
            Self::OnlyRight => "only-right",
        }
    }
}

/// One qualifying difference region inside a rendered page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRegion {
    /// 1-based page index in the aligned document order.
    pub page: u32,
    /// Which side(s) the region applies to (`Both` for compared page pairs).
    pub side: PageSide,
    /// Bounding box of the differing pixels, in rendered pixels.
    pub rect: PixelRect,
    /// Number of differing pixels inside the bounding box.
    pub differing_pixels: u64,
    /// Largest single-channel difference found in the region (0-255).
    pub max_channel_delta: u8,
}

impl DiffRegion {
    /// Short summary used by the GUI list and exports.
    #[must_use]
    pub fn describe(&self) -> String {
        format!(
            "{}x{} px at ({}, {}); {} differing px, max delta {}",
            self.rect.width,
            self.rect.height,
            self.rect.x,
            self.rect.y,
            self.differing_pixels,
            self.max_channel_delta
        )
    }
}

/// Result for one aligned page index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageComparison {
    /// 1-based page index.
    pub page: u32,
    /// Alignment state.
    pub status: PageStatus,
    /// Left page dimensions when the page exists there.
    pub left: Option<PageDimensions>,
    /// Right page dimensions when the page exists there.
    pub right: Option<PageDimensions>,
    /// Whether both pages exist and their point sizes differ exactly.
    pub size_mismatch: bool,
    /// Qualifying difference regions, sorted top-to-bottom, left-to-right.
    pub regions: Vec<DiffRegion>,
    /// Plain-language reason when a page pair could not be rendered.
    pub render_error: Option<String>,
}

impl PageComparison {
    /// Whether this page has any reported difference (region, size, or
    /// one-sided presence).
    #[must_use]
    pub fn has_difference(&self) -> bool {
        self.status != PageStatus::Compared
            || self.size_mismatch
            || !self.regions.is_empty()
            || self.render_error.is_some()
    }
}

/// Exact page-count comparison between the two documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageCountComparison {
    /// Pages in the left document.
    pub left: u32,
    /// Pages in the right document.
    pub right: u32,
    /// Whether the counts are equal.
    pub equal: bool,
}

impl PageCountComparison {
    /// Compare two page counts exactly.
    #[must_use]
    pub const fn new(left: u32, right: u32) -> Self {
        Self {
            left,
            right,
            equal: left == right,
        }
    }

    /// Number of aligned page indices (`max` of both counts).
    #[must_use]
    pub const fn aligned_pages(self) -> u32 {
        if self.left > self.right {
            self.left
        } else {
            self.right
        }
    }

    /// Pages present in only one document (`|left - right|`).
    #[must_use]
    pub const fn one_sided_pages(self) -> u32 {
        self.left.abs_diff(self.right)
    }
}

/// One page listed in the size entries: a page whose exact point size
/// differs between the documents, or a page that exists on one side only.
///
/// `mismatch` is true only for the first case; one-sided pages carry the size
/// of the side that exists and `mismatch == false`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageSizeEntry {
    /// 1-based page index.
    pub page: u32,
    /// Left size, when the page exists there.
    pub left: Option<PageDimensions>,
    /// Right size, when the page exists there.
    pub right: Option<PageDimensions>,
    /// Whether both sides exist and their exact point sizes differ.
    pub mismatch: bool,
}

impl PageSizeEntry {
    /// Compare the sizes of one page index.
    #[must_use]
    pub fn new(page: u32, left: Option<PageDimensions>, right: Option<PageDimensions>) -> Self {
        let mismatch = match (left, right) {
            (Some(left), Some(right)) => !left.same_as(right),
            _ => false,
        };
        Self {
            page,
            left,
            right,
            mismatch,
        }
    }
}

/// Detection parameters recorded with every report.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompareParameters {
    /// Render resolution in dpi.
    pub dpi: f64,
    /// Per-channel difference threshold (strictly greater counts).
    pub channel_threshold: u8,
    /// Cluster tolerance in pixels (Chebyshev distance).
    pub cluster_tolerance_px: u32,
    /// Minimum qualifying region width in pixels.
    pub min_region_width_px: u32,
    /// Minimum qualifying region height in pixels.
    pub min_region_height_px: u32,
}

impl CompareParameters {
    /// The fixed parameters this implementation uses.
    #[must_use]
    pub const fn standard() -> Self {
        Self {
            dpi: COMPARE_DPI,
            channel_threshold: CHANNEL_DIFFERENCE_THRESHOLD,
            cluster_tolerance_px: CLUSTER_TOLERANCE_PX,
            min_region_width_px: MIN_REGION_WIDTH_PX,
            min_region_height_px: MIN_REGION_HEIGHT_PX,
        }
    }
}

impl Default for CompareParameters {
    fn default() -> Self {
        Self::standard()
    }
}

/// Aggregate counts over the whole comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompareSummary {
    /// Pages that exist in both documents.
    pub aligned_pages: u32,
    /// Pages that exist in only one document.
    pub one_sided_pages: u32,
    /// Pages whose sizes differ exactly.
    pub size_mismatch_pages: u32,
    /// Pages with at least one qualifying region.
    pub pages_with_regions: u32,
    /// Total qualifying regions.
    pub region_count: u64,
    /// Pages that could not be rendered (their `render_error` explains why).
    pub render_error_pages: u32,
    /// True when no difference of any kind was reported.
    pub identical: bool,
}

/// Complete result of one visual comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareReport {
    /// Detection parameters used for this run.
    pub parameters: CompareParameters,
    /// Exact page-count comparison.
    pub page_count: PageCountComparison,
    /// Per-page results for every aligned page index.
    pub pages: Vec<PageComparison>,
    /// Explicit size entries: one per page with a size mismatch.
    pub page_size_entries: Vec<PageSizeEntry>,
    /// Aggregate counts.
    pub summary: CompareSummary,
    /// What this comparison does and does not detect.
    pub limitations: Vec<String>,
}

impl CompareReport {
    /// Limits statement recorded in every report and shown in the GUI help.
    #[must_use]
    pub fn standard_limitations() -> Vec<String> {
        vec![
            "Comparison is visual and page-region based: it does not track semantic or word-level changes.".to_owned(),
            "Small rendering or antialiasing differences may be flagged, and identical-looking text in different fonts may not be.".to_owned(),
            "Page counts and page sizes are reported exactly, without tolerance.".to_owned(),
            "Pixel regions are computed only for pages whose sizes match; a page-size mismatch is reported exactly on its own.".to_owned(),
            "Text content, annotations, links, forms, and metadata are not compared; only rendered pixels, page counts, and page sizes are.".to_owned(),
            "Regions are bounding boxes of differing pixels, not individual changed objects.".to_owned(),
        ]
    }

    /// Whether the report lists no difference at all.
    #[must_use]
    pub fn identical(&self) -> bool {
        self.summary.identical
    }

    /// Every region across all pages, in page then position order.
    pub fn regions(&self) -> impl Iterator<Item = &DiffRegion> {
        self.pages.iter().flat_map(|page| page.regions.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::PixelRect;

    #[test]
    fn iou_of_identical_rects_is_one() {
        let rect = PixelRect::new(10, 10, 40, 30);
        assert!((rect.iou(rect) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn iou_of_disjoint_rects_is_zero() {
        let a = PixelRect::new(0, 0, 10, 10);
        let b = PixelRect::new(20, 20, 10, 10);
        assert!(a.iou(b).abs() < f64::EPSILON);
        assert!(b.iou(a).abs() < f64::EPSILON);
    }

    #[test]
    fn iou_of_edge_touching_rects_is_zero() {
        // They share only an edge: the intersection area is empty.
        let a = PixelRect::new(0, 0, 10, 10);
        let b = PixelRect::new(10, 0, 10, 10);
        assert!(a.iou(b).abs() < f64::EPSILON);
    }

    #[test]
    fn iou_of_partial_overlap_matches_hand_computation() {
        // a: 10x10 at (0,0); b: 10x10 at (5,0). Intersection 5x10 = 50,
        // union 100 + 100 - 50 = 150 -> 1/3.
        let a = PixelRect::new(0, 0, 10, 10);
        let b = PixelRect::new(5, 0, 10, 10);
        assert!((a.iou(b) - 1.0 / 3.0).abs() < 1e-12);
        assert!((a.iou(b) - b.iou(a)).abs() < 1e-12, "IoU is symmetric");
    }

    #[test]
    fn iou_of_a_contained_rect_is_the_area_ratio() {
        let outer = PixelRect::new(0, 0, 20, 20); // 400 px
        let inner = PixelRect::new(5, 5, 10, 10); // 100 px
        assert!((outer.iou(inner) - 0.25).abs() < 1e-12);
        assert!((inner.iou(outer) - 0.25).abs() < 1e-12);
    }

    #[test]
    fn iou_with_degenerate_rects_is_zero() {
        let empty = PixelRect::new(5, 5, 0, 0);
        let horizontal_line = PixelRect::new(0, 0, 10, 0);
        let vertical_line = PixelRect::new(0, 0, 0, 10);
        let solid = PixelRect::new(0, 0, 10, 10);
        assert!(empty.iou(empty).abs() < f64::EPSILON);
        assert!(empty.iou(solid).abs() < f64::EPSILON);
        assert!(horizontal_line.iou(solid).abs() < f64::EPSILON);
        assert!(vertical_line.iou(solid).abs() < f64::EPSILON);
        assert!(solid.iou(horizontal_line).abs() < f64::EPSILON);
    }

    #[test]
    fn from_bounds_and_area_are_inclusive() {
        let rect = PixelRect::from_bounds(10, 20, 19, 29);
        assert_eq!(rect, PixelRect::new(10, 20, 10, 10));
        assert_eq!(rect.area(), 100);
        assert_eq!(rect.right(), 20);
        assert_eq!(rect.bottom(), 30);
        assert!(rect.contains(PixelRect::new(12, 22, 3, 3)));
        assert!(!rect.contains(PixelRect::new(12, 22, 30, 3)));
    }
}
