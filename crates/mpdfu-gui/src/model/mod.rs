//! Toolkit-independent models behind the GUI shell.
//!
//! Everything here is plain Rust with no egui types, so the behaviour that
//! matters (tab lifecycle, open-order planning, recent files, background jobs,
//! error mapping, settings) is unit-tested headlessly and stays reusable if
//! the toolkit ever changes.
//!
//! - [`tabs`]: multi-document tab workspace and per-tab state,
//! - [`workspace`]: tab set plus the active main view,
//! - [`files`]: supported types, deterministic open planning, path lists,
//! - [`recent`]: recent files persisted through the runtime config layer,
//! - [`settings`]: GUI settings persisted with the runtime atomic writer,
//! - [`jobs`]: background job bridge with progress and cancellation,
//! - [`errors`]: runtime error presentation.

pub mod errors;
pub mod files;
pub mod jobs;
pub mod recent;
pub mod settings;
pub mod tabs;
pub mod workspace;
