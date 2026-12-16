//! Original visual identity: the product mark and shell glyphs.
//!
//! Everything is drawn with egui painter primitives (lines, arcs, rounded
//! rectangles) - no image files, no third-party icon sets, nothing copied.
//! The mark is a stack of document pages with a folded corner and a check,
//! rendered in the project's own accent colors.

use eframe::egui;

use crate::theme::Palette;

/// Glyphs used by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellIcon {
    /// Home/start.
    Home,
    /// Open a file.
    Open,
    /// Recent files.
    Recent,
    /// Settings.
    Settings,
    /// Information.
    Info,
    /// Privacy/security.
    Shield,
    /// Close.
    Close,
    /// Previous.
    ChevronLeft,
    /// Next.
    ChevronRight,
    /// A document.
    Document,
    /// Zoom in.
    Plus,
    /// Zoom out.
    Minus,
    /// Warning.
    Warning,
    /// Success check.
    Check,
    /// Background job.
    Job,
}

impl ShellIcon {
    /// Every icon, for tests and galleries.
    #[must_use]
    pub const fn all() -> [Self; 15] {
        [
            Self::Home,
            Self::Open,
            Self::Recent,
            Self::Settings,
            Self::Info,
            Self::Shield,
            Self::Close,
            Self::ChevronLeft,
            Self::ChevronRight,
            Self::Document,
            Self::Plus,
            Self::Minus,
            Self::Warning,
            Self::Check,
            Self::Job,
        ]
    }
}

/// Allocate a square and paint `icon` into it.
///
/// The returned response is hover-only; callers that make it interactive add
/// their own accessible name (for example with `widget_info`).
pub fn icon(ui: &mut egui::Ui, icon: ShellIcon, size: f32, color: egui::Color32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint_icon(ui.painter(), rect, icon, color);
    response
}

