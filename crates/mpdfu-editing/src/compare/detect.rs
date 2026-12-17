//! Pixel-level difference detection between two rendered pages.
//!
//! ## Measurement method (the exact parameters are in [`super::model`])
//!
//! 1. Both pages are rendered at 150 dpi in sRGB color as RGBA8 pixel
//!    buffers. Comparison happens on the union canvas: the shorter page is
//!    treated as white (the renderer's page background) outside its bounds,
//!    so identical content on pages of different sizes does not produce
//!    spurious regions.
//! 2. A pixel is *different* when any of its R, G, B channels differs by more
//!    than 16 (alpha is ignored: page backgrounds are opaque).
//! 3. Differing pixels are grouped with an 8 px Chebyshev tolerance:
//!    the difference mask is dilated by half the tolerance (4 px, so pixels up
//!    to 8 px apart connect) and connected components are labelled on the
//!    dilated mask.
//! 4. Each component becomes a region whose bounding box is computed from the
//!    *original* differing pixels (not the dilated ones). A region qualifies
//!    only when that box is at least 20 x 20 px; isolated noise and thin
//!    lines are dropped.
//!
//! All buffers for one page pair are released before the next pair is
//! processed, so peak memory is bounded by one page pair.

use crate::compare::model::{
    CHANNEL_DIFFERENCE_THRESHOLD, CLUSTER_TOLERANCE_PX, DiffRegion, MIN_REGION_HEIGHT_PX,
    MIN_REGION_WIDTH_PX, PageSide, PixelRect,
};
use mpdfu_engine::RenderedPage;

/// RGB of one pixel, with white for coordinates outside the page.
fn rgb_at(page: &RenderedPage, x: u32, y: u32) -> [u8; 3] {
    if x >= page.width_px || y >= page.height_px {
        return [255, 255, 255];
    }
    let index = (y as usize * page.width_px as usize + x as usize) * 4;
    match page.rgba8.get(index..index + 3) {
        Some(pixel) => [pixel[0], pixel[1], pixel[2]],
        None => [255, 255, 255],
    }
}

/// Largest per-channel difference between two RGB pixels.
fn channel_delta(left: [u8; 3], right: [u8; 3]) -> u8 {
    left[0]
        .abs_diff(right[0])
        .max(left[1].abs_diff(right[1]))
        .max(left[2].abs_diff(right[2]))
}

/// Per-pixel maximum channel difference over the union canvas.
fn difference_map(left: &RenderedPage, right: &RenderedPage) -> (usize, usize, Vec<u8>) {
    let width = left.width_px.max(right.width_px) as usize;
    let height = left.height_px.max(right.height_px) as usize;
    let mut deltas = vec![0_u8; width * height];
    for y in 0..height {
        let row_start = y * width;
        for x in 0..width {
            let (Ok(x32), Ok(y32)) = (u32::try_from(x), u32::try_from(y)) else {
                continue;
            };
            deltas[row_start + x] = channel_delta(rgb_at(left, x32, y32), rgb_at(right, x32, y32));
        }
    }
    (width, height, deltas)
}

/// Dilate a binary mask by `radius` in the 8-neighbourhood (Chebyshev).
///
/// Two separable sliding-window passes (rows, then columns) using running
/// counts, so the cost is linear in the pixel count.
fn dilate(mask: &[u8], width: usize, height: usize, radius: usize) -> Vec<u8> {
    let mut horizontal = vec![0_u8; width * height];
    let mut prefix = vec![0_u32; width + 1];
    for y in 0..height {
        let row = &mask[y * width..(y + 1) * width];
        for x in 0..width {
            prefix[x + 1] = prefix[x] + u32::from(row[x] > 0);
        }
        for x in 0..width {
            let low = x.saturating_sub(radius);
            let high = (x + radius + 1).min(width);
            if prefix[high] > prefix[low] {
                horizontal[y * width + x] = 1;
            }
        }
    }
    let mut dilated = vec![0_u8; width * height];
    prefix = vec![0_u32; height + 1];
    for x in 0..width {
        for y in 0..height {
            prefix[y + 1] = prefix[y] + u32::from(horizontal[y * width + x] > 0);
        }
        for y in 0..height {
            let low = y.saturating_sub(radius);
            let high = (y + radius + 1).min(height);
            if prefix[high] > prefix[low] {
                dilated[y * width + x] = 1;
            }
        }
    }
    dilated
}

/// Statistics accumulated for one connected component.
struct ComponentStats {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
    differing_pixels: u64,
    max_delta: u8,
    seen: bool,
}

