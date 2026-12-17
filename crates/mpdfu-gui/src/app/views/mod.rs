//! Egui rendering of the shell surfaces.
//!
//! Every function here is a thin view: it reads state and pushes
//! [`crate::action::Action`] values, never mutating the workspace directly.
//! All human-visible text comes from the string bundle
//! ([`crate::i18n`]) or from domain registration specs.

use std::path::Path;

pub mod home;
pub mod menu;
pub mod navigation;
pub mod status;
pub mod tabs;

/// File name of `path`, or its full display when there is no file name.
#[must_use]
pub fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Parent directory of `path` as display text, or an empty string.
#[must_use]
pub fn parent_dir(path: &Path) -> String {
    path.parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default()
}