/// Paint `icon` inside `rect` using `color`.
#[allow(clippy::too_many_lines)] // flat icon table: one arm per glyph is the clearest form
pub fn paint_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    icon: ShellIcon,
    color: egui::Color32,
) {
    let stroke = egui::Stroke::new(1.5, color);
    let r = rect.width().min(rect.height()) / 2.0;
    let c = rect.center();
    let unit = r * 0.6;
    match icon {
        ShellIcon::Home => {
            let roof = vec![
                egui::pos2(c.x - unit, c.y - unit * 0.1),
                egui::pos2(c.x, c.y - unit),
                egui::pos2(c.x + unit, c.y - unit * 0.1),
            ];
            painter.add(egui::Shape::line(roof, stroke));
            painter.rect_stroke(
                egui::Rect::from_min_max(
                    egui::pos2(c.x - unit * 0.8, c.y),
                    egui::pos2(c.x + unit * 0.8, c.y + unit),
                ),
                egui::CornerRadius::same(1),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        ShellIcon::Open => {
            painter.rect_stroke(
                egui::Rect::from_min_max(
                    egui::pos2(c.x - unit, c.y - unit * 0.7),
                    egui::pos2(c.x + unit, c.y + unit * 0.7),
                ),
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x - unit, c.y - unit * 0.4),
                    egui::pos2(c.x - unit * 0.2, c.y - unit * 0.4),
                ],
                stroke,
            );
        }
        ShellIcon::Recent => {
            painter.circle_stroke(c, unit, stroke);
            painter.line_segment([c, egui::pos2(c.x, c.y - unit * 0.6)], stroke);
            painter.line_segment([c, egui::pos2(c.x + unit * 0.45, c.y)], stroke);
        }
        ShellIcon::Settings => {
            painter.circle_stroke(c, unit * 0.45, stroke);
            for index in 0..6 {
                let angle = std::f32::consts::TAU * index_f32(index) / 6.0;
                let inner = egui::vec2(angle.cos(), angle.sin()) * unit * 0.6;
                let outer = egui::vec2(angle.cos(), angle.sin()) * unit;
                painter.line_segment([c + inner, c + outer], stroke);
            }
        }
        ShellIcon::Info => {
            painter.circle_stroke(c, unit, stroke);
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - unit * 0.1),
                    egui::pos2(c.x, c.y + unit * 0.55),
                ],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x, c.y - unit * 0.5), 1.2, color);
        }
        ShellIcon::Shield => {
            let points = vec![
                egui::pos2(c.x, c.y - unit),
                egui::pos2(c.x + unit * 0.8, c.y - unit * 0.55),
                egui::pos2(c.x + unit * 0.65, c.y + unit * 0.35),
                egui::pos2(c.x, c.y + unit),
                egui::pos2(c.x - unit * 0.65, c.y + unit * 0.35),
                egui::pos2(c.x - unit * 0.8, c.y - unit * 0.55),
                egui::pos2(c.x, c.y - unit),
            ];
            painter.add(egui::Shape::line(points, stroke));
        }
        ShellIcon::Close => {
            painter.line_segment(
                [
                    egui::pos2(c.x - unit * 0.7, c.y - unit * 0.7),
                    egui::pos2(c.x + unit * 0.7, c.y + unit * 0.7),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(c.x + unit * 0.7, c.y - unit * 0.7),
                    egui::pos2(c.x - unit * 0.7, c.y + unit * 0.7),
                ],
                stroke,
            );
        }
        ShellIcon::ChevronLeft | ShellIcon::ChevronRight => {
            let direction = if icon == ShellIcon::ChevronLeft {
                -1.0
            } else {
                1.0
            };
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(c.x - unit * 0.35 * direction, c.y - unit * 0.6),
                    egui::pos2(c.x + unit * 0.35 * direction, c.y),
                    egui::pos2(c.x - unit * 0.35 * direction, c.y + unit * 0.6),
                ],
                stroke,
            ));
        }
        ShellIcon::Document => {
            let page = egui::Rect::from_center_size(c, egui::vec2(unit * 1.3, unit * 1.7));
            painter.rect_stroke(
                page,
                egui::CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            for line in 0..3 {
                let y = page.top() + unit * (0.45 + 0.4 * index_f32(line));
                painter.line_segment(
                    [
                        egui::pos2(page.left() + unit * 0.25, y),
                        egui::pos2(page.right() - unit * 0.25, y),
                    ],
                    stroke,
                );
            }
        }
        ShellIcon::Plus | ShellIcon::Minus => {
            painter.line_segment(
                [
                    egui::pos2(c.x - unit * 0.7, c.y),
                    egui::pos2(c.x + unit * 0.7, c.y),
                ],
                stroke,
            );
            if icon == ShellIcon::Plus {
                painter.line_segment(
                    [
                        egui::pos2(c.x, c.y - unit * 0.7),
                        egui::pos2(c.x, c.y + unit * 0.7),
                    ],
                    stroke,
                );
            }
        }
        ShellIcon::Warning => {
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(c.x, c.y - unit),
                    egui::pos2(c.x + unit, c.y + unit * 0.8),
                    egui::pos2(c.x - unit, c.y + unit * 0.8),
                    egui::pos2(c.x, c.y - unit),
                ],
                stroke,
            ));
            painter.line_segment(
                [
                    egui::pos2(c.x, c.y - unit * 0.35),
                    egui::pos2(c.x, c.y + unit * 0.25),
                ],
                stroke,
            );
            painter.circle_filled(egui::pos2(c.x, c.y + unit * 0.5), 1.2, color);
        }
        ShellIcon::Check => {
            painter.add(egui::Shape::line(
                vec![
                    egui::pos2(c.x - unit * 0.8, c.y),
                    egui::pos2(c.x - unit * 0.15, c.y + unit * 0.6),
                    egui::pos2(c.x + unit * 0.8, c.y - unit * 0.6),
                ],
                stroke,
            ));
        }
        ShellIcon::Job => {
            let mut points = Vec::new();
            for step in 0..=24 {
                let angle =
                    std::f32::consts::TAU * index_f32(step) / 24.0 - std::f32::consts::FRAC_PI_2;
                points.push(c + egui::vec2(angle.cos(), angle.sin()) * unit);
            }
            painter.add(egui::Shape::line(points, stroke));
            painter.circle_filled(c, unit * 0.25, color);
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn index_f32(index: usize) -> f32 {
    // Icon geometry uses tiny loop indexes (0..=24), exactly representable.
    index as f32
}

/// Paint the product mark into `rect`.
///
/// Two stacked pages with a folded corner and a check, using the accent and
/// success roles from `palette`.
pub fn paint_mark(painter: &egui::Painter, rect: egui::Rect, palette: &Palette) {
    let size = rect.width().min(rect.height());
    let base = egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(size));
    let stroke = egui::Stroke::new(1.6, palette.accent.to_color32());
    let offset = size * 0.12;

    // Back page.
    let back = egui::Rect::from_min_max(
        base.min + egui::vec2(offset * 1.6, offset * 0.6),
        base.max - egui::vec2(offset * 0.2, offset * 1.4),
    );
    painter.rect_stroke(
        back,
        egui::CornerRadius::same(3),
        egui::Stroke::new(1.2, palette.text_muted.to_color32()),
        egui::StrokeKind::Inside,
    );

    // Front page with folded corner.
    let front = egui::Rect::from_min_max(
        base.min + egui::vec2(offset * 0.2, offset * 1.2),
        base.max - egui::vec2(offset * 1.2, offset * 0.2),
    );
    painter.rect_stroke(
        front,
        egui::CornerRadius::same(3),
        stroke,
        egui::StrokeKind::Inside,
    );
    let fold = size * 0.22;
    let corner = egui::pos2(front.right() - fold, front.top());
    painter.add(egui::Shape::line(
        vec![
            corner,
            egui::pos2(front.right(), front.top() + fold),
            egui::pos2(corner.x, corner.y + fold),
            corner,
        ],
        egui::Stroke::new(1.2, palette.accent.to_color32()),
    ));

    // Check mark.
    let check = egui::Stroke::new(2.0, palette.success.to_color32());
    painter.add(egui::Shape::line(
        vec![
            egui::pos2(front.left() + size * 0.18, front.center().y + size * 0.02),
            egui::pos2(front.left() + size * 0.34, front.center().y + size * 0.2),
            egui::pos2(front.left() + size * 0.62, front.center().y - size * 0.18),
        ],
        check,
    ));
}

/// Allocate a square and paint the product mark into it.
pub fn mark(ui: &mut egui::Ui, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let palette = if ui.visuals().dark_mode {
        &crate::theme::DARK
    } else {
        &crate::theme::LIGHT
    };
    paint_mark(ui.painter(), rect, palette);
    response
}

#[cfg(test)]
mod tests {
    use super::{ShellIcon, icon, mark};

    #[test]
    fn every_icon_renders_headlessly() {
        let context = eframe::egui::Context::default();
        let _ = context.run(eframe::egui::RawInput::default(), |ctx| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                for shell_icon in ShellIcon::all() {
                    let response = icon(ui, shell_icon, 16.0, ui.visuals().text_color());
                    assert!(!response.rect.is_negative(), "{shell_icon:?}");
                }
                let response = mark(ui, 48.0);
                assert!((response.rect.width() - 48.0).abs() < f32::EPSILON);
            });
        });
    }

    #[test]
    fn icon_list_is_complete_and_unique() {
        let all = ShellIcon::all();
        let mut seen = Vec::new();
        for shell_icon in all {
            assert!(!seen.contains(&shell_icon), "duplicate {shell_icon:?}");
            seen.push(shell_icon);
        }
        assert_eq!(seen.len(), 15);
    }
}
