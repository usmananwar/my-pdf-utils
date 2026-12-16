//! Atomic output writes and per-operation temporary workspaces.
//!
//! [`write_atomic`] stages bytes in a unique same-directory temporary file
//! (created with `create_new` semantics by [`tempfile`]), flushes it to
//! disk, and only then replaces the target in one atomic step. The replace
//! goes through tempfile's persist machinery, which uses the platform's
//! replace-capable move (for example `MoveFileExW` with
//! `MOVEFILE_REPLACE_EXISTING` on Windows) instead of relying on a plain
//! rename that may refuse to replace an existing file. If anything fails
//! before the replace, the previous target — if any — is untouched and the
//! staging file is removed, so no partial output or leftover temp file can
//! be observed.
//!
//! Policy: an existing target is **not** replaced unless the caller opts in
//! with [`WriteOptions::overwrite`]; otherwise the write fails with
//! [`MpdfuError::OutputCollision`]. Input files are never written by this
//! module — callers choose the target path.
//!
//! Test-only failure simulation is available through [`FaultPlan`].
//!
//! [`TempWorkspace`] provides a unique scratch directory per operation with
//! cleanup on success, error, and cancellation (via `Drop`), plus an
//! explicit [`cleanup_stale`] sweep for abandoned directories.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use tempfile::{NamedTempFile, TempDir, TempPath};

use crate::{MpdfuError, Result};

/// Name prefix for directories created by [`TempWorkspace`].
///
/// [`cleanup_stale`] only ever touches entries starting with this prefix,
/// so the sweep cannot affect unrelated files in the temp directory.
pub const TEMP_WORKSPACE_PREFIX: &str = "mpdfu-";

/// File-mode for workspace directories on Unix (user-only access).
#[cfg(unix)]
const WORKSPACE_DIR_MODE: u32 = 0o700;

/// File-mode for staged output files on Unix (user-only access).
#[cfg(unix)]
const STAGED_FILE_MODE: u32 = 0o600;

/// A failure a [`WriteOptions`] plan can simulate (test support).
///
/// Production code never injects faults; they exist so tests can prove
/// rollback behaviour without needing a genuinely failing disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaultPoint {
    /// Fail after staging but before the atomic replace.
    FailBeforePersist,
    /// Simulate the final rename/replace failing.
    RenameFailure,
    /// Simulate being unable to create the staging file (permission denied).
    PermissionDenied,
    /// Simulate the disk filling up while writing the staging file.
    DiskFull,
}

/// A set of fault-injection points (test support).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FaultPlan {
    points: Vec<FaultPoint>,
}

impl FaultPlan {
    /// An empty plan that fails nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A plan containing exactly one fault.
    #[must_use]
    pub fn with(point: FaultPoint) -> Self {
        Self {
            points: vec![point],
        }
    }

    /// Add a fault to inject (duplicates are ignored).
    pub fn inject(&mut self, point: FaultPoint) {
        if !self.points.contains(&point) {
            self.points.push(point);
        }
    }

    /// Whether `point` is scheduled for injection.
    #[must_use]
    pub fn contains(&self, point: FaultPoint) -> bool {
        self.points.contains(&point)
    }

    /// Whether this plan injects nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

/// Options controlling an atomic write.
#[derive(Debug, Clone, Default)]
pub struct WriteOptions {
    /// Replace the target if it already exists instead of failing with
    /// [`MpdfuError::OutputCollision`]. Defaults to `false` so existing
    /// outputs (and any input mistakenly passed as target) are never
    /// silently overwritten.
    pub overwrite: bool,
    /// Faults to inject (test support; empty in production).
    pub faults: FaultPlan,
}

impl WriteOptions {
    /// Default policy: never touch an existing target.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Opt in to replacing an existing target.
    #[must_use]
    pub fn overwrite(mut self) -> Self {
        self.overwrite = true;
        self
    }

    /// Schedule one fault for injection (test support).
    #[must_use]
    pub fn with_fault(mut self, point: FaultPoint) -> Self {
        self.faults.inject(point);
        self
    }
}

/// Write `bytes` to `target` atomically, refusing to replace an existing
/// file (see [`WriteOptions::overwrite`] to opt in).
///
/// The parent directory of `target` must already exist. The staged file is
/// created in that same directory with restrictive permissions (0o600 on
/// Unix), flushed with `sync_all`, and atomically renamed over the target.
/// On any failure the previous target is untouched and the staged file is
/// removed.
///
/// # Errors
///
/// - [`MpdfuError::OutputCollision`] when the target exists and overwrite
///   was not requested.
/// - [`MpdfuError::Io`] when staging, syncing, or replacing fails.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with(target, bytes, &WriteOptions::default())
}

