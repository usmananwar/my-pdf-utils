//! Reader view state: zoom, rotation, layout, and page position.
//!
//! Everything here is toolkit-independent so the GUI can render from it and
//! tests can drive it headlessly. Switching layout or zoom never reloads the
//! document and never drops the reading position: the current page and the
//! in-page scroll offset are carried through every change, and rotation is a
//! view-only value that is never written back to the file.

use serde::{Deserialize, Serialize};

/// Zoom presets offered by the reader toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomMode {
    /// Fit the whole page into the viewport.
    FitPage,
    /// Fit the page width into the viewport.
    FitWidth,
    /// Fit the page height into the viewport.
    FitHeight,
    /// A fixed percentage (`100` = 100%).
    Percent(u16),
}

impl ZoomMode {
    /// Discrete percentages stepped through by the zoom buttons.
    pub const LEVELS: [u16; 11] = [25, 50, 75, 100, 125, 150, 200, 300, 400, 600, 800];

    /// The default mode for a newly opened document.
    #[must_use]
    pub const fn default_for_reading() -> Self {
        Self::FitPage
    }

    /// Whether this is one of the fit modes.
    #[must_use]
    pub const fn is_fit(self) -> bool {
        matches!(self, Self::FitPage | Self::FitWidth | Self::FitHeight)
    }

    /// Display percentage for fixed zooms.
    #[must_use]
    pub const fn percent(self) -> Option<u16> {
        match self {
            Self::Percent(value) => Some(value),
            _ => None,
        }
    }
}

/// Resolved zoom factor for one page and viewport, in the range `0.1..=8.0`.
///
/// A zoom of `1.0` displays one PDF point as one logical pixel (72 dpi).
/// Non-finite or non-positive inputs fall back to `1.0` instead of
/// propagating a bad value into rendering.
#[must_use]
pub fn effective_zoom(mode: ZoomMode, page_size: (f64, f64), viewport: (f64, f64)) -> f32 {
    let (page_width, page_height) = page_size;
    let (view_width, view_height) = viewport;
    let raw = match mode {
        ZoomMode::Percent(percent) => f64::from(percent) / 100.0,
        ZoomMode::FitPage => {
            if page_width > 0.0 && page_height > 0.0 && view_width > 0.0 && view_height > 0.0 {
                (view_width / page_width).min(view_height / page_height)
            } else {
                1.0
            }
        }
        ZoomMode::FitWidth => {
            if page_width > 0.0 && view_width > 0.0 {
                view_width / page_width
            } else {
                1.0
            }
        }
        ZoomMode::FitHeight => {
            if page_height > 0.0 && view_height > 0.0 {
                view_height / page_height
            } else {
                1.0
            }
        }
    };
    if !raw.is_finite() || raw <= 0.0 {
        return 1.0;
    }
    // The cast is bounded by the clamp, so it is exact enough for display.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the value is clamped to a small range before the cast"
    )]
    let zoom = raw.clamp(0.1, 8.0) as f32;
    zoom
}

/// Non-destructive view rotation applied on top of the page's own rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewRotation {
    /// As stored in the document.
    #[default]
    None,
    /// Quarter turn clockwise.
    Cw90,
    /// Half turn.
    Cw180,
    /// Three quarter turns clockwise.
    Cw270,
}

impl ViewRotation {
    /// All rotations, in toolbar order.
    #[must_use]
    pub const fn all() -> [Self; 4] {
        [Self::None, Self::Cw90, Self::Cw180, Self::Cw270]
    }

    /// Rotation in degrees clockwise.
    #[must_use]
    pub const fn degrees(self) -> u16 {
        match self {
            Self::None => 0,
            Self::Cw90 => 90,
            Self::Cw180 => 180,
            Self::Cw270 => 270,
        }
    }

    /// Whether the displayed page swaps width and height.
    #[must_use]
    pub const fn swaps_dimensions(self) -> bool {
        matches!(self, Self::Cw90 | Self::Cw270)
    }

    /// Rotate one quarter turn clockwise.
    #[must_use]
    pub const fn rotate_cw(self) -> Self {
        match self {
            Self::None => Self::Cw90,
            Self::Cw90 => Self::Cw180,
            Self::Cw180 => Self::Cw270,
            Self::Cw270 => Self::None,
        }
    }

    /// Rotate one quarter turn counter-clockwise.
    #[must_use]
    pub const fn rotate_ccw(self) -> Self {
        match self {
            Self::None => Self::Cw270,
            Self::Cw90 => Self::None,
            Self::Cw180 => Self::Cw90,
            Self::Cw270 => Self::Cw180,
        }
    }
}

/// How pages are laid out in the reading area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    /// One page at a time.
    #[default]
    Single,
    /// Vertically stacked pages.
    Continuous,
    /// One page with the reading area maximised.
    Fullscreen,
}

impl LayoutMode {
    /// All modes, in selector order.
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Single, Self::Continuous, Self::Fullscreen]
    }
}

