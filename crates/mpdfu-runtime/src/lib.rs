//! Runtime and safety foundations shared by every layer of the workspace.
//!
//! This crate is the bottom of the dependency graph: it depends on no
//! other workspace crate. Its third-party dependencies are limited to a
//! small set of permissive, offline-safe crates (atomic file staging, JSON
//! configuration, and authenticated encryption) that pass the workspace
//! dependency policy in `deny.toml` — no networking, telemetry, or
//! self-update code exists here. It provides:
//!
//! - [`error`]: the shared [`MpdfuError`] taxonomy with stable exit codes,
//! - [`atomic_io`]: atomic output writes and per-operation temp workspaces,
//! - [`naming`]: deterministic output naming and collision policy,
//! - [`config`]: per-user config, recent files, and presets,
//! - [`logging`]: local rotating logs with redaction,
//! - [`key_store`]: zeroizing [`key_store::Secret`] handling and encrypted
//!   key storage,
//! - [`registry`]: command/screen registration types for feature domains,
//! - [`command`]: the domain-owned CLI handler contract (invocation,
//!   operation context, outcome, and handler tables).
//!
//! Everything fails soft with typed errors — never panics — so frontends
//! can always present a clear message.

pub mod atomic_io;
pub mod command;
pub mod config;
pub mod error;
pub mod key_store;
pub mod logging;
pub mod naming;
pub mod registry;

pub use command::{
    CommandFn, CommandInvocation, CommandOutcome, OperationContext, VerbHandler, WriteOutcome,
    not_implemented_usage,
};
pub use error::{MpdfuError, Result, not_implemented};
pub use registry::{CommandSpec, DomainRegistration, ScreenSpec};
