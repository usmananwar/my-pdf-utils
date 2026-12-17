//! Insert tools: watermarks, headers/footers, page numbers, content
//! insertion, presets, batch runs, and flattening.
//!
//! The module is split into plain data ([`model`]), the shared executor
//! ([`ops`]), the frontend-neutral GUI form ([`controller`]), page ranges
//! ([`range`]), placeholder/date expansion ([`text`]), and saved presets plus
//! recent history ([`presets`]). The CLI handlers in [`crate::cli`] parse
//! their verbs into the same [`model::InsertJob`] the GUI builds, so both
//! frontends run identical code.
//!
//! The user-facing guide is `docs/insert.md` in the repository.

pub mod controller;
pub mod model;
pub mod ops;
pub mod presets;
pub mod range;
pub mod text;

pub use controller::{InsertForm, color_text, parse_color, parse_region, region_text};
pub use model::{
    FlattenSettings, HeaderFooterSettings, InsertEntryOutcome, InsertImageSettings, InsertJob,
    InsertLinkSettings, InsertObserver, InsertOperation, InsertOutcome, InsertPagesSettings,
    InsertPosition, InsertTool, NoopInsertObserver, PageNumberSettings, TextAlignment,
    WatermarkSettings,
};
pub use ops::{
    FONT_CHOICES, HIGHLIGHT_CHOICES, execute_job, execute_job_with_clock, header_preview,
    page_number_preview,
};
pub use presets::{HISTORY_FILE_NAME, HISTORY_LIMIT, InsertPresets};
pub use range::{dedup, parse_page_range, selection};
pub use text::{
    Clock, DateTime, FixedClock, PlaceholderValues, SystemClock, expand_placeholders,
    page_number_text,
};