impl ComponentStats {
    fn new() -> Self {
        Self {
            min_x: u32::MAX,
            min_y: u32::MAX,
            max_x: 0,
            max_y: 0,
            differing_pixels: 0,
            max_delta: 0,
            seen: false,
        }
    }

    fn observe(&mut self, x: u32, y: u32, delta: u8) {
        self.seen = true;
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
        self.differing_pixels = self.differing_pixels.saturating_add(1);
        self.max_delta = self.max_delta.max(delta);
    }

    fn rect(&self) -> Option<PixelRect> {
        self.seen
            .then(|| PixelRect::from_bounds(self.min_x, self.min_y, self.max_x, self.max_y))
    }
}

/// Qualifying difference regions between two rendered pages.
///
/// The returned regions use [`PageSide::Both`]: they describe a difference
/// between the pair, and the bounding box is valid on the union canvas of
/// both images. They are sorted top-to-bottom, then left-to-right.
#[must_use]
pub(crate) fn detect_regions(
    left: &RenderedPage,
    right: &RenderedPage,
    page: u32,
) -> Vec<DiffRegion> {
    let (width, height, deltas) = difference_map(left, right);
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let mask: Vec<u8> = deltas
        .iter()
        .map(|delta| u8::from(*delta > CHANNEL_DIFFERENCE_THRESHOLD))
        .collect();
    if mask.iter().all(|value| *value == 0) {
        return Vec::new();
    }
    let radius = (CLUSTER_TOLERANCE_PX / 2) as usize;
    let mut dilated = dilate(&mask, width, height, radius);

    let mut regions: Vec<DiffRegion> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for start in 0..dilated.len() {
        if dilated[start] == 0 {
            continue;
        }
        stack.push(start);
        dilated[start] = 0;
        let mut stats = ComponentStats::new();
        while let Some(index) = stack.pop() {
            let x = index % width;
            let y = index / width;
            let delta = deltas[index];
            if delta > CHANNEL_DIFFERENCE_THRESHOLD {
                if let (Ok(x32), Ok(y32)) = (u32::try_from(x), u32::try_from(y)) {
                    stats.observe(x32, y32, delta);
                }
            }
            // 8-neighbourhood with plain unsigned bounds arithmetic: the
            // page dimensions are non-zero and fit in usize.
            let min_x = x.saturating_sub(1);
            let max_x = (x + 1).min(width - 1);
            let min_y = y.saturating_sub(1);
            let max_y = (y + 1).min(height - 1);
            for ny in min_y..=max_y {
                for nx in min_x..=max_x {
                    if nx == x && ny == y {
                        continue;
                    }
                    let neighbour = ny * width + nx;
                    if dilated[neighbour] != 0 {
                        dilated[neighbour] = 0;
                        stack.push(neighbour);
                    }
                }
            }
        }
        let Some(rect) = stats.rect() else {
            continue;
        };
        if rect.width >= MIN_REGION_WIDTH_PX && rect.height >= MIN_REGION_HEIGHT_PX {
            regions.push(DiffRegion {
                page,
                side: PageSide::Both,
                rect,
                differing_pixels: stats.differing_pixels,
                max_channel_delta: stats.max_delta,
            });
        }
    }
    regions.sort_by_key(|region| (region.rect.y, region.rect.x));
    regions
}

#[cfg(test)]
mod tests {
    use super::detect_regions;
    use mpdfu_engine::RenderedPage;

    /// Solid white page of the given size.
    fn white(width: u32, height: u32) -> RenderedPage {
        RenderedPage {
            page_number: 1,
            width_px: width,
            height_px: height,
            dpi: 150.0,
            scale: 150.0 / 72.0,
            rgba8: vec![255; (width as usize) * (height as usize) * 4],
        }
    }

    /// Fill a rectangle of `page` with an opaque color.
    fn fill(page: &mut RenderedPage, x: u32, y: u32, width: u32, height: u32, rgb: [u8; 3]) {
        for row in y..(y + height).min(page.height_px) {
            for column in x..(x + width).min(page.width_px) {
                let index = (row as usize * page.width_px as usize + column as usize) * 4;
                page.rgba8[index] = rgb[0];
                page.rgba8[index + 1] = rgb[1];
                page.rgba8[index + 2] = rgb[2];
                page.rgba8[index + 3] = 255;
            }
        }
    }

    #[test]
    fn identical_pages_have_no_regions() {
        let left = white(300, 300);
        let right = left.clone();
        assert!(detect_regions(&left, &right, 1).is_empty());
    }

