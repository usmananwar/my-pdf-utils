//! In-place page-layout editing domain.
//!
//! This module owns the editing *session*: it holds a working `Document`,
//! turns high-level [`EditCommand`]s into reversible engine transactions, and
//! implements undo/redo plus explicit save semantics. It deliberately exposes
//! no CLI verb — editing is an interactive GUI workspace.

pub mod model;
pub mod ops;
pub mod session;

pub use model::{
    EditCommand, EditOutcome, EditTool, GeometryScope, ImageSource, MAX_EDIT_HISTORY,
    PageSelection, SaveOutcome, TextStyle,
};
pub use session::EditSession;