/// Per-document reading position and presentation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    page: usize,
    page_count: usize,
    zoom: ZoomMode,
    rotation: ViewRotation,
    layout: LayoutMode,
    scroll_offset: f32,
}

impl ViewState {
    /// A fresh state for a `page_count`-page document.
    #[must_use]
    pub fn new(page_count: usize) -> Self {
        Self {
            page: 1,
            page_count,
            zoom: ZoomMode::default_for_reading(),
            rotation: ViewRotation::None,
            layout: LayoutMode::Single,
            scroll_offset: 0.0,
        }
    }

    /// 1-based current page (clamped to the document).
    #[must_use]
    pub fn page(&self) -> usize {
        self.page
    }

    /// Number of pages.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// Current zoom mode.
    #[must_use]
    pub fn zoom_mode(&self) -> ZoomMode {
        self.zoom
    }

    /// Current view rotation.
    #[must_use]
    pub fn rotation(&self) -> ViewRotation {
        self.rotation
    }

    /// Current layout.
    #[must_use]
    pub fn layout(&self) -> LayoutMode {
        self.layout
    }

    /// In-page scroll offset, preserved when the layout changes.
    #[must_use]
    pub fn scroll_offset(&self) -> f32 {
        self.scroll_offset
    }

    /// Update the page count (for example after a document changes) and
    /// re-clamp the page.
    pub fn set_page_count(&mut self, page_count: usize) {
        self.page_count = page_count;
        self.page = self.page.clamp(1, page_count.max(1));
    }

    /// Jump to a 1-based page, clamped.
    pub fn set_page(&mut self, page: usize) {
        self.page = page.clamp(1, self.page_count.max(1));
        self.scroll_offset = 0.0;
    }

    /// Go to the next page. Returns whether the page changed.
    pub fn next_page(&mut self) -> bool {
        if self.page < self.page_count {
            self.page += 1;
            self.scroll_offset = 0.0;
            true
        } else {
            false
        }
    }

    /// Go to the previous page. Returns whether the page changed.
    pub fn previous_page(&mut self) -> bool {
        if self.page > 1 {
            self.page -= 1;
            self.scroll_offset = 0.0;
            true
        } else {
            false
        }
    }

    /// Set the zoom mode, keeping the current page and offset.
    pub fn set_zoom(&mut self, zoom: ZoomMode) {
        self.zoom = zoom;
    }

    /// Step to the next discrete zoom level above `effective`.
    pub fn zoom_in(&mut self, effective: f32) {
        let percent = (effective * 100.0).round();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "display percentages are small positive values"
        )]
        let percent = percent.clamp(0.0, 800.0) as u16;
        let next = ZoomMode::LEVELS
            .iter()
            .copied()
            .find(|level| *level > percent)
            .unwrap_or(*ZoomMode::LEVELS.last().unwrap_or(&800));
        self.zoom = ZoomMode::Percent(next);
    }

    /// Step to the next discrete zoom level below `effective`.
    pub fn zoom_out(&mut self, effective: f32) {
        let percent = (effective * 100.0).round();
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "display percentages are small positive values"
        )]
        let percent = percent.clamp(0.0, 800.0) as u16;
        let previous = ZoomMode::LEVELS
            .iter()
            .rev()
            .copied()
            .find(|level| *level < percent)
            .unwrap_or(*ZoomMode::LEVELS.first().unwrap_or(&25));
        self.zoom = ZoomMode::Percent(previous);
    }

    /// Rotate the view clockwise (never touches the file).
    pub fn rotate_cw(&mut self) {
        self.rotation = self.rotation.rotate_cw();
    }

    /// Rotate the view counter-clockwise (never touches the file).
    pub fn rotate_ccw(&mut self) {
        self.rotation = self.rotation.rotate_ccw();
    }

    /// Switch layout while keeping the page and scroll position.
    pub fn set_layout(&mut self, layout: LayoutMode) {
        self.layout = layout;
    }

    /// Record the in-page scroll offset so a layout switch can restore it.
    pub fn set_scroll_offset(&mut self, offset: f32) {
        if offset.is_finite() {
            self.scroll_offset = offset.max(0.0);
        }
    }

    /// Resolved zoom for a page size and viewport.
    #[must_use]
    pub fn effective_zoom(&self, page_size: (f64, f64), viewport: (f64, f64)) -> f32 {
        effective_zoom(self.zoom, page_size, viewport)
    }

    /// Rendering DPI for a resolved zoom (`72 dpi` at 100%).
    #[must_use]
    pub fn dpi(zoom: f32) -> f64 {
        72.0 * f64::from(zoom)
    }
}

#[cfg(test)]
mod tests {
    use super::{LayoutMode, ViewRotation, ViewState, ZoomMode, effective_zoom};