    #[test]
    fn isolated_noise_is_ignored() {
        let left = white(300, 300);
        let mut right = left.clone();
        fill(&mut right, 150, 150, 1, 1, [0, 0, 0]);
        fill(&mut right, 40, 40, 3, 3, [0, 0, 0]);
        assert!(detect_regions(&left, &right, 1).is_empty());
    }

    #[test]
    fn a_large_block_is_one_region() {
        let left = white(300, 300);
        let mut right = left.clone();
        fill(&mut right, 100, 120, 40, 30, [0, 0, 0]);
        let regions = detect_regions(&left, &right, 3);
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].page, 3);
        assert_eq!(regions[0].rect.x, 100);
        assert_eq!(regions[0].rect.y, 120);
        assert_eq!(regions[0].rect.width, 40);
        assert_eq!(regions[0].rect.height, 30);
        assert_eq!(regions[0].max_channel_delta, 255);
    }

    #[test]
    fn a_block_below_the_minimum_size_is_ignored() {
        let left = white(300, 300);
        let mut right = left.clone();
        fill(&mut right, 100, 100, 19, 40, [0, 0, 0]);
        fill(&mut right, 200, 100, 40, 19, [0, 0, 0]);
        assert!(detect_regions(&left, &right, 1).is_empty());
    }

    #[test]
    fn thin_lines_are_ignored() {
        let left = white(400, 400);
        let mut right = left.clone();
        fill(&mut right, 20, 200, 300, 1, [0, 0, 0]);
        // Keep the vertical line away from the horizontal one so the two do
        // not form one connected component with a large bounding box.
        fill(&mut right, 350, 20, 1, 300, [0, 0, 0]);
        assert!(detect_regions(&left, &right, 1).is_empty());
    }

    #[test]
    fn nearby_blocks_merge_into_one_cluster() {
        let left = white(400, 300);
        let mut right = left.clone();
        fill(&mut right, 60, 100, 30, 30, [0, 0, 0]);
        // 30 px wide block ending at x=90; next starts at x=96: a 6 px gap.
        fill(&mut right, 96, 100, 30, 30, [0, 0, 0]);
        let regions = detect_regions(&left, &right, 1);
        assert_eq!(regions.len(), 1, "6 px gap is inside the 8 px tolerance");
        assert_eq!(regions[0].rect.x, 60);
        assert_eq!(regions[0].rect.width, 66);
    }

    #[test]
    fn distant_blocks_stay_separate() {
        let left = white(400, 300);
        let mut right = left.clone();
        fill(&mut right, 20, 100, 30, 30, [0, 0, 0]);
        fill(&mut right, 100, 100, 30, 30, [0, 0, 0]);
        let regions = detect_regions(&left, &right, 1);
        assert_eq!(regions.len(), 2);
    }

    #[test]
    fn threshold_is_strictly_greater_than_sixteen() {
        let left = white(300, 300);
        let mut at_threshold = left.clone();
        fill(&mut at_threshold, 100, 100, 40, 40, [239, 239, 239]);
        assert!(
            detect_regions(&left, &at_threshold, 1).is_empty(),
            "a difference of exactly 16 must not count"
        );

        let mut over_threshold = left.clone();
        fill(&mut over_threshold, 100, 100, 40, 40, [238, 238, 238]);
        let regions = detect_regions(&left, &over_threshold, 1);
        assert_eq!(regions.len(), 1, "a difference of 17 must count");
        assert_eq!(regions[0].max_channel_delta, 17);
    }

    #[test]
    fn only_one_channel_needs_to_cross_the_threshold() {
        let left = white(300, 300);
        let mut right = left.clone();
        fill(&mut right, 100, 100, 40, 40, [255, 255, 238]);
        assert_eq!(detect_regions(&left, &right, 1).len(), 1);
    }

    #[test]
    fn pages_of_different_sizes_compare_on_the_union_canvas() {
        let mut left = white(300, 200);
        let mut right = white(200, 300);
        // Same black block in the shared area: no spurious difference from
        // the white padding.
        fill(&mut left, 50, 50, 40, 40, [0, 0, 0]);
        fill(&mut right, 50, 50, 40, 40, [0, 0, 0]);
        assert!(detect_regions(&left, &right, 1).is_empty());
    }

    #[test]
    fn content_in_the_extra_band_is_reported() {
        let mut left = white(300, 200);
        let right = white(200, 200);
        // x=220 is beyond the right page: the right side is white padding
        // there, so the left-only block is a real visual difference.
        fill(&mut left, 220, 40, 40, 40, [0, 0, 0]);
        let regions = detect_regions(&left, &right, 1);
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].rect.x, 220);
    }
}
