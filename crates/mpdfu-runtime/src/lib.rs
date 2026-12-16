//! Runtime and safety foundations shared by every layer of the workspace.
//!
//! This crate is the bottom of the dependency graph: it depends on nothing
//! in the workspace and on no third-party crates. It currently provides
//! interface stubs only — behaviour such as real atomic replacement, real
//! configuration loading, logging setup, and key storage is implemented in
//! later work and must fail soft (a typed "not implemented" error) until
//! then, never panic.
//!
//! The crate also owns the command/screen registration types
//! ([`registry`]) that let feature-domain crates describe their CLI verbs
//! and GUI screens without depending on either frontend.

pub mod atomic_io;
pub mod config;
pub mod error;
pub mod key_store;
pub mod logging;
pub mod registry;

pub use error::{MpdfuError, Result, not_implemented};
pub use registry::{CommandSpec, DomainRegistration, ScreenSpec};