    #[test]
    fn fit_modes_resolve_against_the_viewport() {
        let page = (612.0, 792.0);
        let viewport = (612.0, 396.0);
        let page_fit = effective_zoom(ZoomMode::FitPage, page, viewport);
        assert!((page_fit - 0.5).abs() < 1e-6);
        let width_fit = effective_zoom(ZoomMode::FitWidth, page, viewport);
        assert!((width_fit - 1.0).abs() < 1e-6);
        let height_fit = effective_zoom(ZoomMode::FitHeight, page, viewport);
        assert!((height_fit - 0.5).abs() < 1e-6);
        let fixed = effective_zoom(ZoomMode::Percent(150), page, viewport);
        assert!((fixed - 1.5).abs() < 1e-6);
    }

    #[test]
    fn degenerate_geometry_falls_back_to_one() {
        assert!((effective_zoom(ZoomMode::FitPage, (0.0, 0.0), (100.0, 100.0)) - 1.0).abs() < 1e-6);
        assert!(
            (effective_zoom(ZoomMode::FitWidth, (100.0, 100.0), (0.0, 0.0)) - 1.0).abs() < 1e-6
        );
        assert!(
            (effective_zoom(ZoomMode::Percent(100), (100.0, 100.0), (100.0, 100.0)) - 1.0).abs()
                < 1e-6
        );
    }

    #[test]
    fn zoom_is_clamped_to_a_usable_range() {
        assert!(effective_zoom(ZoomMode::Percent(800), (1.0, 1.0), (100.0, 100.0)) <= 8.0);
        assert!(effective_zoom(ZoomMode::Percent(25), (10000.0, 10000.0), (1.0, 1.0)) >= 0.1);
    }

    #[test]
    fn rotation_cycles_and_swaps_dimensions() {
        assert_eq!(ViewRotation::None.rotate_cw(), ViewRotation::Cw90);
        assert_eq!(ViewRotation::Cw270.rotate_cw(), ViewRotation::None);
        assert_eq!(ViewRotation::None.rotate_ccw(), ViewRotation::Cw270);
        assert!(ViewRotation::Cw90.swaps_dimensions());
        assert!(ViewRotation::Cw270.swaps_dimensions());
        assert!(!ViewRotation::Cw180.swaps_dimensions());
        assert_eq!(ViewRotation::Cw180.degrees(), 180);
        assert_eq!(ViewRotation::all().len(), 4);
    }

    #[test]
    fn layout_switch_preserves_page_and_offset() {
        let mut view = ViewState::new(10);
        view.set_page(4);
        view.set_scroll_offset(120.0);
        view.set_zoom(ZoomMode::Percent(150));
        view.set_layout(LayoutMode::Continuous);
        assert_eq!(view.page(), 4);
        assert!((view.scroll_offset() - 120.0).abs() < f32::EPSILON);
        assert_eq!(view.zoom_mode(), ZoomMode::Percent(150));
        view.set_layout(LayoutMode::Fullscreen);
        assert_eq!(view.page(), 4);
        assert_eq!(view.layout(), LayoutMode::Fullscreen);
    }

    #[test]
    fn page_navigation_is_clamped() {
        let mut view = ViewState::new(3);
        assert!(!view.previous_page());
        assert!(view.next_page());
        assert!(view.next_page());
        assert!(!view.next_page());
        assert_eq!(view.page(), 3);
        view.set_page(0);
        assert_eq!(view.page(), 1);
        view.set_page(99);
        assert_eq!(view.page(), 3);
        view.set_page_count(2);
        assert_eq!(view.page(), 2);
    }

    #[test]
    fn zoom_steps_follow_the_discrete_levels() {
        let mut view = ViewState::new(1);
        view.set_zoom(ZoomMode::Percent(100));
        view.zoom_in(1.0);
        assert_eq!(view.zoom_mode(), ZoomMode::Percent(125));
        view.zoom_out(1.25);
        assert_eq!(view.zoom_mode(), ZoomMode::Percent(100));
        view.set_zoom(ZoomMode::FitPage);
        view.zoom_in(0.4);
        assert_eq!(view.zoom_mode(), ZoomMode::Percent(50));
        view.zoom_out(0.4);
        assert_eq!(view.zoom_mode(), ZoomMode::Percent(25));
        assert!((ViewState::dpi(1.0) - 72.0).abs() < f64::EPSILON);
    }

    #[test]
    fn rotation_is_view_only_state() {
        let mut view = ViewState::new(2);
        let before = view.page();
        view.rotate_cw();
        assert_eq!(view.rotation(), ViewRotation::Cw90);
        assert_eq!(view.page(), before);
        view.rotate_ccw();
        assert_eq!(view.rotation(), ViewRotation::None);
    }

    #[test]
    fn zoom_mode_helpers() {
        assert!(ZoomMode::FitWidth.is_fit());
        assert!(!ZoomMode::Percent(100).is_fit());
        assert_eq!(ZoomMode::Percent(150).percent(), Some(150));
        assert_eq!(ZoomMode::FitPage.percent(), None);
        assert_eq!(LayoutMode::all().len(), 3);
    }
}
