//! OCR-domain screen registrations.
//!
//! The domain crate owns the specs; this module only pairs them with
//! renderers. Extend `mpdfu_ocr::SCREENS` and this file to add a screen - no
//! other domain or shell file changes.

use mpdfu_ocr::SCREENS;

use super::{PlaceholderScreen, ScreenRegistry};

/// Register every screen the OCR domain declares.
pub fn register(registry: &mut ScreenRegistry) {
    for spec in SCREENS {
        registry.register(*spec, |spec| Box::new(PlaceholderScreen::new(spec)));
    }
}