/// Write `bytes` to `target` atomically with explicit [`WriteOptions`].
///
/// # Errors
///
/// - [`MpdfuError::OutputCollision`] when the target exists and
///   `options.overwrite` is `false`.
/// - [`MpdfuError::Io`] when staging, syncing, or replacing fails
///   (including injected faults).
pub fn write_atomic_with(target: &Path, bytes: &[u8], options: &WriteOptions) -> Result<()> {
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Refuse to clobber an existing file unless overwrite was requested.
    if !options.overwrite {
        match target.try_exists() {
            Ok(true) => return Err(MpdfuError::output_collision(target)),
            Ok(false) => {}
            Err(err) => return Err(MpdfuError::Io(err)),
        }
    }

    if options.faults.contains(FaultPoint::PermissionDenied) {
        return Err(MpdfuError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "simulated permission denied (fault injection)",
        )));
    }

    // Stage in the target's own directory so the final replace never
    // crosses filesystems; `new_in` uses create_new semantics for a
    // unique, collision-free name.
    let mut temp = NamedTempFile::new_in(parent)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(STAGED_FILE_MODE))?;
    }

    temp.write_all(bytes)?;
    temp.flush()?;
    temp.as_file().sync_all()?;

    if options.faults.contains(FaultPoint::DiskFull) {
        return Err(MpdfuError::Io(io::Error::new(
            io::ErrorKind::StorageFull,
            "simulated disk full (fault injection)",
        )));
    }
    if options.faults.contains(FaultPoint::FailBeforePersist) {
        return Err(MpdfuError::Io(io::Error::other(
            "simulated failure before persist (fault injection)",
        )));
    }
    if options.faults.contains(FaultPoint::RenameFailure) {
        return Err(MpdfuError::Io(io::Error::other(
            "simulated rename failure (fault injection)",
        )));
    }

    let outcome = if options.overwrite {
        temp.persist(target)
    } else {
        temp.persist_noclobber(target)
    };
    match outcome {
        Ok(_) => {
            // The staged file is now the target; nothing to clean up.
            sync_directory(parent);
            Ok(())
        }
        Err(err) => {
            // Dropping `err.file` removes the staged file: on failure the
            // directory is left exactly as it was found.
            let error = err.error;
            if error.kind() == io::ErrorKind::AlreadyExists {
                return Err(MpdfuError::output_collision(target));
            }
            Err(MpdfuError::Io(error))
        }
    }
}

/// Move an already-staged file `temp` over `target` in one atomic step.
///
/// Goes through tempfile's persist machinery so the replace works
/// cross-platform, including Windows where a plain rename may refuse to
/// replace an existing file. On success `temp` is gone; on failure `temp`
/// is removed and `target` is left untouched.
///
/// # Errors
///
/// - [`MpdfuError::Io`] when the staged file cannot be moved over the
///   target (for example a missing staging file or a locked target).
pub fn replace_atomic(temp: &Path, target: &Path) -> Result<()> {
    // Wrapping the path in a TempPath makes tempfile perform the
    // cross-platform replace; on error the wrapper's Drop removes the
    // staged file so no partial leftovers remain.
    let staged = TempPath::from_path(temp);
    match staged.persist(target) {
        Ok(()) => {
            sync_directory(target.parent().unwrap_or_else(|| Path::new(".")));
            Ok(())
        }
        Err(err) => Err(MpdfuError::Io(err.error)),
    }
}

/// Best-effort directory flush so a completed replace survives a crash.
///
/// Only meaningful (and only possible with std) on Unix; on Windows the
/// replace itself is performed by the OS move call.
#[cfg(unix)]
fn sync_directory(dir: &Path) {
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

/// No-op on Windows: directories cannot be opened for flushing with std.
#[cfg(not(unix))]
fn sync_directory(_dir: &Path) {}

/// A unique per-operation scratch directory with guaranteed cleanup.
///
/// The directory is created under the configured temp base (see
/// [`crate::config::temp_dir`]: the `MPDFU_TEMP_DIR` override or the OS
/// temp directory) with a unique `mpdfu-` name. On Unix it is created with
/// user-only permissions (0o700).
///
/// The workspace is removed when dropped — covering success, error, and
/// cancellation paths alike — or explicitly via [`TempWorkspace::cleanup`],
/// which reports removal errors instead of swallowing them.
#[derive(Debug)]
pub struct TempWorkspace {
    dir: TempDir,
}

impl TempWorkspace {
    /// Create a workspace under the configured temp base.
    ///
    /// # Errors
    /// Returns an error when the temp base cannot be created or the
    /// unique directory cannot be created inside it.
    pub fn create() -> Result<Self> {
        Self::create_in(&crate::config::temp_dir())
    }

    /// Create a workspace under `base` (tests pass their own directory).
    ///
    /// # Errors
    /// Returns an error when `base` cannot be created or the unique
    /// directory cannot be created inside it.
    pub fn create_in(base: &Path) -> Result<Self> {
        fs::create_dir_all(base)?;
        let dir = tempfile::Builder::new()
            .prefix(TEMP_WORKSPACE_PREFIX)
            .tempdir_in(base)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(WORKSPACE_DIR_MODE))?;
        }

        Ok(Self { dir })
    }

    /// Path of the workspace directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Delete the workspace now, reporting any error (instead of the
    /// silent best-effort removal that `Drop` performs).
    ///
    /// # Errors
    /// Returns an error when the directory could not be removed.
    pub fn cleanup(self) -> Result<()> {
        Ok(self.dir.close()?)
    }
}

/// Sweep `base` for stale [`TempWorkspace`] directories.
///
/// Removes every directory whose name starts with
/// [`TEMP_WORKSPACE_PREFIX`] and whose last modification is older than
/// `max_age`, returning how many were removed. Unrelated entries are
/// never touched, and a single entry that cannot be removed (for example
/// a locked file) is skipped so the sweep continues.
///
/// # Errors
/// Returns an error when `base` itself cannot be read.
pub fn cleanup_stale(base: &Path, max_age: Duration) -> Result<usize> {
    if !base.exists() {
        return Ok(0);
    }

    let mut removed = 0usize;
    for entry in fs::read_dir(base)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with(TEMP_WORKSPACE_PREFIX) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let modified = metadata.modified().ok();
        let age = modified.and_then(|time| SystemTime::now().duration_since(time).ok());
        let Some(age) = age else {
            continue;
        };
        if age < max_age {
            continue;
        }
        if fs::remove_dir_all(entry.path()).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}
